//! TTS job orchestration: persist text-to-speech jobs, submit to OffloadMQ
//! `tts.*` tasks, and persist the synthesized audio blob (via OpenDAL) on
//! completion. The poll/cancel/reconcile state machine is the shared
//! [`offload_job`] driver; this module supplies only the TTS-specific pieces:
//! capability listing, job submission, and the completed-result handler.

use async_trait::async_trait;
use base64::Engine;
use serde::Serialize;

use crate::{
    db::{entities::tts_jobs::Entity as TtsJobEntity, generation_parameters, offload_jobs, tts},
    error::{AppError, ResultExt},
    offload::{
        task_status::NormalizedPoll,
        tts::{FISH_AUDIO_CAPABILITY, FishAudioOptions, ReferencePrompt, TtsPayload},
    },
    services::{
        offload_factory,
        offload_job::{self, CancelOutcome, JobReconciler},
        storage,
    },
    state::AppState,
};

#[derive(Debug, Serialize)]
pub struct TtsCapability {
    pub base: String,
    pub voices: Vec<String>,
    pub raw: String,
    pub online: bool,
    pub last_available_at: String,
}

pub struct StartJobParams {
    pub capability: String,
    pub voice: String,
    pub text: String,
    pub fishaudios2: Option<FishAudioOptions>,
    pub reference_text: Option<String>,
    pub reference: Option<ReferenceInput>,
}

pub const MAX_REFERENCE_BYTES: usize = 16 * 1024 * 1024;

pub enum ReferenceInput {
    Upload(Vec<u8>),
    Job(i64),
}

pub struct JobDetail {
    pub job: tts::TtsJob,
}

/// Drives the generic poll/cancel/reconcile lifecycle for TTS jobs.
struct TtsReconciler;

#[async_trait]
impl JobReconciler for TtsReconciler {
    type Entity = TtsJobEntity;

    fn label(&self) -> &'static str {
        "tts"
    }

    fn failure_fallback(&self) -> &'static str {
        "tts task failed"
    }

    async fn poller(
        &self,
        state: &AppState,
    ) -> Result<Box<dyn crate::offload::task_status::OffloadPoller>, AppError> {
        Ok(Box::new(offload_factory::chat_client(state).await?))
    }

    async fn on_completed(
        &self,
        state: &AppState,
        job: &tts::TtsJob,
        poll: &NormalizedPoll,
    ) -> Result<(), AppError> {
        let Some(output) = poll.output.as_ref() else {
            return fail(state, job.id, "tts task returned no output").await;
        };
        let b64 = output
            .get("audio_data_base64")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());
        let Some(b64) = b64 else {
            return fail(state, job.id, "tts task output missing audio_data_base64").await;
        };
        let content_type = output
            .get("content_type")
            .and_then(|v| v.as_str())
            .unwrap_or("audio/wav")
            .to_string();
        let bytes = match base64::engine::general_purpose::STANDARD.decode(b64) {
            Ok(b) => b,
            Err(e) => {
                return fail(state, job.id, &format!("invalid audio_data_base64: {e}")).await;
            }
        };
        let path = audio_storage_path(job.user_id, job.id, &job.text, &content_type);
        let op = storage::operator(state)?;
        storage::write(op, &path, bytes.clone()).await?;
        tts::set_audio(&state.db, job.id, &path, &content_type, bytes.len() as i64).await?;
        let filename = path.rsplit('/').next().unwrap_or(&path).to_string();
        if let Err(e) = record_tts_generation_parameters(state, job, &filename, &content_type).await
        {
            tracing::warn!(
                "failed to record generation parameters for tts job {}: {e}",
                job.id
            );
        }
        Ok(())
    }
}

async fn fail(state: &AppState, job_id: i64, message: &str) -> Result<(), AppError> {
    offload_jobs::update_status::<TtsJobEntity>(&state.db, job_id, "failed", None, Some(message))
        .await
}

