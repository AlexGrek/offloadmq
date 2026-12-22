use std::sync::Arc;

use axum::{
    Json,
    extract::{Multipart, Path, Query, State},
    http::{HeaderValue, StatusCode},
    response::IntoResponse,
};
use serde::{Deserialize, Serialize};

use crate::{
    db::image_generation,
    error::AppError,
    middleware::AuthenticatedUser,
    offload::image_tasks::ImageTaskPriority,
    services::{
        external_resize,
        image_jobs::{self, ImageUploadKind, JobDetail, StartJobParams},
        image_pipeline_params::{ImagePipelineParams, UpscaleParams},
        image_processing,
    },
    state::AppState,
};

#[derive(Serialize)]
pub struct StartJobResponse {
    pub job_id: String,
    pub status: String,
}

#[derive(Deserialize)]
pub struct StartJobRequest {
    #[serde(flatten)]
    params: StartJobParams,
    upscale: Option<UpscaleParams>,
}

#[derive(Debug, Deserialize)]
pub struct SetJobPriorityRequest {
    pub high_priority: Option<bool>,
    pub priority: Option<ImageTaskPriority>,
}

impl SetJobPriorityRequest {
    pub fn resolve(&self) -> Result<ImageTaskPriority, AppError> {
        match (self.high_priority, self.priority) {
            (Some(high), Some(priority)) => Ok(priority.with_legacy_high(high)),
            (None, Some(priority)) => Ok(priority),
            (Some(true), None) => Ok(ImageTaskPriority::High),
            (Some(false), None) => Ok(ImageTaskPriority::Normal),
            (None, None) => Err(AppError::BadRequest(
                "high_priority or priority is required".into(),
            )),
        }
    }
}

#[cfg(test)]
mod start_job_request_tests {
    use super::{ImageTaskPriority, SetJobPriorityRequest, StartJobRequest};
    use serde_json::json;

    #[test]
    fn start_request_accepts_optional_upscale_alongside_existing_fields() {
        let mut body = json!({
            "capability": "imggen.paint",
            "prompt": "A valley",
            "width": 1024,
            "height": 1536,
            "workflow": "txt2img",
        });
        let plain: StartJobRequest = serde_json::from_value(body.clone()).unwrap();
        assert!(plain.upscale.is_none());

        body["upscale"] = json!({
            "capability": "img-utils.seedvr2",
            "workflow": "upscale",
            "scale": 1.5,
        });
        let request: StartJobRequest = serde_json::from_value(body).unwrap();
        assert_eq!(request.params.capability, "imggen.paint");
        assert_eq!((request.params.width, request.params.height), (1024, 1536));
        let upscale = request.upscale.unwrap();
        assert_eq!(
            (&*upscale.capability, &*upscale.workflow, upscale.scale),
            ("img-utils.seedvr2", "upscale", 1.5)
        );
    }

    #[test]
    fn set_priority_request_resolves_boolean_and_explicit_tier() {
        let set_high: SetJobPriorityRequest =
            serde_json::from_value(json!({ "high_priority": true })).unwrap();
        assert_eq!(set_high.resolve().unwrap(), ImageTaskPriority::High);

        let clear_high: SetJobPriorityRequest =
            serde_json::from_value(json!({ "high_priority": false })).unwrap();
        assert_eq!(clear_high.resolve().unwrap(), ImageTaskPriority::Normal);

        let low_tier: SetJobPriorityRequest =
            serde_json::from_value(json!({ "priority": "low" })).unwrap();
        assert_eq!(low_tier.resolve().unwrap(), ImageTaskPriority::Low);

        let legacy_wins: SetJobPriorityRequest = serde_json::from_value(json!({
            "priority": "normal",
            "high_priority": true,
        }))
        .unwrap();
        assert_eq!(legacy_wins.resolve().unwrap(), ImageTaskPriority::High);

        let empty: SetJobPriorityRequest = serde_json::from_value(json!({})).unwrap();
        assert!(empty.resolve().is_err());
    }
}

#[derive(Serialize)]
pub struct UploadResponse {
    pub image_id: String,
    pub filename: String,
    pub content_type: String,
    pub width: i32,
    pub height: i32,
    pub size_bytes: i64,
    pub rescaled: bool,
    pub reencoded: bool,
}

#[derive(Serialize)]
pub struct PollResponse {
    pub job_id: String,
    pub status: String,
    pub stage: Option<String>,
    pub error: Option<String>,
    pub output_images: Vec<ImageRef>,
    /// RFC3339 timestamp of when execution actually began on an agent (null
    /// while the task is still queued). Anchors the run-time progress bar.
    pub started_at: Option<String>,
    /// Heuristic execution-time estimate in seconds (null when unknown).
    pub typical_runtime_seconds: Option<f64>,
    /// RFC3339 timestamp of when the task was submitted to OffloadMQ.
    pub submitted_at: Option<String>,
    /// Time spent waiting in queue before an agent began execution, in seconds.
    /// Distinct from `execution_seconds` — the two are never summed.
    pub queued_seconds: Option<f64>,
    /// Time spent actually executing on an agent, in seconds (null until the
    /// task reaches a terminal status).
    pub execution_seconds: Option<f64>,
}

