//! Polling, cancelling, reprioritizing and reconciling image jobs against OffloadMQ,
//! including the two-task external-resize promotion and the background worker pass.

use super::*;

/// Result of polling a job — domain data the route maps to its response DTO.
pub struct PolledJob {
    pub status: String,
    pub stage: Option<String>,
    pub error: Option<String>,
    pub output_files: Vec<image_generation::ImageFile>,
    /// When the task began executing on an agent (None while still queued).
    pub started_at: Option<chrono::DateTime<chrono::FixedOffset>>,
    /// Heuristic execution-time estimate in seconds (None when unknown).
    pub typical_runtime_seconds: Option<f64>,
    /// When the task was submitted to OffloadMQ (queue-wait anchor).
    pub submitted_at: Option<chrono::DateTime<chrono::FixedOffset>>,
    /// Time spent waiting in queue before an agent began execution (seconds).
    pub queued_seconds: Option<f64>,
    /// Time spent actually executing on an agent (seconds). Only set once terminal.
    pub execution_seconds: Option<f64>,
}

/// True while a job's OffloadMQ task has been submitted and is still waiting in
/// the unassigned queue (before any agent takes it).
pub fn is_queued_unassigned_status(status: &str) -> bool {
    matches!(status, "submitted" | "pending" | "queued")
}

fn apply_priority_to_pipeline_params(
    params: &mut ImagePipelineParams,
    priority: crate::offload::image_tasks::ImageTaskPriority,
) {
    params.high_priority = priority == crate::offload::image_tasks::ImageTaskPriority::High;
    params.priority = priority;
}

fn rewrite_submit_payload_priority(
    raw: &str,
    priority: crate::offload::image_tasks::ImageTaskPriority,
) -> Option<String> {
    let mut val: Value = serde_json::from_str(raw).ok()?;
    let obj = val.as_object_mut()?;
    if priority == crate::offload::image_tasks::ImageTaskPriority::Normal {
        obj.remove("priority");
    } else {
        obj.insert(
            "priority".to_string(),
            serde_json::json!(priority.wire_value()),
        );
    }
    serde_json::to_string(&val).ok()
}

/// Change the OffloadMQ priority of a queued (unassigned) image generation job,
/// updating both the upstream task and the stored `pipeline_params_json` so
/// subsequent stages (post-resize generation, post-generation upscale) and UI
/// snapshots reflect the new priority.
pub async fn set_job_priority(
    state: &AppState,
    user_id: i64,
    job_id: i64,
    priority: crate::offload::image_tasks::ImageTaskPriority,
) -> Result<JobDetail, AppError> {
    if priority == crate::offload::image_tasks::ImageTaskPriority::High
        && !is_admin(state, user_id).await?
    {
        return Err(AppError::Forbidden);
    }
    let job = image_generation::get_job(&state.db, job_id, user_id)
        .await?
        .ok_or(AppError::NotFound)?;
    if !is_queued_unassigned_status(&job.status) {
        return Err(AppError::Conflict(format!(
            "priority can only be changed while the job is queued (status={})",
            job.status
        )));
    }
    let task = image_generation::get_offload_task_by_job(&state.db, job.id)
        .await?
        .ok_or_else(|| AppError::Conflict("job has no queued OffloadMQ task".into()))?;
    if task.started_at.is_some()
        || task
            .last_poll_status
            .as_deref()
            .is_some_and(|s| !is_queued_unassigned_status(s))
    {
        return Err(AppError::Conflict(
            "task has already been picked up by an agent".into(),
        ));
    }

    let client = offload_factory::image_client(state).await?;
    let resp = client
        .set_task_priority(
            &OffloadTaskId {
                cap: task.offload_cap.clone(),
                id: task.offload_task_id.clone(),
            },
            priority,
        )
        .await?;

    let mut params = pipeline_params_for_job(&job);
    apply_priority_to_pipeline_params(&mut params, priority);
    let params_json = params
        .to_json()
        .map_err(|e| AppError::Internal(format!("pipeline params json: {e}")))?;
    image_generation::update_job_pipeline_params(&state.db, job.id, &params_json).await?;

    if let Some(updated_submit) = rewrite_submit_payload_priority(&task.submit_payload, priority) {
        image_generation::update_offload_task_submit_payload(&state.db, task.id, &updated_submit)
            .await
            .log_warn("update offload task submit_payload priority");
    }

    record_event(
        state,
        job.id,
        "offload.priority",
        "ok",
        Some(&format!(
            "cap={} id={} priority={}->{}",
            resp.id.cap, resp.id.id, resp.previous_priority, resp.priority
        )),
    )
    .await?;

    user_job_detail(state, job.id, user_id).await
}