pub async fn list_tts_capabilities(state: &AppState) -> Result<Vec<TtsCapability>, AppError> {
    let client = offload_factory::chat_client(state).await?;
    let now = chrono::Utc::now().to_rfc3339();
    let caps = client.list_capabilities_with_prefix("tts.").await?;
    Ok(caps
        .into_iter()
        .map(|c| TtsCapability {
            base: c.base,
            voices: c.tags,
            raw: c.raw,
            online: true,
            last_available_at: now.clone(),
        })
        .collect())
}

pub async fn start_job(
    state: &AppState,
    user_id: i64,
    req: StartJobParams,
) -> Result<i64, AppError> {
    let op = storage::operator(state)?;

    let text = req.text.trim();
    if text.is_empty() {
        return Err(AppError::BadRequest("text is required".into()));
    }
    if req.capability.is_empty() {
        return Err(AppError::BadRequest("capability is required".into()));
    }
    if !req.capability.starts_with("tts.") {
        return Err(AppError::BadRequest(
            "capability must start with `tts.`".into(),
        ));
    }
    let fish_audio = req.capability == FISH_AUDIO_CAPABILITY;
    let voice = match req.voice.trim() {
        "" if fish_audio => "default",
        voice => voice,
    };
    if voice.is_empty() {
        return Err(AppError::BadRequest("voice is required".into()));
    }
    let model = req.capability.trim_start_matches("tts.").to_string();
    if model.is_empty() {
        return Err(AppError::BadRequest("invalid tts capability".into()));
    }
    if !fish_audio
        && (req.fishaudios2.is_some() || req.reference.is_some() || req.reference_text.is_some())
    {
        return Err(AppError::BadRequest(
            "Fish Audio options require tts.fishaudios2".into(),
        ));
    }
    if fish_audio && (text.contains('\0') || text.chars().count() > 6000) {
        return Err(AppError::BadRequest(
            "Fish Audio text must be at most 6000 characters without NUL".into(),
        ));
    }
    if let Some(options) = &req.fishaudios2 {
        options.validate()?;
    }

    let reference = match (req.reference, req.reference_text) {
        (None, None) => None,
        (Some(input), Some(transcript)) if voice == "default" => {
            let transcript = transcript.trim();
            if transcript.is_empty() || transcript.contains('\0') || transcript.chars().count() > 2000 {
                return Err(AppError::BadRequest(
                    "reference_text must contain 1–2000 characters without NUL".into(),
                ));
            }
            let bytes = match input {
                ReferenceInput::Upload(bytes) => bytes,
                ReferenceInput::Job(id) => {
                    let source = offload_jobs::get_job::<TtsJobEntity>(&state.db, id, user_id)
                        .await?
                        .ok_or(AppError::NotFound)?;
                    let reference = source.reference.ok_or(AppError::NotFound)?;
                    storage::read(op, &reference_path(user_id, id, reference.format)).await?
                }
            };
            let format = reference_format(&bytes)?;
            Some((tts::ReferenceAudio { format, text: transcript.to_owned() }, bytes))
        }
        _ => return Err(AppError::BadRequest(
            "Voice cloning requires both a reference clip and transcript and uses the default voice".into(),
        )),
    };
    let client = offload_factory::chat_client(state).await?;
    let job_id = state.next_id();
    let reference_path = reference
        .as_ref()
        .map(|(meta, _)| reference_path(user_id, job_id, meta.format));
    if let (Some((_, bytes)), Some(path)) = (&reference, &reference_path) {
        storage::write(op, path, bytes.clone()).await?;
    }
    let job = tts::create_job(
        &state.db,
        tts::NewJobInput {
            id: job_id,
            user_id,
            text,
            capability: &req.capability,
            voice,
            model: &model,
            fishaudios2: req.fishaudios2,
            reference: reference.as_ref().map(|(meta, _)| meta.clone()),
        },
    )
    .await;
    let job = match job {
        Ok(job) => job,
        Err(error) => {
            if let Some(path) = &reference_path {
                storage::delete(op, path)
                    .await
                    .log_warn("remove unlinked TTS reference");
            }
            return Err(error);
        }
    };

    let mut bucket = None;
    let result = async {
        if let Some((meta, bytes)) = reference {
            let storage_client = client.bucket_client();
            let uid = storage_client.create_bucket(true).await?.bucket_uid;
            let uid = bucket.insert(uid);
            storage_client
                .upload_bucket_file(
                    uid,
                    bytes,
                    meta.format.filename(),
                    meta.format.content_type(),
                )
                .await?;
        }
        let payload = TtsPayload {
            model: &model,
            voice,
            input: text,
            fishaudios2: job.fishaudios2.as_ref(),
            reference: job.reference.as_ref().map(|meta| ReferencePrompt {
                reference_audio: meta.format.filename(),
                reference_text: &meta.text,
            }),
        };
        let task_id = client
            .submit_tts_task(&req.capability, payload, bucket.as_deref())
            .await?;
        if let Err(error) = offload_jobs::set_offload_task::<TtsJobEntity>(
            &state.db,
            job_id,
            &task_id.cap,
            &task_id.id,
            bucket.as_deref(),
        )
        .await
        {
            client
                .cancel_task(&task_id)
                .await
                .log_warn("cancel unlinked TTS task");
            return Err(error);
        }
        state.watch.track(&task_id.cap, &task_id.id).await;
        Ok(job_id)
    }
    .await;
    if let Err(error) = &result {
        if let Some(uid) = &bucket {
            client
                .delete_bucket(uid)
                .await
                .log_warn("remove TTS submission bucket");
        }
        fail(state, job_id, &error.to_string())
            .await
            .log_warn("mark TTS submission failed");
    }
    result
}