#[derive(Serialize)]
pub struct ImageRef {
    pub image_id: String,
    pub filename: String,
    pub width: i32,
    pub height: i32,
    pub content_type: String,
    pub size_bytes: i64,
}

#[derive(Serialize)]
pub struct JobDetailsResponse {
    pub job_id: String,
    pub display_name: String,
    pub status: String,
    pub prompt: String,
    /// The prompt as originally written, before placeholder substitution. `None`
    /// for older jobs that never recorded one (then `prompt` is all there is).
    pub prompt_template: Option<String>,
    pub negative_prompt: Option<String>,
    pub capability: String,
    pub workflow: String,
    pub width: i32,
    pub height: i32,
    pub seed: Option<i64>,
    pub input_image_id: Option<String>,
    pub pipeline_params: ImagePipelineParams,
    pub error: Option<String>,
    pub offload_cap: Option<String>,
    pub offload_task_id: Option<String>,
    pub started_at: Option<String>,
    pub typical_runtime_seconds: Option<f64>,
    pub submitted_at: Option<String>,
    /// Time spent waiting in queue before an agent began execution, in seconds.
    /// Distinct from `execution_seconds` — the two are never summed.
    pub queued_seconds: Option<f64>,
    /// Time spent actually executing on an agent, in seconds (null until the
    /// task reaches a terminal status).
    pub execution_seconds: Option<f64>,
    pub files: Vec<JobFile>,
    pub events: Vec<JobEvent>,
}

#[derive(Serialize)]
pub struct ImgGenCapability {
    pub base: String,
    pub tags: Vec<String>,
    pub raw: String,
    pub online: bool,
    pub last_available_at: String,
    pub usage_count: u32,
}

#[derive(Serialize)]
pub struct JobFile {
    pub image_id: String,
    pub direction: String,
    pub source: String,
    pub filename: String,
    pub content_type: String,
    pub width: i32,
    pub height: i32,
    pub size_bytes: i64,
    pub rescaled: bool,
    pub reencoded: bool,
}

#[derive(Serialize)]
pub struct JobEvent {
    pub step: String,
    pub state: String,
    pub details: Option<String>,
    pub created_at: String,
}

#[derive(Deserialize)]
pub struct UploadOptions {
    #[serde(default)]
    kind: ImageUploadKind,
}

pub async fn upload_input_image(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
    Query(options): Query<UploadOptions>,
    multipart: Multipart,
) -> Result<impl IntoResponse, AppError> {
    let (filename, bytes, content_type) = read_upload(multipart).await?;
    let file =
        image_jobs::upload_image(&state, user_id, filename, bytes, content_type, options.kind)
            .await?;
    Ok((
        StatusCode::CREATED,
        Json(UploadResponse {
            image_id: file.id.to_string(),
            filename: file.filename,
            content_type: file.content_type,
            width: file.stored_width,
            height: file.stored_height,
            size_bytes: file.stored_bytes,
            rescaled: file.rescaled,
            reencoded: file.reencoded,
        }),
    ))
}

pub async fn start_job(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
    Json(req): Json<StartJobRequest>,
) -> Result<impl IntoResponse, AppError> {
    // Recents are no longer recorded here: a "generate multiple" submission
    // calls this endpoint once per job with the placeholders already
    // expanded, which would flood the recents list with per-job variants
    // instead of the one template the user typed. The frontend records the
    // unexpanded prompt itself, once per submission, via
    // `POST /api/prompts/{bucket}/recent`.
    let job_id =
        image_jobs::start_job_with_upscale(&state, user_id, req.params, req.upscale).await?;
    Ok((
        StatusCode::CREATED,
        Json(StartJobResponse {
            job_id: job_id.to_string(),
            status: "submitted".into(),
        }),
    ))
}

pub async fn poll_job(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
    Path(job_id_str): Path<String>,
) -> Result<Json<PollResponse>, AppError> {
    let job_id = parse_id(&job_id_str, "job_id")?;
    let polled = image_jobs::poll_job(&state, user_id, job_id).await?;
    Ok(Json(PollResponse {
        job_id: job_id.to_string(),
        status: polled.status,
        stage: polled.stage,
        error: polled.error,
        output_images: polled.output_files.into_iter().map(map_image_ref).collect(),
        started_at: polled.started_at.map(|d| d.to_rfc3339()),
        typical_runtime_seconds: polled.typical_runtime_seconds,
        submitted_at: polled.submitted_at.map(|d| d.to_rfc3339()),
        queued_seconds: polled.queued_seconds,
        execution_seconds: polled.execution_seconds,
    }))
}