pub async fn cancel_job(
    state: &AppState,
    user_id: i64,
    job_id: i64,
) -> Result<CancelJobOutcome, AppError> {
    let job = image_generation::get_job(&state.db, job_id, user_id)
        .await?
        .ok_or(AppError::NotFound)?;
    // Promotion and cancellation must agree on which stage owns the job.
    let _promotion_lock = if pipeline_params_for_job(&job).upscale.is_some() {
        Some(
            image_generation::try_lock_output_download(&state.db, job.id)
                .await?
                .ok_or_else(|| {
                    AppError::BadRequest("job is advancing stages; retry cancellation".into())
                })?,
        )
    } else {
        None
    };
    if is_terminal(&job.status) {
        return Err(AppError::BadRequest(format!(
            "job is already in terminal state: {}",
            job.status
        )));
    }
    let Some(task) = image_generation::get_offload_task_by_job(&state.db, job.id).await? else {
        let message = "Canceled before OffloadMQ task was created";
        image_generation::update_job_status(&state.db, job.id, "canceled", Some(message)).await?;
        record_event(state, job.id, "job.cancel", "ok", Some(message)).await?;
        return Ok(CancelJobOutcome {
            job_id: job.id,
            offload_cap: String::new(),
            offload_task_id: String::new(),
            status: "canceled".to_string(),
            message: message.to_string(),
        });
    };
    let resp = match send_offload_cancel(state, &task.offload_cap, &task.offload_task_id).await {
        Ok(r) => r,
        Err(e) => {
            if let Some(reason) = offload_task_missing_message(&e) {
                mark_poll_unreachable(state, job.id, &reason).await?;
                return Ok(CancelJobOutcome {
                    job_id: job.id,
                    offload_cap: task.offload_cap,
                    offload_task_id: task.offload_task_id,
                    status: "failed".to_string(),
                    message: reason,
                });
            }
            return Err(e);
        }
    };
    image_generation::update_job_status(&state.db, job.id, &resp.status, None).await?;
    if is_terminal(&resp.status) {
        image_generation::mark_offload_task_finished(&state.db, task.id).await?;
        // `cancelRequested` is not the end — the poll that sees `canceled`
        // frees the buckets then.
        release_job_buckets(state, job.id).await;
    }
    record_event(
        state,
        job.id,
        "offload.cancel",
        "ok",
        Some(&format!("status={} {}", resp.status, resp.message)),
    )
    .await?;
    Ok(CancelJobOutcome {
        job_id: job.id,
        offload_cap: resp.id.cap,
        offload_task_id: resp.id.id,
        status: resp.status,
        message: resp.message,
    })
}

#[derive(Debug)]
pub struct CancelJobOutcome {
    pub job_id: i64,
    pub offload_cap: String,
    pub offload_task_id: String,
    pub status: String,
    pub message: String,
}

