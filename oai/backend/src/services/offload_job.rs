//! Generic poll / cancel / reconcile driver shared by every offload-job feature.
//!
//! The lifecycle of a submitted task is identical across features: poll the
//! upstream task, and on `completed` persist the result, on `failed`/`canceled`
//! flip the local status, otherwise record progress. Only two things vary per
//! feature — which OffloadMQ client to poll with, and how to persist a completed
//! result. A feature supplies both by implementing [`JobReconciler`]; everything
//! else (the state machine, "task missing" handling, the background batch loop)
//! lives here.

use crate::error::ResultExt;
use async_trait::async_trait;
use sea_orm::EntityTrait;

use crate::{
    db::offload_jobs::{self, OffloadJobEntity, OffloadJobModel},
    error::AppError,
    offload::task_status::{self, NormalizedPoll, OffloadPoller},
    state::AppState,
};

pub struct CancelOutcome {
    pub job_id: i64,
    pub status: String,
    pub message: String,
}

/// Why a single reconcile attempt failed.
enum ReconcileFailure {
    /// The task finished, but its result can never be persisted — an output too
    /// large for the processing limit, or bytes that will not decode. Every
    /// retry re-downloads the same payload and fails identically, so the job is
    /// marked failed instead of being left in flight forever.
    Permanent(String),
    /// OffloadMQ unreachable, storage blip, API token not configured yet — the
    /// job stays in flight and the next tick retries it.
    Transient(AppError),
}

/// Classify an error raised while persisting a *completed* task's result.
///
/// Only `BadRequest` is permanent: it is what the processing layer returns when
/// the payload itself is unusable. Everything else (`ExternalService`,
/// `Database`, `Internal`) describes the environment rather than the payload and
/// is worth retrying. Errors from building the poller or polling are never
/// routed here — an unset API key surfaces as `BadRequest` too, and must not
/// fail every in-flight job.
fn classify_completed_failure(e: AppError) -> ReconcileFailure {
    match e {
        AppError::BadRequest(msg) => ReconcileFailure::Permanent(msg),
        other => ReconcileFailure::Transient(other),
    }
}

/// Per-feature glue for the generic driver. Implement on a zero-sized marker
/// type (e.g. `struct TtsReconciler;`).
#[async_trait]
pub trait JobReconciler: Send + Sync
where
    <Self::Entity as EntityTrait>::Model: OffloadJobModel,
{
    /// The SeaORM entity backing this feature's job table.
    type Entity: OffloadJobEntity + Send + Sync;

    /// Short label used in worker log lines, e.g. `"tts"`.
    fn label(&self) -> &'static str;

    /// Message used when a failed task carries no error text of its own.
    fn failure_fallback(&self) -> &'static str {
        "task failed"
    }

    /// Build the OffloadMQ poller for this feature (chat client vs image client).
    async fn poller(&self, state: &AppState) -> Result<Box<dyn OffloadPoller>, AppError>;

    /// Persist the result of a *completed* task (text, audio blob, output files…).
    /// The failed / canceled / in-progress transitions are handled generically
    /// and never reach this method.
    async fn on_completed(
        &self,
        state: &AppState,
        job: &<Self::Entity as EntityTrait>::Model,
        poll: &NormalizedPoll,
    ) -> Result<(), AppError>;

    /// Called on *every* poll, before the status transition is applied, for
    /// features that track extra per-poll fields (execution start, runtime
    /// estimate). Default: record nothing.
    async fn on_poll(
        &self,
        _state: &AppState,
        _job: &<Self::Entity as EntityTrait>::Model,
        _poll: &NormalizedPoll,
    ) -> Result<(), AppError> {
        Ok(())
    }
}

/// Drop the OffloadMQ bucket a finished job owned.
///
/// Buckets are a metered resource on the server (a per-key count cap and a size
/// cap), and the only thing that would otherwise remove them is the 24 h TTL
/// sweep. Input buckets carry `rm_after_task` so the server reaps them when the
/// agent resolves the task, but that never fires for a task canceled while
/// queued — and output buckets, which must survive until we download from them,
/// carry no such flag at all. So every terminal transition releases the bucket
/// here, explicitly.
///
/// Best-effort by design: the job has already reached its final state and its
/// result is stored, so a cleanup failure must not undo any of that. The worst
/// case is the bucket surviving to its TTL, exactly as before.
///
/// Also untracks the job's OffloadMQ task on the shared [`crate::offload::watch::TaskWatch`]
/// connection — every terminal transition in this file funnels through here
/// (directly or via [`release_bucket_for`]/[`fail_and_release`]), so this is
/// the single place that needs to know "this task is done, stop watching it"
/// for all five offload-job features.
async fn release_bucket<M: OffloadJobModel>(
    state: &AppState,
    poller: &dyn OffloadPoller,
    label: &str,
    job: &M,
) {
    if let (Some(cap), Some(task_id)) = (job.offload_cap(), job.offload_task_id()) {
        state.watch.untrack(cap, task_id).await;
    }
    let Some(bucket) = job.bucket_uid() else {
        return;
    };
    if let Err(e) = poller.delete_bucket(bucket).await {
        tracing::warn!(
            "{label}: failed to release bucket {bucket} of job {}: {e}",
            job.id()
        );
    }
}