fn reference_format(bytes: &[u8]) -> Result<tts::ReferenceFormat, AppError> {
    if bytes.len() > MAX_REFERENCE_BYTES {
        return Err(AppError::BadRequest(
            "reference_audio must be at most 16 MiB".into(),
        ));
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE") {
        return Ok(tts::ReferenceFormat::Wav);
    }
    if bytes.starts_with(b"ID3") || matches!(bytes, [0xff, next, ..] if next & 0xe0 == 0xe0) {
        return Ok(tts::ReferenceFormat::Mp3);
    }
    Err(AppError::BadRequest(
        "reference_audio must be a WAV or MP3 file".into(),
    ))
}

fn reference_path(user_id: i64, job_id: i64, format: tts::ReferenceFormat) -> String {
    format!(
        "users/{user_id}/tts/references/{job_id}/{}",
        format.filename()
    )
}

pub async fn retry_job(state: &AppState, user_id: i64, job_id: i64) -> Result<i64, AppError> {
    let job = offload_jobs::get_job::<TtsJobEntity>(&state.db, job_id, user_id)
        .await?
        .ok_or(AppError::NotFound)?;
    if !matches!(job.status.as_str(), "failed" | "canceled") {
        return Err(AppError::BadRequest(format!(
            "only failed or canceled jobs can be retried (status={})",
            job.status
        )));
    }
    start_job(
        state,
        user_id,
        StartJobParams {
            capability: job.capability,
            voice: job.voice,
            text: job.text,
            fishaudios2: job.fishaudios2,
            reference: job.reference.as_ref().map(|_| ReferenceInput::Job(job.id)),
            reference_text: job.reference.map(|reference| reference.text),
        },
    )
    .await
}

pub async fn cancel_job(
    state: &AppState,
    user_id: i64,
    job_id: i64,
) -> Result<CancelOutcome, AppError> {
    offload_job::cancel_job(&TtsReconciler, state, user_id, job_id).await
}

pub async fn delete_job(state: &AppState, user_id: i64, job_id: i64) -> Result<(), AppError> {
    let job = offload_jobs::get_job::<TtsJobEntity>(&state.db, job_id, user_id)
        .await?
        .ok_or(AppError::NotFound)?;
    if let Some(path) = job.audio_storage_path.as_deref() {
        let op = storage::operator(state)?;
        storage::delete(op, path).await?;
    }
    if let Some(reference) = job.reference {
        let op = storage::operator(state)?;
        storage::delete(op, &reference_path(user_id, job_id, reference.format)).await?;
    }
    offload_jobs::delete_job::<TtsJobEntity>(&state.db, job_id, user_id).await
}