pub async fn poll_job(state: &AppState, user_id: i64, job_id: i64) -> Result<PolledJob, AppError> {
    storage::operator(state)?;
    let job = image_generation::get_job(&state.db, job_id, user_id)
        .await?
        .ok_or(AppError::NotFound)?;
    let task = image_generation::get_offload_task_by_job(&state.db, job.id)
        .await?
        .ok_or_else(|| AppError::BadRequest("job has no offload task".into()))?;

    if is_terminal(&job.status) {
        if job.status == "completed" {
            reconcile_job_outputs_if_missing(state, &job, user_id).await?;
        }
        let progress = offload_progress_meta(&task);
        return Ok(PolledJob {
            output_files: output_files(state, job.id).await?,
            status: job.status,
            stage: task.last_poll_stage,
            error: job.error,
            started_at: progress.started_at,
            typical_runtime_seconds: progress.typical_runtime_seconds,
            submitted_at: progress.submitted_at,
            queued_seconds: progress.queued_seconds,
            execution_seconds: progress.execution_seconds,
        });
    }

    let poll = match poll_and_persist(state, &task).await {
        Ok(p) => p,
        Err(e) => {
            if let Some(reason) = offload_task_missing_message(&e) {
                mark_poll_unreachable(state, job.id, &reason).await?;
                let job = image_generation::get_job(&state.db, job.id, user_id)
                    .await?
                    .ok_or(AppError::NotFound)?;
                let progress = offload_progress_meta(&task);
                return Ok(PolledJob {
                    output_files: output_files(state, job.id).await?,
                    status: job.status,
                    stage: task.last_poll_stage,
                    error: job.error,
                    started_at: progress.started_at,
                    typical_runtime_seconds: progress.typical_runtime_seconds,
                    submitted_at: progress.submitted_at,
                    queued_seconds: progress.queued_seconds,
                    execution_seconds: progress.execution_seconds,
                });
            }
            return Err(e);
        }
    };
    record_poll_transition(state, job.id, "offload.poll", &task, &poll).await?;
    apply_poll_outcome_to_job(state, &job, &task, &poll).await?;

    // Re-read the offload task to pick up `started_at`/`finished_at` (set by
    // poll_and_persist the first time the agent began/finished executing).
    let task = image_generation::get_offload_task_by_job(&state.db, job.id)
        .await?
        .ok_or_else(|| AppError::BadRequest("job has no offload task".into()))?;
    let progress = offload_progress_meta(&task);
    let job = image_generation::get_job(&state.db, job.id, user_id)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(PolledJob {
        output_files: output_files(state, job.id).await?,
        status: job.status,
        stage: poll.stage,
        error: job.error,
        started_at: progress.started_at,
        typical_runtime_seconds: progress.typical_runtime_seconds,
        submitted_at: progress.submitted_at,
        queued_seconds: progress.queued_seconds,
        execution_seconds: progress.execution_seconds,
    })
}

/// Admin-triggered reconcile of a single job by id (any owner).
pub async fn reconcile_job(state: &AppState, job_id: i64) -> Result<(), AppError> {
    let job = image_generation::get_job_global(&state.db, job_id)
        .await?
        .ok_or(AppError::NotFound)?;
    reconcile_job_outputs_if_missing(state, &job, job.user_id).await
}

/// Background worker pass: advances pending jobs and reconciles completed ones
/// that are missing their output files.
pub async fn run_background_reconcile_pass(
    state: &AppState,
    batch_size: u64,
) -> Result<(), AppError> {
    let jobs = image_generation::list_jobs_for_background_worker(&state.db, batch_size).await?;
    for job in jobs {
        let outcome = match job.status.as_str() {
            "completed" => (
                "worker.reconcile",
                reconcile_job_outputs_if_missing(state, &job, job.user_id).await,
            ),
            // Everything else the pickup query returns is in flight — including the
            // raw upstream statuses (`queued`/`assigned`/`starting`) a poll mirrors
            // into the row. Matching a narrower list here would silently drop them.
            status if !is_terminal(status) => {
                ("worker.poll", background_poll_once(state, &job).await)
            }
            _ => continue,
        };
        if let (step, Err(e)) = outcome {
            record_event(state, job.id, step, "error", Some(&format!("{e}")))
                .await
                .log_warn("record pipeline error event");
        }
    }
    Ok(())
}