/// [`release_bucket`] for the finalizing paths that have no poller in hand.
/// Untracks unconditionally (that doesn't need a poller); builds one only if
/// there's also a bucket to release.
async fn release_bucket_for<R>(
    reconciler: &R,
    state: &AppState,
    job: &<R::Entity as EntityTrait>::Model,
) where
    R: JobReconciler,
    <R::Entity as EntityTrait>::Model: OffloadJobModel,
{
    if job.bucket_uid().is_none() {
        if let (Some(cap), Some(task_id)) = (job.offload_cap(), job.offload_task_id()) {
            state.watch.untrack(cap, task_id).await;
        }
        return;
    }
    match reconciler.poller(state).await {
        Ok(poller) => release_bucket(state, poller.as_ref(), reconciler.label(), job).await,
        Err(e) => {
            if let (Some(cap), Some(task_id)) = (job.offload_cap(), job.offload_task_id()) {
                state.watch.untrack(cap, task_id).await;
            }
            tracing::warn!(
                "{}: no client to release the bucket of job {}: {e}",
                reconciler.label(),
                job.id()
            );
        }
    }
}

/// Mark a job failed and hand its bucket back — the finalization used by the
/// paths outside [`reconcile_one`] (a result that can never be persisted, an
/// upstream task that no longer exists). Nothing will read the bucket after
/// this, so keeping it would strand server storage until the TTL.
async fn fail_and_release<R>(
    reconciler: &R,
    state: &AppState,
    job: &<R::Entity as EntityTrait>::Model,
    reason: &str,
) -> Result<(), AppError>
where
    R: JobReconciler,
    <R::Entity as EntityTrait>::Model: OffloadJobModel,
{
    offload_jobs::update_status::<R::Entity>(&state.db, job.id(), "failed", None, Some(reason))
        .await?;
    release_bucket_for(reconciler, state, job).await;
    Ok(())
}

/// Poll a single job once and apply the resulting transition. Used by both the
/// foreground `poll_job` and the background `reconcile_pass`.
async fn reconcile_one<R>(
    reconciler: &R,
    state: &AppState,
    job: &<R::Entity as EntityTrait>::Model,
    cap: &str,
    task_id: &str,
) -> Result<(), ReconcileFailure>
where
    R: JobReconciler,
    <R::Entity as EntityTrait>::Model: OffloadJobModel,
{
    let poller = reconciler
        .poller(state)
        .await
        .map_err(ReconcileFailure::Transient)?;
    let poll = poller
        .poll(cap, task_id)
        .await
        .map_err(ReconcileFailure::Transient)?;
    reconciler
        .on_poll(state, job, &poll)
        .await
        .map_err(ReconcileFailure::Transient)?;
    match poll.status.as_str() {
        "completed" => {
            reconciler
                .on_completed(state, job, &poll)
                .await
                .map_err(classify_completed_failure)?;
            // Only once the result is safely persisted: a failure above leaves
            // the job in flight, and the next attempt still needs the bucket.
            release_bucket(state, poller.as_ref(), reconciler.label(), job).await;
        }
        "failed" => {
            let err = task_status::extract_error_text(&poll.output, reconciler.failure_fallback());
            offload_jobs::update_status::<R::Entity>(
                &state.db,
                job.id(),
                "failed",
                None,
                Some(&err),
            )
            .await
            .map_err(ReconcileFailure::Transient)?;
            release_bucket(state, poller.as_ref(), reconciler.label(), job).await;
        }
        "canceled" => {
            offload_jobs::update_status::<R::Entity>(&state.db, job.id(), "canceled", None, None)
                .await
                .map_err(ReconcileFailure::Transient)?;
            release_bucket(state, poller.as_ref(), reconciler.label(), job).await;
        }
        other => {
            offload_jobs::update_status::<R::Entity>(
                &state.db,
                job.id(),
                other,
                poll.stage.as_deref(),
                None,
            )
            .await
            .map_err(ReconcileFailure::Transient)?;
        }
    }
    Ok(())
}