pub async fn poll_job(
    state: &AppState,
    user_id: i64,
    job_id: i64,
) -> Result<tts::TtsJob, AppError> {
    offload_job::poll_job(&TtsReconciler, state, user_id, job_id).await
}

pub async fn user_job_detail(
    state: &AppState,
    job_id: i64,
    user_id: i64,
) -> Result<JobDetail, AppError> {
    let job = offload_jobs::get_job::<TtsJobEntity>(&state.db, job_id, user_id)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(JobDetail { job })
}

pub async fn list_user_jobs(
    state: &AppState,
    user_id: i64,
    limit: u64,
) -> Result<Vec<tts::TtsJob>, AppError> {
    offload_jobs::list_jobs::<TtsJobEntity>(&state.db, user_id, limit).await
}

/// Returns `(bytes, content_type)` for the synthesized audio. Errors with
/// `NotFound` until the job completes.
pub async fn audio_bytes(
    state: &AppState,
    user_id: i64,
    job_id: i64,
) -> Result<(Vec<u8>, String), AppError> {
    let job = offload_jobs::get_job::<TtsJobEntity>(&state.db, job_id, user_id)
        .await?
        .ok_or(AppError::NotFound)?;
    let Some(path) = job.audio_storage_path else {
        return Err(AppError::NotFound);
    };
    let content_type = job
        .audio_content_type
        .unwrap_or_else(|| "audio/wav".to_string());
    let op = storage::operator(state)?;
    let bytes = storage::read(op, &path).await?;
    Ok((bytes, content_type))
}

/// Background worker pass: advances in-flight TTS jobs.
pub async fn run_background_reconcile_pass(
    state: &AppState,
    batch_size: u64,
) -> Result<(), AppError> {
    offload_job::reconcile_pass(&TtsReconciler, state, batch_size).await
}

async fn record_tts_generation_parameters(
    state: &AppState,
    job: &tts::TtsJob,
    filename: &str,
    content_type: &str,
) -> Result<(), AppError> {
    let parameters = serde_json::json!({
        "source": "audio",
        "job_id": job.id.to_string(),
        "text": job.text,
        "capability": job.capability,
        "model": job.model,
        "voice": job.voice,
        "fishaudios2": job.fishaudios2,
        "content_type": content_type,
        "created_at": job.created_at.to_rfc3339(),
    });
    generation_parameters::upsert(
        &state.db,
        generation_parameters::UpsertInput {
            id: state.next_id(),
            user_id: job.user_id,
            filename,
            source: "audio",
            parameters,
        },
    )
    .await
}

fn audio_storage_path(user_id: i64, job_id: i64, text: &str, content_type: &str) -> String {
    let ext = match content_type {
        ct if ct.contains("mpeg") => "mp3",
        ct if ct.contains("ogg") => "ogg",
        ct if ct.contains("flac") => "flac",
        ct if ct.contains("aac") => "aac",
        _ => "wav",
    };
    let slug = sanitize_filename_slug(text, 50);
    format!("users/{user_id}/tts/{slug}-{job_id}.{ext}")
}

/// Build a filesystem-safe slug from arbitrary input text: keep ASCII
/// alphanumerics and `-`, collapse everything else into single underscores,
/// trim edges, truncate to `max_chars`. Falls back to `"speech"` if nothing
/// printable remains.
pub fn sanitize_filename_slug(input: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(max_chars);
    let mut prev_underscore = false;
    for ch in input.chars() {
        if out.chars().count() >= max_chars {
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '-' {
            out.push(ch);
            prev_underscore = false;
        } else if !prev_underscore {
            out.push('_');
            prev_underscore = true;
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "speech".to_string()
    } else {
        trimmed.to_string()
    }
}