pub(super) async fn mark_poll_unreachable(
    state: &AppState,
    job_id: i64,
    reason: &str,
) -> Result<(), AppError> {
    image_generation::update_job_status(&state.db, job_id, "failed", Some(reason)).await?;
    if let Some(task) = image_generation::get_offload_task_by_job(&state.db, job_id).await? {
        image_generation::mark_offload_task_finished(&state.db, task.id).await?;
    }
    release_job_buckets(state, job_id).await;
    record_event(state, job_id, "offload.poll", "error", Some(reason)).await?;
    record_event(state, job_id, "job.finalize", "error", Some(reason)).await
}

/// Records a poll as a pipeline event only when it moved the task to a new
/// status. `task` must be the row read *before* the poll, so its
/// `last_poll_status` is the previous status.
///
/// Every in-flight job is polled by the job page, the SPA shell and the worker —
/// several times a minute — and logging each of those buried the timeline and
/// bloated every job-detail payload. The transitions are the part worth keeping;
/// the live stage is on the offload task row.
async fn record_poll_transition(
    state: &AppState,
    job_id: i64,
    step: &str,
    task: &image_generation::ImageOffloadTask,
    poll: &OffloadPollResponse,
) -> Result<(), AppError> {
    if !is_poll_transition(task.last_poll_status.as_deref(), &poll.status) {
        return Ok(());
    }
    record_event(state, job_id, step, "ok", Some(&poll_summary(poll))).await
}

fn is_poll_transition(previous_status: Option<&str>, polled_status: &str) -> bool {
    previous_status != Some(polled_status)
}

pub(super) fn poll_summary(poll: &OffloadPollResponse) -> String {
    format!(
        "status={} stage={}",
        poll.status,
        poll.stage.clone().unwrap_or_default()
    )
}

pub(super) fn offload_progress_meta(task: &image_generation::ImageOffloadTask) -> OffloadTiming {
    let queued_seconds = task
        .started_at
        .map(|started| (started - task.submitted_at).num_milliseconds() as f64 / 1000.0);
    let execution_seconds = task
        .started_at
        .zip(task.finished_at)
        .map(|(started, finished)| (finished - started).num_milliseconds() as f64 / 1000.0);
    OffloadTiming {
        started_at: task.started_at,
        typical_runtime_seconds: task.typical_runtime_seconds.filter(|s| *s > 0.0),
        submitted_at: Some(task.submitted_at),
        queued_seconds,
        execution_seconds,
    }
}

/// Polls the offload task and writes the latest poll snapshot to the DB.
pub(super) async fn poll_and_persist(
    state: &AppState,
    task: &image_generation::ImageOffloadTask,
) -> Result<OffloadPollResponse, AppError> {
    let client = offload_factory::image_client(state).await?;
    let poll = client
        .poll_task(&OffloadTaskId {
            cap: task.offload_cap.clone(),
            id: task.offload_task_id.clone(),
        })
        .await?;

    // Never write a delayed generation response into a row already replaced by
    // the upscale stage. Hold the promotion lock only for these DB writes.
    // The page, the SPA shell and the worker all poll the same job, so a busy
    // lock is routine, not an error: whoever holds it is already persisting a
    // fresh snapshot, and the next poll picks up the rest. Failing here would
    // surface as a hard poll error and kill clients that stop on the first one.
    let Some(_lock) = image_generation::try_lock_output_download(&state.db, task.job_id).await?
    else {
        return Ok(poll);
    };
    let current = image_generation::get_offload_task_by_job(&state.db, task.job_id).await?;
    if current.as_ref().is_some_and(|c| {
        c.offload_task_id != task.offload_task_id || c.offload_cap != task.offload_cap
    }) {
        return Ok(poll);
    }

    image_generation::update_offload_task_poll(
        &state.db,
        task.id,
        Some(&poll.status),
        poll.stage.as_deref(),
        poll.log.as_deref(),
        poll.output.as_ref().map(|v| v.to_string()).as_deref(),
        poll.typical_runtime_seconds.map(|d| d.as_secs_f64()),
    )
    .await?;
    // Stamp the real execution-start time the first time the agent actually
    // begins work (not while pending/queued/assigned), so the progress bar
    // measures run time rather than queue wait. Set-once via IS NULL filter.
    if matches!(poll.status.as_str(), "starting" | "running") {
        image_generation::mark_offload_task_started(&state.db, task.id).await?;
    }
    // Stamp the finish time the first time the task reaches a terminal status,
    // so execution duration (finished_at - started_at) can be computed and
    // displayed separately from queue-wait time. Set-once via IS NULL filter.
    if is_terminal(&poll.status) {
        image_generation::mark_offload_task_finished(&state.db, task.id).await?;
    }
    Ok(poll)
}