/// Foreground poll: advance one in-flight job and return the refreshed row.
/// Terminal or not-yet-submitted jobs are returned unchanged.
pub async fn poll_job<R>(
    reconciler: &R,
    state: &AppState,
    user_id: i64,
    job_id: i64,
) -> Result<<R::Entity as EntityTrait>::Model, AppError>
where
    R: JobReconciler,
    <R::Entity as EntityTrait>::Model: OffloadJobModel,
{
    let job = offload_jobs::get_job::<R::Entity>(&state.db, job_id, user_id)
        .await?
        .ok_or(AppError::NotFound)?;
    if task_status::is_terminal(job.status()) {
        return Ok(job);
    }
    let (Some(cap), Some(task_id)) = (
        job.offload_cap().map(str::to_string),
        job.offload_task_id().map(str::to_string),
    ) else {
        return Ok(job);
    };
    if let Err(e) = reconcile_one(reconciler, state, &job, &cap, &task_id).await {
        match e {
            ReconcileFailure::Permanent(reason) => {
                fail_and_release(reconciler, state, &job, &reason).await?;
            }
            ReconcileFailure::Transient(e) => {
                if let Some(reason) = task_status::offload_task_missing_message(&e) {
                    fail_and_release(reconciler, state, &job, &reason).await?;
                } else {
                    return Err(e);
                }
            }
        }
    }
    offload_jobs::get_job::<R::Entity>(&state.db, job_id, user_id)
        .await?
        .ok_or(AppError::NotFound)
}

/// Request cancellation of an in-flight job. Cancels the upstream task when one
/// exists, otherwise marks the local row canceled.
pub async fn cancel_job<R>(
    reconciler: &R,
    state: &AppState,
    user_id: i64,
    job_id: i64,
) -> Result<CancelOutcome, AppError>
where
    R: JobReconciler,
    <R::Entity as EntityTrait>::Model: OffloadJobModel,
{
    let job = offload_jobs::get_job::<R::Entity>(&state.db, job_id, user_id)
        .await?
        .ok_or(AppError::NotFound)?;
    if task_status::is_terminal(job.status()) {
        return Err(AppError::BadRequest(format!(
            "job is already in terminal state: {}",
            job.status()
        )));
    }

    let (Some(cap), Some(task_id)) = (
        job.offload_cap().map(str::to_string),
        job.offload_task_id().map(str::to_string),
    ) else {
        let message = "Canceled before OffloadMQ task was created";
        offload_jobs::update_status::<R::Entity>(
            &state.db,
            job.id(),
            "canceled",
            None,
            Some(message),
        )
        .await?;
        release_bucket_for(reconciler, state, &job).await;
        return Ok(CancelOutcome {
            job_id: job.id(),
            status: "canceled".into(),
            message: message.into(),
        });
    };

    let poller = reconciler.poller(state).await?;
    match poller.cancel(&cap, &task_id).await {
        Ok(resp) => {
            offload_jobs::update_status::<R::Entity>(&state.db, job.id(), &resp.status, None, None)
                .await?;
            // `cancelRequested` is not the end: the agent may still be working,
            // and the poll that observes `canceled` releases the bucket then.
            if task_status::is_terminal(&resp.status) {
                release_bucket(state, poller.as_ref(), reconciler.label(), &job).await;
            }
            Ok(CancelOutcome {
                job_id: job.id(),
                status: resp.status,
                message: resp.message,
            })
        }
        Err(e) => {
            if let Some(reason) = task_status::offload_task_missing_message(&e) {
                offload_jobs::update_status::<R::Entity>(
                    &state.db,
                    job.id(),
                    "failed",
                    None,
                    Some(&reason),
                )
                .await?;
                release_bucket(state, poller.as_ref(), reconciler.label(), &job).await;
                Ok(CancelOutcome {
                    job_id: job.id(),
                    status: "failed".into(),
                    message: reason,
                })
            } else {
                Err(e)
            }
        }
    }
}

/// Background worker pass: advance every non-terminal job, oldest first.
/// "Task missing" marks the job failed; other poll errors are logged and skipped
/// so a single bad job (or OffloadMQ being down) never aborts the batch.
pub async fn reconcile_pass<R>(
    reconciler: &R,
    state: &AppState,
    batch_size: u64,
) -> Result<(), AppError>
where
    R: JobReconciler,
    <R::Entity as EntityTrait>::Model: OffloadJobModel,
{
    let jobs =
        offload_jobs::list_jobs_for_background_worker::<R::Entity>(&state.db, batch_size).await?;
    for job in jobs {
        let (Some(cap), Some(task_id)) = (
            job.offload_cap().map(str::to_string),
            job.offload_task_id().map(str::to_string),
        ) else {
            continue;
        };
        match reconcile_one(reconciler, state, &job, &cap, &task_id).await {
            Ok(()) => {}
            Err(ReconcileFailure::Permanent(reason)) => {
                tracing::warn!(
                    "{} job {} failed permanently, not retrying: {reason}",
                    reconciler.label(),
                    job.id()
                );
                fail_and_release(reconciler, state, &job, &reason)
                    .await
                    .log_warn("mark job failed");
            }
            Err(ReconcileFailure::Transient(e)) => {
                if let Some(reason) = task_status::offload_task_missing_message(&e) {
                    fail_and_release(reconciler, state, &job, &reason)
                        .await
                        .log_warn("mark job failed");
                } else {
                    tracing::warn!(
                        "{} poll failed for job {}: {e}",
                        reconciler.label(),
                        job.id()
                    );
                }
            }
        }
    }
    Ok(())
}
