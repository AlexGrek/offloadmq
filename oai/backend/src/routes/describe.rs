use std::collections::HashMap;
use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
};
use serde::{Deserialize, Serialize};

use crate::{
    db::image_analysis,
    error::AppError,
    middleware::AuthenticatedUser,
    offload::LlmCapabilityInfo,
    routes::job_common::{CancelJobResponse, StartJobResponse, parse_id},
    services::image_analysis as analysis,
    state::AppState,
};

#[derive(Serialize)]
pub struct CapabilitiesResponse {
    pub capabilities: Vec<LlmCapabilityInfo>,
}

pub async fn list_capabilities(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
) -> Result<Json<CapabilitiesResponse>, AppError> {
    let capabilities = analysis::list_vision_capabilities(&state, user_id).await?;
    Ok(Json(CapabilitiesResponse { capabilities }))
}

#[derive(Deserialize)]
pub struct StartJobRequest {
    pub capability: String,
    #[serde(default)]
    pub prompt: String,
    pub image_id: String,
    /// Optional OffloadMQ `dataPreparation` map (glob → action), e.g.
    /// `{"*": "scale/max[px=1024]"}` — rescales the image before analysis.
    #[serde(default)]
    pub data_preparation: Option<HashMap<String, String>>,
    /// Shrink the input on an agent (`image_resize`) instead of decoding it in
    /// the pod. Worth it for uploads big enough that local processing stored
    /// them at full size.
    #[serde(default)]
    pub external_resize: bool,
}

pub async fn start_job(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
    Json(mut req): Json<StartJobRequest>,
) -> Result<impl IntoResponse, AppError> {
    let image_id = parse_id(&req.image_id, "image_id")?;
    if req.prompt.trim().is_empty() {
        req.prompt = crate::db::prompt_defaults::get(&state.db, user_id)
            .await?
            .resolve(crate::db::prompt_defaults::App::DescribeImage);
    }

    // Record the user prompt as a recent (best-effort) for cross-job reuse, so the
    // frontend doesn't need a second request to maintain the recents list.
    if !req.prompt.trim().is_empty() {
        crate::services::prompt_usage::note_use(
            &state,
            user_id,
            "describe-image-user",
            &req.prompt,
        )
        .await;
    }

    let job_id = analysis::start_job(
        &state,
        user_id,
        analysis::StartJobParams {
            capability: req.capability,
            prompt: req.prompt,
            response_format: None,
            image_id,
            data_preparation: req.data_preparation,
            external_resize: req.external_resize,
        },
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(StartJobResponse::submitted(job_id)),
    ))
}

#[derive(Serialize)]
pub struct JobDetailsResponse {
    pub job_id: String,
    pub status: String,
    pub prompt: String,
    pub capability: String,
    pub input_image_id: Option<String>,
    pub result: Option<String>,
    pub stage: Option<String>,
    pub error: Option<String>,
    pub offload_cap: Option<String>,
    pub offload_task_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    /// RFC3339 time the vision task began executing on an agent (null while queued,
    /// and for jobs that ran before this was recorded).
    pub started_at: Option<String>,
    /// Seconds from creation until the agent began work. Distinct from
    /// `execution_seconds` — the two are never summed.
    pub queued_seconds: Option<f64>,
    /// Seconds the agent spent executing; set once the job is `completed`.
    pub execution_seconds: Option<f64>,
}

/// `(queued, executing)` seconds for a job. Execution is measured from the agent's
/// start to the terminal write that sets `updated_at`, so it is only reported for a
/// completed job (a failed row may have been failed later by the stale-job reaper).
fn job_timings(job: &image_analysis::ImageAnalysisJob) -> (Option<f64>, Option<f64>) {
    let Some(started) = job.started_at else {
        return (None, None);
    };
    type Time = chrono::DateTime<chrono::FixedOffset>;
    let seconds = |from: Time, to: Time| (to - from).num_milliseconds().max(0) as f64 / 1000.0;
    let queued = Some(seconds(job.created_at, started));
    let executing = (job.status == "completed").then(|| seconds(started, job.updated_at));
    (queued, executing)
}