pub(super) fn extract_offload_error(poll: &OffloadPollResponse) -> &str {
    poll.output
        .as_ref()
        .and_then(|v| v.get("error").and_then(|e| e.as_str()))
        .unwrap_or("offload task failed")
}

pub(super) async fn mark_failed(
    state: &AppState,
    job_id: i64,
    poll: &OffloadPollResponse,
) -> Result<(), AppError> {
    let err = extract_offload_error(poll);
    image_generation::update_job_status(&state.db, job_id, poll.status.as_str(), Some(err)).await?;
    // Nothing will be downloaded from a failed or canceled task.
    release_job_buckets(state, job_id).await;
    record_event(state, job_id, "job.finalize", "error", Some(err)).await
}

/// Mirror OffloadMQ poll status into `image_generation_jobs.status` for in-flight tasks.
pub(super) async fn apply_poll_outcome_to_job(
    state: &AppState,
    job: &image_generation::ImageGenerationJob,
    task: &image_generation::ImageOffloadTask,
    poll: &OffloadPollResponse,
) -> Result<(), AppError> {
    // A slow poll may belong to generation after another poll promoted it.
    let current = image_generation::get_offload_task_by_job(&state.db, job.id).await?;
    if current.as_ref().is_some_and(|c| {
        c.offload_task_id != task.offload_task_id || c.offload_cap != task.offload_cap
    }) {
        return Ok(());
    }
    match poll.status.as_str() {
        // A completed pre-step is not a finished job: it hands its output bucket
        // to the real task, which is submitted now and polled from here on.
        "completed" if external_resize::is_pre_step(&task.offload_cap) => {
            promote_after_resize(state, job, task, poll).await?
        }
        "completed" if needs_upscale(job, task) => {
            promote_to_upscale(state, job, task, poll).await?
        }
        "completed" => {
            fetch_and_store_outputs(state, job.user_id, job, poll.output.clone()).await?
        }
        "failed" | "canceled" => mark_failed(state, job.id, poll).await?,
        status => {
            image_generation::update_job_status(&state.db, job.id, status, None).await?;
        }
    }
    Ok(())
}

fn needs_upscale(
    job: &image_generation::ImageGenerationJob,
    task: &image_generation::ImageOffloadTask,
) -> bool {
    pipeline_params_for_job(job).upscale.is_some() && !task.offload_cap.starts_with("img-utils.")
}

fn upscale_payload(params: &image_pipeline_params::UpscaleParams, filename: &str) -> Value {
    serde_json::json!({
        "workflow": params.workflow,
        "input_image": filename,
        "secondary_prompts": { "scale_multiplier": params.scale },
    })
}

