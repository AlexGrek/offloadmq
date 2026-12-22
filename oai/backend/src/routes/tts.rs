use std::sync::Arc;

use axum::{
    Json,
    extract::{FromRequest, Multipart, Path, Request, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};

use crate::{
    db::tts,
    error::AppError,
    middleware::AuthenticatedUser,
    offload::tts::FishAudioOptions,
    routes::job_common::{CancelJobResponse, StartJobResponse, parse_id},
    services::tts as service,
    state::AppState,
};

#[derive(Serialize)]
pub struct CapabilitiesResponse {
    pub capabilities: Vec<service::TtsCapability>,
}

pub async fn list_capabilities(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(_): AuthenticatedUser,
) -> Result<Json<CapabilitiesResponse>, AppError> {
    let capabilities = service::list_tts_capabilities(&state).await?;
    Ok(Json(CapabilitiesResponse { capabilities }))
}

#[derive(Deserialize)]
pub struct StartJobRequest {
    pub capability: String,
    #[serde(default)]
    pub voice: String,
    pub text: String,
    pub fishaudios2: Option<FishAudioOptions>,
    pub reference_text: Option<String>,
    pub reference_job_id: Option<String>,
}

pub const START_JOB_BODY_LIMIT: usize = service::MAX_REFERENCE_BYTES + 64 * 1024;

pub async fn start_job(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
    request: Request,
) -> Result<impl IntoResponse, Response> {
    let is_multipart = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(';')
                .next()
                .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("multipart/form-data"))
        });
    let (req, upload) = if is_multipart {
        let multipart = Multipart::from_request(request, &state)
            .await
            .map_err(IntoResponse::into_response)?;
        multipart_job(multipart).await?
    } else {
        let Json(req) = Json::<StartJobRequest>::from_request(request, &state)
            .await
            .map_err(IntoResponse::into_response)?;
        (req, None)
    };
    let reference = match (upload, req.reference_job_id.as_deref()) {
        (Some(_), Some(_)) => {
            return Err(
                AppError::BadRequest("Choose an uploaded clip or a reference job".into())
                    .into_response(),
            );
        }
        (Some(bytes), None) => Some(service::ReferenceInput::Upload(bytes)),
        (None, Some(id)) => Some(service::ReferenceInput::Job(
            parse_id(id, "reference_job_id").map_err(IntoResponse::into_response)?,
        )),
        (None, None) => None,
    };
    let job_id = service::start_job(
        &state,
        user_id,
        service::StartJobParams {
            capability: req.capability,
            voice: req.voice,
            text: req.text,
            fishaudios2: req.fishaudios2,
            reference_text: req.reference_text,
            reference,
        },
    )
    .await
    .map_err(IntoResponse::into_response)?;
    Ok((
        StatusCode::CREATED,
        Json(StartJobResponse::submitted(job_id)),
    ))
}

async fn multipart_job(
    mut multipart: Multipart,
) -> Result<(StartJobRequest, Option<Vec<u8>>), Response> {
    let mut request = None;
    let mut upload = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(IntoResponse::into_response)?
    {
        match field.name() {
            Some("request") if request.is_none() => {
                let bytes = field.bytes().await.map_err(IntoResponse::into_response)?;
                request = Some(serde_json::from_slice(&bytes).map_err(|e| {
                    AppError::BadRequest(format!("Invalid TTS request: {e}")).into_response()
                })?);
            }
            Some("reference_audio") if upload.is_none() => {
                let bytes = field.bytes().await.map_err(IntoResponse::into_response)?;
                upload = Some(bytes.to_vec());
            }
            _ => {
                return Err(AppError::BadRequest(
                    "Unexpected or duplicate TTS multipart field".into(),
                )
                .into_response());
            }
        }
    }
    let request = request.ok_or_else(|| {
        AppError::BadRequest("The request form field is required".into()).into_response()
    })?;
    Ok((request, upload))
}

#[derive(Serialize)]
pub struct JobDetailsResponse {
    pub job_id: String,
    pub status: String,
    pub text: String,
    pub capability: String,
    pub voice: String,
    pub model: String,
    pub fishaudios2: Option<FishAudioOptions>,
    pub reference_text: Option<String>,
    pub audio_content_type: Option<String>,
    pub audio_size_bytes: Option<i64>,
    pub stage: Option<String>,
    pub error: Option<String>,
    pub offload_cap: Option<String>,
    pub offload_task_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

pub async fn list_jobs(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
) -> Result<Json<Vec<JobDetailsResponse>>, AppError> {
    let jobs = service::list_user_jobs(&state, user_id, 100).await?;
    Ok(Json(jobs.into_iter().map(job_details_response).collect()))
}

pub async fn get_job(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
    Path(job_id_str): Path<String>,
) -> Result<Json<JobDetailsResponse>, AppError> {
    let job_id = parse_id(&job_id_str, "job_id")?;
    let detail = service::user_job_detail(&state, job_id, user_id).await?;
    Ok(Json(job_details_response(detail.job)))
}

pub async fn poll_job(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
    Path(job_id_str): Path<String>,
) -> Result<Json<JobDetailsResponse>, AppError> {
    let job_id = parse_id(&job_id_str, "job_id")?;
    let job = service::poll_job(&state, user_id, job_id).await?;
    Ok(Json(job_details_response(job)))
}

pub async fn cancel_job(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
    Path(job_id_str): Path<String>,
) -> Result<Json<CancelJobResponse>, AppError> {
    let job_id = parse_id(&job_id_str, "job_id")?;
    let out = service::cancel_job(&state, user_id, job_id).await?;
    Ok(Json(out.into()))
}

pub async fn retry_job(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
    Path(job_id_str): Path<String>,
) -> Result<impl IntoResponse, AppError> {
    let job_id = parse_id(&job_id_str, "job_id")?;
    let new_id = service::retry_job(&state, user_id, job_id).await?;
    Ok((
        StatusCode::CREATED,
        Json(StartJobResponse::submitted(new_id)),
    ))
}

pub async fn delete_job(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
    Path(job_id_str): Path<String>,
) -> Result<StatusCode, AppError> {
    let job_id = parse_id(&job_id_str, "job_id")?;
    service::delete_job(&state, user_id, job_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn get_audio(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
    Path(job_id_str): Path<String>,
) -> Result<impl IntoResponse, AppError> {
    let job_id = parse_id(&job_id_str, "job_id")?;
    let (bytes, content_type) = service::audio_bytes(&state, user_id, job_id).await?;
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_str(&content_type).unwrap_or(HeaderValue::from_static("audio/wav")),
    );
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        crate::middleware::cache::IMMUTABLE_PRIVATE,
    );
    Ok((StatusCode::OK, headers, bytes))
}

fn job_details_response(job: tts::TtsJob) -> JobDetailsResponse {
    JobDetailsResponse {
        job_id: job.id.to_string(),
        status: job.status,
        text: job.text,
        capability: job.capability,
        voice: job.voice,
        model: job.model,
        fishaudios2: job.fishaudios2,
        reference_text: job.reference.map(|reference| reference.text),
        audio_content_type: job.audio_content_type,
        audio_size_bytes: job.audio_size_bytes,
        stage: job.stage,
        error: job.error,
        offload_cap: job.offload_cap,
        offload_task_id: job.offload_task_id,
        created_at: job.created_at.to_rfc3339(),
        updated_at: job.updated_at.to_rfc3339(),
    }
}