pub async fn list_jobs(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
) -> Result<Json<Vec<JobDetailsResponse>>, AppError> {
    let jobs = analysis::list_user_jobs(&state, user_id, 100).await?;
    Ok(Json(jobs.into_iter().map(job_details_response).collect()))
}

pub async fn get_job(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
    Path(job_id_str): Path<String>,
) -> Result<Json<JobDetailsResponse>, AppError> {
    let job_id = parse_id(&job_id_str, "job_id")?;
    let detail = analysis::user_job_detail(&state, job_id, user_id).await?;
    Ok(Json(job_details_response(detail.job)))
}

pub async fn poll_job(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
    Path(job_id_str): Path<String>,
) -> Result<Json<JobDetailsResponse>, AppError> {
    let job_id = parse_id(&job_id_str, "job_id")?;
    let job = analysis::poll_job(&state, user_id, job_id).await?;
    Ok(Json(job_details_response(job)))
}

pub async fn cancel_job(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
    Path(job_id_str): Path<String>,
) -> Result<Json<CancelJobResponse>, AppError> {
    let job_id = parse_id(&job_id_str, "job_id")?;
    let out = analysis::cancel_job(&state, user_id, job_id).await?;
    Ok(Json(out.into()))
}

pub async fn retry_job(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
    Path(job_id_str): Path<String>,
) -> Result<impl IntoResponse, AppError> {
    let job_id = parse_id(&job_id_str, "job_id")?;
    let new_id = analysis::retry_job(&state, user_id, job_id).await?;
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
    analysis::delete_job(&state, user_id, job_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn job_details_response(job: image_analysis::ImageAnalysisJob) -> JobDetailsResponse {
    let (queued_seconds, execution_seconds) = job_timings(&job);
    JobDetailsResponse {
        job_id: job.id.to_string(),
        status: job.status,
        prompt: job.prompt,
        capability: job.capability,
        input_image_id: job.input_image_id.map(|i| i.to_string()),
        result: job.result,
        stage: job.stage,
        error: job.error,
        offload_cap: job.offload_cap,
        offload_task_id: job.offload_task_id,
        created_at: job.created_at.to_rfc3339(),
        updated_at: job.updated_at.to_rfc3339(),
        started_at: job.started_at.map(|t| t.to_rfc3339()),
        queued_seconds,
        execution_seconds,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, FixedOffset};

    fn at(s: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(s).unwrap()
    }

    fn job(status: &str, started: Option<&str>) -> image_analysis::ImageAnalysisJob {
        image_analysis::ImageAnalysisJob {
            id: 1,
            user_id: 1,
            created_at: at("2026-12-13T10:00:00Z"),
            updated_at: at("2026-12-13T10:00:42.500Z"),
            status: status.into(),
            prompt: String::new(),
            response_format: None,
            capability: "llm.vision".into(),
            input_image_id: None,
            offload_cap: None,
            offload_task_id: None,
            offload_bucket_uid: None,
            result: None,
            stage: None,
            error: None,
            data_preparation: None,
            external_resize: false,
            started_at: started.map(at),
            typical_runtime_seconds: None,
        }
    }

    #[test]
    fn completed_job_reports_queue_wait_and_run_time() {
        let (queued, ran) = job_timings(&job("completed", Some("2026-12-13T10:00:10Z")));
        assert_eq!(queued, Some(10.0));
        assert_eq!(ran, Some(32.5));
    }

    #[test]
    fn unfinished_or_unstarted_jobs_report_no_run_time() {
        let (queued, ran) = job_timings(&job("running", Some("2026-12-13T10:00:10Z")));
        assert_eq!((queued, ran), (Some(10.0), None));
        // Rows from before `started_at` was recorded have no timings at all.
        assert_eq!(job_timings(&job("completed", None)), (None, None));
        // A failed row's `updated_at` may come from the stale-job reaper, so no run time.
        let failed = job("failed", Some("2026-12-13T10:00:10Z"));
        assert_eq!(job_timings(&failed).1, None);
    }
}