/// The generation bucket becomes the upscaler input without a local resize or
/// download. Serialize promotion across foreground polls, workers and replicas.
async fn promote_to_upscale(
    state: &AppState,
    job: &image_generation::ImageGenerationJob,
    task: &image_generation::ImageOffloadTask,
    poll: &OffloadPollResponse,
) -> Result<(), AppError> {
    let Some(lock) = image_generation::try_lock_output_download(&state.db, job.id).await? else {
        return Ok(());
    };
    let current = image_generation::get_offload_task_by_job(&state.db, job.id)
        .await?
        .ok_or(AppError::NotFound)?;
    let fresh = image_generation::get_job_global(&state.db, job.id)
        .await?
        .ok_or(AppError::NotFound)?;
    if current.offload_task_id != task.offload_task_id
        || current.offload_cap != task.offload_cap
        || is_terminal(&fresh.status)
        || fresh.status == "cancelRequested"
    {
        return Ok(());
    }
    let params = pipeline_params_for_job(&fresh);
    let upscale = params
        .upscale
        .as_ref()
        .ok_or_else(|| AppError::Internal("missing upscale params".into()))?;
    let bucket = output_bucket_of(&current)?;
    let output = poll.output.clone().or_else(|| {
        current
            .last_poll_output
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok())
    });
    let Some(input) = external_resize::completed_output(output.as_ref(), Some(&bucket)) else {
        image_generation::update_job_status(
            &state.db,
            job.id,
            "failed",
            Some("generation finished without an output image to upscale"),
        )
        .await?;
        release_job_buckets(state, job.id).await;
        return Ok(());
    };
    let client = offload_factory::image_client(state).await?;
    let out = client.create_bucket(false).await?;
    let payload = upscale_payload(upscale, &input.filename);
    let submitted = client
        .submit_img_task_at_priority(
            &upscale.capability,
            payload,
            Some(&input.bucket_uid),
            &out.bucket_uid,
            None,
            params.queue_priority(),
        )
        .await;
    let (id, body) = match submitted {
        Ok(submitted) => submitted,
        Err(e) => {
            client
                .delete_bucket(&out.bucket_uid)
                .await
                .log_warn("cleanup failed upscale submission");
            return Err(e);
        }
    };
    image_generation::replace_offload_task(
        &state.db,
        current.id,
        &id.cap,
        &id.id,
        &body.to_string(),
    )
    .await?;
    state
        .watch
        .untrack(&current.offload_cap, &current.offload_task_id)
        .await;
    state.watch.track(&id.cap, &id.id).await;
    // Generation's old input is no longer needed. Its output is now the
    // upscaler's input and is released by the normal terminal bucket cleanup.
    if let Ok(old) = serde_json::from_str::<Value>(&current.submit_payload)
        && let Some(input) = old.get("file_bucket").and_then(Value::as_str)
    {
        client
            .delete_bucket(input)
            .await
            .log_warn("cleanup generation input");
    }
    image_generation::update_job_status(&state.db, job.id, "submitted", None).await?;
    record_event(
        state,
        job.id,
        "offload.upscale.submit",
        "ok",
        Some(&format!(
            "cap={} id={} scale={}",
            id.cap, id.id, upscale.scale
        )),
    )
    .await?;
    lock.rollback().await?;
    Ok(())
}