#[derive(Serialize)]
pub struct CancelJobResponse {
    pub job_id: String,
    pub status: String,
    pub message: String,
    pub offload_cap: String,
    pub offload_task_id: String,
}

pub async fn delete_job(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
    Path(job_id_str): Path<String>,
) -> Result<StatusCode, AppError> {
    let job_id = parse_id(&job_id_str, "job_id")?;
    image_jobs::delete_job(&state, user_id, job_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn cancel_job(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
    Path(job_id_str): Path<String>,
) -> Result<Json<CancelJobResponse>, AppError> {
    let job_id = parse_id(&job_id_str, "job_id")?;
    let out = image_jobs::cancel_job(&state, user_id, job_id).await?;
    Ok(Json(CancelJobResponse {
        job_id: out.job_id.to_string(),
        status: out.status,
        message: out.message,
        offload_cap: out.offload_cap,
        offload_task_id: out.offload_task_id,
    }))
}

pub async fn retry_job(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
    Path(job_id_str): Path<String>,
) -> Result<impl IntoResponse, AppError> {
    let job_id = parse_id(&job_id_str, "job_id")?;
    let new_id = image_jobs::retry_job(&state, user_id, job_id).await?;
    Ok((
        StatusCode::CREATED,
        Json(StartJobResponse {
            job_id: new_id.to_string(),
            status: "submitted".into(),
        }),
    ))
}

pub async fn set_job_priority(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
    Path(job_id_str): Path<String>,
    Json(req): Json<SetJobPriorityRequest>,
) -> Result<Json<JobDetailsResponse>, AppError> {
    let job_id = parse_id(&job_id_str, "job_id")?;
    let priority = req.resolve()?;
    let detail = image_jobs::set_job_priority(&state, user_id, job_id, priority).await?;
    Ok(Json(job_details_response(detail)))
}

pub async fn get_job(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
    Path(job_id_str): Path<String>,
) -> Result<Json<JobDetailsResponse>, AppError> {
    let job_id = parse_id(&job_id_str, "job_id")?;
    let detail = image_jobs::user_job_detail(&state, job_id, user_id).await?;
    Ok(Json(job_details_response(detail)))
}

pub async fn list_jobs(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
) -> Result<Json<Vec<JobDetailsResponse>>, AppError> {
    let details = image_jobs::list_user_job_details(&state, user_id, 50).await?;
    Ok(Json(
        details.into_iter().map(job_details_response).collect(),
    ))
}

/// Whether the "External resize" option can be offered, and the upload size at
/// which it should default on. Shared by image generation (img2img / img2video)
/// and Describe image, so both read the threshold from one place.
#[derive(Serialize)]
pub struct ExternalResizeInfo {
    /// True when an online agent advertises `image_resize`.
    pub available: bool,
    /// Uploads above this many bytes get the box ticked by default.
    pub threshold_bytes: i64,
}

pub async fn external_resize_info(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(_): AuthenticatedUser,
) -> Json<ExternalResizeInfo> {
    Json(ExternalResizeInfo {
        available: external_resize::is_available(&state).await,
        threshold_bytes: external_resize::EXTERNAL_RESIZE_THRESHOLD_BYTES,
    })
}

pub async fn list_imggen_capabilities(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
) -> Result<Json<Vec<ImgGenCapability>>, AppError> {
    let caps = image_jobs::list_imggen_capabilities(&state, user_id).await?;
    Ok(Json(
        caps.into_iter()
            .map(|c| ImgGenCapability {
                base: c.base,
                tags: c.tags,
                raw: c.raw,
                online: c.online,
                last_available_at: c.last_available_at,
                usage_count: c.usage_count,
            })
            .collect(),
    ))
}

pub async fn get_image(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
    Path(image_id_str): Path<String>,
) -> Result<impl IntoResponse, AppError> {
    let image_id = parse_id(&image_id_str, "image_id")?;
    let (bytes, content_type) = image_jobs::image_bytes(&state, user_id, image_id).await?;
    Ok(image_jpeg_response(bytes, &content_type))
}

pub async fn get_image_thumbnail(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
    Path(image_id_str): Path<String>,
) -> Result<impl IntoResponse, AppError> {
    let image_id = parse_id(&image_id_str, "image_id")?;
    let bytes = image_jobs::image_thumbnail_bytes(&state, user_id, image_id).await?;
    // JPEG, except a cutout's thumbnail, which is a PNG so it keeps its transparency.
    let content_type = image_processing::sniff_image_content_type(&bytes);
    Ok(image_jpeg_response(bytes, content_type))
}

#[derive(Serialize)]
pub struct ImageStarredResponse {
    pub starred: bool,
}

pub async fn get_image_starred(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
    Path(image_id_str): Path<String>,
) -> Result<Json<ImageStarredResponse>, AppError> {
    let image_id = parse_id(&image_id_str, "image_id")?;
    let starred = image_jobs::image_is_starred(&state, user_id, image_id).await?;
    Ok(Json(ImageStarredResponse { starred }))
}

#[derive(Deserialize)]
pub struct SetImageStarredRequest {
    pub starred: bool,
}

pub async fn set_image_starred(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
    Path(image_id_str): Path<String>,
    Json(req): Json<SetImageStarredRequest>,
) -> Result<Json<ImageStarredResponse>, AppError> {
    let image_id = parse_id(&image_id_str, "image_id")?;
    let starred = image_jobs::set_image_starred(&state, user_id, image_id, req.starred).await?;
    Ok(Json(ImageStarredResponse { starred }))
}

pub async fn delete_image(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
    Path(image_id_str): Path<String>,
) -> Result<StatusCode, AppError> {
    let image_id = parse_id(&image_id_str, "image_id")?;
    image_jobs::remove_user_image(&state, user_id, image_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn image_jpeg_response(
    bytes: Vec<u8>,
    content_type: &str,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_str(content_type).unwrap_or(HeaderValue::from_static("image/jpeg")),
    );
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        crate::middleware::cache::IMMUTABLE_PRIVATE,
    );
    (StatusCode::OK, headers, bytes)
}

// ── Shared DTO mapping (also used by the admin routes) ──────────────────────

pub fn job_details_response(detail: JobDetail) -> JobDetailsResponse {
    let JobDetail {
        job,
        files,
        events,
        offload_cap,
        offload_task_id,
        started_at,
        typical_runtime_seconds,
        submitted_at,
        queued_seconds,
        execution_seconds,
    } = detail;
    let pipeline_params = image_jobs::pipeline_params_for_job(&job);
    let display_name = image_jobs::display_name_for_job(&job);
    let prompt_template = pipeline_params
        .prompt_template
        .clone()
        .filter(|t| !t.trim().is_empty());
    JobDetailsResponse {
        job_id: job.id.to_string(),
        display_name,
        status: job.status,
        prompt: job.prompt,
        prompt_template,
        negative_prompt: job.negative_prompt,
        capability: job.capability,
        workflow: job.workflow,
        width: job.width,
        height: job.height,
        seed: job.seed,
        input_image_id: job.input_image_id.map(|id| id.to_string()),
        pipeline_params,
        error: job.error,
        offload_cap,
        offload_task_id,
        started_at: started_at.map(|d| d.to_rfc3339()),
        typical_runtime_seconds,
        submitted_at: submitted_at.map(|d| d.to_rfc3339()),
        queued_seconds,
        execution_seconds,
        files: files.into_iter().map(map_job_file).collect(),
        events: events.into_iter().map(map_job_event).collect(),
    }
}

fn map_job_file(f: image_generation::ImageFile) -> JobFile {
    JobFile {
        image_id: f.id.to_string(),
        direction: f.direction,
        source: f.source,
        filename: f.filename,
        content_type: f.content_type,
        width: f.stored_width,
        height: f.stored_height,
        size_bytes: f.stored_bytes,
        rescaled: f.rescaled,
        reencoded: f.reencoded,
    }
}

fn map_job_event(e: image_generation::ImagePipelineEvent) -> JobEvent {
    JobEvent {
        step: e.step,
        state: e.state,
        details: e.details,
        created_at: e.created_at.to_rfc3339(),
    }
}

fn map_image_ref(f: image_generation::ImageFile) -> ImageRef {
    ImageRef {
        image_id: f.id.to_string(),
        filename: f.filename,
        width: f.stored_width,
        height: f.stored_height,
        content_type: f.content_type,
        size_bytes: f.stored_bytes,
    }
}

fn parse_id(value: &str, field: &str) -> Result<i64, AppError> {
    value
        .parse::<i64>()
        .map_err(|_| AppError::BadRequest(format!("invalid {field}")))
}

async fn read_upload(mut multipart: Multipart) -> Result<(String, Vec<u8>, String), AppError> {
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| AppError::BadRequest(format!("multipart read error: {e}")))?
    {
        if field.name() != Some("file") {
            continue;
        }
        let filename = field
            .file_name()
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| "upload.jpg".into());
        let content_type = field
            .content_type()
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| "application/octet-stream".into());
        let bytes = field
            .bytes()
            .await
            .map_err(|e| AppError::BadRequest(format!("multipart field read error: {e}")))?;
        return Ok((filename, bytes.to_vec(), content_type));
    }
    Err(AppError::BadRequest(
        "missing multipart field `file`".into(),
    ))
}