/// Submit the job's real task now that the resize pre-step has produced a smaller
/// input, and repoint the job's offload task row at it.
///
/// The resized image is never downloaded: it already sits in an OffloadMQ bucket,
/// which becomes the real task's input bucket directly.
pub(super) async fn promote_after_resize(
    state: &AppState,
    job: &image_generation::ImageGenerationJob,
    task: &image_generation::ImageOffloadTask,
    poll: &OffloadPollResponse,
) -> Result<(), AppError> {
    let fallback = external_resize::bucket_from_submit_payload(&task.submit_payload);
    let Some(resized) =
        external_resize::completed_output(poll.output.as_ref(), fallback.as_deref())
    else {
        // Retrying cannot help — the pre-step finished and produced nothing to use.
        let msg = "external resize finished without an output image";
        record_event(state, job.id, "offload.resize.promote", "error", Some(msg)).await?;
        image_generation::update_job_status(&state.db, job.id, "failed", Some(msg)).await?;
        // The pre-step's own buckets die with the job — the offload row still
        // describes them here, before `replace_offload_task` would overwrite it.
        release_job_buckets(state, job.id).await;
        return Ok(());
    };

    let fresh = image_generation::get_job_global(&state.db, job.id)
        .await?
        .unwrap_or_else(|| job.clone());
    let params = pipeline_params_for_job(&fresh);
    let client = offload_factory::image_client(state).await?;
    let output_bucket = client.create_bucket(false).await?;
    record_event(
        state,
        job.id,
        "offload.output_bucket.create",
        "ok",
        Some(&format!("bucket={}", output_bucket.bucket_uid)),
    )
    .await?;

    let payload = build_promoted_payload(&params, &resized.filename);
    let data_prep = data_preparation_map(&params.data_preparation);
    let (task_id, submit_payload) = client
        .submit_img_task_at_priority(
            crate::offload::base_capability(&params.capability),
            payload,
            Some(&resized.bucket_uid),
            &output_bucket.bucket_uid,
            data_prep.as_ref(),
            params.queue_priority(),
        )
        .await?;

    image_generation::replace_offload_task(
        &state.db,
        task.id,
        &task_id.cap,
        &task_id.id,
        &submit_payload.to_string(),
    )
    .await?;
    state
        .watch
        .untrack(&task.offload_cap, &task.offload_task_id)
        .await;
    state.watch.track(&task_id.cap, &task_id.id).await;
    image_generation::update_job_status(&state.db, job.id, "submitted", None).await?;
    record_event(
        state,
        job.id,
        "offload.submit",
        "ok",
        Some(&format!(
            "cap={} id={} resized_input={} (after external resize)",
            task_id.cap, task_id.id, resized.filename
        )),
    )
    .await?;
    Ok(())
}

/// The real task's payload, rebuilt from the job's stored pipeline params and
/// pointed at the resized file rather than the original upload.
pub(super) fn build_promoted_payload(params: &ImagePipelineParams, input_filename: &str) -> Value {
    let mut payload = serde_json::json!({
        "workflow": params.workflow,
        "prompt": params.prompt.trim(),
        "resolution": { "width": params.width, "height": params.height },
        "input_image": input_filename,
    });
    if params.override_negative
        && let Some(neg) = params
            .negative_prompt
            .as_deref()
            .filter(|s| !s.trim().is_empty())
    {
        payload["secondary_prompts"] = serde_json::json!({ "negative": neg });
    }
    if let Some(seed) = params.seed {
        payload["seed"] = serde_json::json!(seed);
    }
    if let Some(length) = params.video_length {
        payload["length"] = serde_json::json!(length);
    }
    image_pipeline_params::apply_workflow_params(&mut payload, &params.workflow_params);
    payload
}

pub(super) async fn send_offload_cancel(
    state: &AppState,
    cap: &str,
    id: &str,
) -> Result<crate::offload::CancelTaskResponse, AppError> {
    let client = offload_factory::image_client(state).await?;
    client
        .cancel_task(&OffloadTaskId {
            cap: cap.to_string(),
            id: id.to_string(),
        })
        .await
}

pub(super) async fn background_poll_once(
    state: &AppState,
    job: &image_generation::ImageGenerationJob,
) -> Result<(), AppError> {
    let Some(task) = image_generation::get_offload_task_by_job(&state.db, job.id).await? else {
        if !is_terminal(&job.status) {
            mark_poll_unreachable(state, job.id, OFFLOAD_TASK_MISSING).await?;
        }
        return Ok(());
    };
    if job.status == "cancelRequested" {
        match send_offload_cancel(state, &task.offload_cap, &task.offload_task_id).await {
            Ok(_) => {
                record_event(
                    state,
                    job.id,
                    "worker.offload.cancel",
                    "ok",
                    Some("re-send cancel for in-flight job"),
                )
                .await?;
            }
            Err(e) => {
                if let Some(reason) = offload_task_missing_message(&e) {
                    mark_poll_unreachable(state, job.id, &reason).await?;
                    return Ok(());
                }
                return Err(e);
            }
        }
    }
    let poll = match poll_and_persist(state, &task).await {
        Ok(p) => p,
        Err(e) => {
            if let Some(reason) = offload_task_missing_message(&e) {
                mark_poll_unreachable(state, job.id, &reason).await?;
                return Ok(());
            }
            return Err(e);
        }
    };
    record_poll_transition(state, job.id, "worker.offload.poll", &task, &poll)
        .await
        .log_warn("record poll event");
    apply_poll_outcome_to_job(state, job, &task, &poll).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        apply_priority_to_pipeline_params, is_poll_transition, is_queued_unassigned_status,
        rewrite_submit_payload_priority, upscale_payload,
    };
    use crate::{
        offload::image_tasks::ImageTaskPriority,
        services::image_pipeline_params::{ImagePipelineParams, UpscaleParams},
    };

    #[test]
    fn upscale_uses_original_bucket_image_and_scalar_knob() {
        let params = UpscaleParams {
            capability: "img-utils.seedvr2".into(),
            workflow: "upscale".into(),
            scale: 2.5,
        };
        let payload = upscale_payload(&params, "original.png");
        assert_eq!(
            payload,
            serde_json::json!({
                "workflow": "upscale", "input_image": "original.png",
                "secondary_prompts": {"scale_multiplier": 2.5},
            })
        );
        // No rescale/width/prompt fields: the upscaler consumes original pixels.
        assert!(payload.get("resolution").is_none());
    }

    #[test]
    fn poll_event_only_on_status_change() {
        assert!(
            is_poll_transition(None, "pending"),
            "first poll of a task is recorded"
        );
        assert!(is_poll_transition(Some("pending"), "running"));
        assert!(
            !is_poll_transition(Some("running"), "running"),
            "repeat polls are not"
        );
    }

    #[test]
    fn queued_unassigned_status_matches_pre_claim_states_only() {
        for queued in ["submitted", "pending", "queued"] {
            assert!(is_queued_unassigned_status(queued), "{queued}");
        }
        for not_queued in [
            "created",
            "assigned",
            "starting",
            "running",
            "cancelRequested",
            "completed",
            "failed",
            "canceled",
        ] {
            assert!(!is_queued_unassigned_status(not_queued), "{not_queued}");
        }
    }

    #[test]
    fn priority_updates_pipeline_params_and_submit_payload_roundtrip() {
        let mut params: ImagePipelineParams = serde_json::from_value(serde_json::json!({
            "capability": "imggen.flux",
            "prompt": "a cat",
            "width": 1024,
            "height": 1024,
            "workflow": "txt2img"
        }))
        .unwrap();
        assert_eq!(params.queue_priority(), ImageTaskPriority::Normal);

        apply_priority_to_pipeline_params(&mut params, ImageTaskPriority::High);
        let high_json = params.to_json().unwrap();
        assert!(high_json.contains("\"high_priority\":true"));
        let restored = ImagePipelineParams::from_json(&high_json).unwrap();
        assert!(restored.high_priority);
        assert_eq!(restored.queue_priority(), ImageTaskPriority::High);

        apply_priority_to_pipeline_params(&mut params, ImageTaskPriority::Normal);
        let normal_json = params.to_json().unwrap();
        assert!(!normal_json.contains("high_priority"));
        let restored = ImagePipelineParams::from_json(&normal_json).unwrap();
        assert!(!restored.high_priority);
        assert_eq!(restored.queue_priority(), ImageTaskPriority::Normal);

        let submit = r#"{"capability":"imggen.flux","urgent":false}"#;
        let elevated = rewrite_submit_payload_priority(submit, ImageTaskPriority::High).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&elevated).unwrap()["priority"],
            2
        );
        let demoted =
            rewrite_submit_payload_priority(&elevated, ImageTaskPriority::Normal).unwrap();
        assert!(
            serde_json::from_str::<serde_json::Value>(&demoted)
                .unwrap()
                .get("priority")
                .is_none()
        );
    }
}
