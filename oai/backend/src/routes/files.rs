//! File browser for the authenticated user (list + bulk cleanup).
//!
//! RBAC: every query is scoped to the caller's `user_id`. File bytes are served by
//! `GET /api/images/files/{id}` with the same ownership check.

use std::collections::HashSet;
use std::sync::Arc;

use axum::{Json, extract::State};
use serde::{Deserialize, Serialize};

use axum::extract::Query;

use crate::{
    db::{
        entities::tts_jobs::Entity as TtsJobEntity, generation_parameters, image_generation,
        offload_jobs,
    },
    error::AppError,
    middleware::AuthenticatedUser,
    services::image_jobs,
    state::AppState,
};

/// Cap on how many files a single browse request returns.
const FILE_LIST_LIMIT: u64 = 500;
const IMAGE_LIBRARY_DEFAULT_LIMIT: u64 = 60;
const IMAGE_LIBRARY_MAX_LIMIT: u64 = 100;

#[derive(Serialize)]
pub struct UserFile {
    pub id: String,
    /// Discriminator for the row's storage origin: `"image"` (image_files) or
    /// `"audio"` (synthesized tts_jobs). Frontend uses this to pick the right
    /// delete endpoint and render mode.
    pub kind: String,
    pub direction: String,
    pub source: String,
    pub filename: String,
    pub content_type: String,
    pub width: i32,
    pub height: i32,
    pub size_bytes: i64,
    pub sha256: String,
    pub job_id: Option<String>,
    pub created_at: String,
    /// URL that serves the full bytes (same ownership check applies).
    pub url: String,
    /// URL for the stored thumbnail JPEG (grid previews) — empty for audio.
    pub thumbnail_url: String,
    /// True when the content type is an image and can be previewed inline.
    pub is_image: bool,
    /// True when the content type is video (thumbnail JPEG served like images).
    pub is_video: bool,
    /// True when the content type is audio.
    pub is_audio: bool,
    /// True when the file is in the user's starred list.
    pub is_starred: bool,
    /// How the file was generated; only set by the image library, and only for
    /// outputs of an image-generation job that still exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation: Option<GenerationInfo>,
}

/// Prompt and settings of the generation job behind a library image.
#[derive(Serialize)]
pub struct GenerationInfo {
    pub prompt: String,
    /// The prompt before placeholder substitution; `None` for older jobs.
    pub prompt_template: Option<String>,
    pub negative_prompt: Option<String>,
    pub capability: String,
    pub workflow: String,
    pub seed: Option<i64>,
}

#[derive(Serialize)]
pub struct StorageSummary {
    /// Cached value read from `users.used_storage_bytes`.
    pub used_bytes: i64,
    pub file_count: i64,
    pub input_bytes: i64,
    pub output_bytes: i64,
}

#[derive(Serialize)]
pub struct FileBrowserResponse {
    pub files: Vec<UserFile>,
    pub summary: StorageSummary,
}

/// Query parameters for the paged image picker. This is deliberately separate
/// from the legacy all-files endpoint so the Files page keeps its summary and
/// mixed-media contract.
#[derive(Deserialize)]
pub struct ImageLibraryQuery {
    pub offset: Option<u64>,
    pub limit: Option<u64>,
    pub direction: Option<String>,
    pub query: Option<String>,
    #[serde(default)]
    pub starred_only: bool,
}

#[derive(Serialize)]
pub struct ImageLibraryResponse {
    pub files: Vec<UserFile>,
    pub has_more: bool,
}

#[derive(Deserialize)]
pub struct CleanupFilesRequest {
    /// `uploads` (input), `generated` (output), or `all`.
    pub scope: String,
    #[serde(default = "default_keep_starred")]
    pub keep_starred: bool,
}

fn default_keep_starred() -> bool {
    true
}

#[derive(Serialize)]
pub struct CleanupFilesResponse {
    pub deleted_count: u64,
    pub skipped_starred: u64,
}

pub async fn cleanup_files(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
    Json(req): Json<CleanupFilesRequest>,
) -> Result<Json<CleanupFilesResponse>, AppError> {
    let scope = image_jobs::CleanupFilesScope::parse(&req.scope)?;
    let out = image_jobs::cleanup_user_files(&state, user_id, scope, req.keep_starred).await?;
    Ok(Json(CleanupFilesResponse {
        deleted_count: out.deleted_count,
        skipped_starred: out.skipped_starred,
    }))
}

pub async fn list_files(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
) -> Result<Json<FileBrowserResponse>, AppError> {
    let listing = image_jobs::list_user_files(&state, user_id, FILE_LIST_LIMIT).await?;

    let mut input_bytes = 0i64;
    let mut output_bytes = 0i64;
    let mut files: Vec<UserFile> = Vec::with_capacity(listing.files.len());

    let op = crate::services::storage::operator(&state).ok();
    let starred_checks = listing.files.iter().map(|f| {
        let path = crate::services::image_paths::starred_image_path(user_id, f.id);
        async move {
            match op {
                Some(o) => o.exists(&path).await.unwrap_or(false),
                None => false,
            }
        }
    });
    let starred_results = futures::future::join_all(starred_checks).await;

    for (f, is_starred) in listing.files.into_iter().zip(starred_results) {
        let file_bytes = f.stored_bytes + f.thumbnail_stored_bytes;
        if f.direction == "output" {
            output_bytes += file_bytes;
        } else {
            input_bytes += file_bytes;
        }
        files.push(map_user_file(f, is_starred));
    }

    let audio_jobs =
        offload_jobs::list_jobs::<TtsJobEntity>(&state.db, user_id, FILE_LIST_LIMIT).await?;
    for job in audio_jobs {
        let Some(audio) = map_audio_job(&job) else {
            continue;
        };
        output_bytes += audio.size_bytes;
        files.push(audio);
    }

    files.sort_by(|a, b| b.created_at.cmp(&a.created_at));

    let file_count = files.len() as i64;
    Ok(Json(FileBrowserResponse {
        files,
        summary: StorageSummary {
            used_bytes: listing.used_bytes,
            file_count,
            input_bytes,
            output_bytes,
        },
    }))
}

/// Returns one image-only page for the reusable image-library picker.
pub async fn list_image_library(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
    Query(query): Query<ImageLibraryQuery>,
) -> Result<Json<ImageLibraryResponse>, AppError> {
    let direction = match query.direction.as_deref() {
        None | Some("all") => None,
        Some("input" | "output") => query.direction.as_deref(),
        Some(_) => {
            return Err(AppError::BadRequest(
                "direction must be input or output".into(),
            ));
        }
    };
    let offset = query.offset.unwrap_or(0).min(1_000_000);
    let limit = query
        .limit
        .unwrap_or(IMAGE_LIBRARY_DEFAULT_LIMIT)
        .clamp(1, IMAGE_LIBRARY_MAX_LIMIT);

    let starred_ids = if query.starred_only {
        Some(list_starred_image_ids(&state, user_id).await?)
    } else {
        None
    };
    let page = image_generation::list_user_image_files_page(
        &state.db,
        user_id,
        direction,
        query.query.as_deref().map(str::trim),
        starred_ids.as_ref(),
        offset,
        limit + 1,
    )
    .await?;
    let has_more = page.len() > limit as usize;
    let page = page.into_iter().take(limit as usize).collect::<Vec<_>>();

    let op = crate::services::storage::operator(&state).ok();
    let starred_checks = page.iter().map(|file| {
        let op = op.cloned();
        let starred = starred_ids
            .as_ref()
            .is_some_and(|ids| ids.contains(&file.id));
        let path = crate::services::image_paths::starred_image_path(user_id, file.id);
        async move {
            if starred {
                true
            } else if let Some(op) = op {
                op.exists(&path).await.unwrap_or(false)
            } else {
                false
            }
        }
    });
    let starred = futures::future::join_all(starred_checks).await;
    let jobs = image_generation::jobs_by_ids(
        &state.db,
        user_id,
        page.iter().filter_map(|file| file.job_id).collect(),
    )
    .await?;
    let files = page
        .into_iter()
        .zip(starred)
        .map(|(file, is_starred)| {
            let generation = file
                .job_id
                .filter(|_| file.direction == "output")
                .and_then(|id| jobs.get(&id))
                .map(|job| GenerationInfo {
                    prompt: job.prompt.clone(),
                    prompt_template: crate::services::image_jobs::prompt_template_for_job(job),
                    negative_prompt: job.negative_prompt.clone(),
                    capability: job.capability.clone(),
                    workflow: job.workflow.clone(),
                    seed: job.seed,
                });
            let mut mapped = map_user_file(file, is_starred);
            mapped.generation = generation;
            mapped
        })
        .collect();

    Ok(Json(ImageLibraryResponse { files, has_more }))
}

async fn list_starred_image_ids(state: &AppState, user_id: i64) -> Result<HashSet<i64>, AppError> {
    let op = crate::services::storage::operator(state)?;
    let prefix = format!("users/{user_id}/images/starred/");
    let paths = crate::services::storage::list(op, &prefix).await?;
    Ok(paths
        .into_iter()
        .filter_map(|path| {
            path.rsplit('/')
                .next()?
                .strip_suffix(".jpg")?
                .parse::<i64>()
                .ok()
        })
        .collect())
}

fn map_user_file(f: image_generation::ImageFile, is_starred: bool) -> UserFile {
    let is_image = f.content_type.starts_with("image/");
    let is_video = f.content_type.starts_with("video/");
    UserFile {
        url: format!("/api/images/files/{}", f.id),
        thumbnail_url: if is_image || is_video {
            format!("/api/images/files/{}/thumbnail", f.id)
        } else {
            String::new()
        },
        id: f.id.to_string(),
        kind: "image".to_string(),
        direction: f.direction,
        source: f.source,
        filename: f.filename,
        content_type: f.content_type,
        width: f.stored_width,
        height: f.stored_height,
        size_bytes: f.stored_bytes,
        sha256: f.sha256,
        job_id: f.job_id.map(|id| id.to_string()),
        created_at: f.created_at.to_rfc3339(),
        is_image,
        is_video,
        is_audio: false,
        is_starred,
        generation: None,
    }
}

#[derive(Deserialize)]
pub struct FilePropertiesQuery {
    pub filename: String,
}

#[derive(Serialize)]
pub struct FilePropertiesResponse {
    pub filename: String,
    pub source: String,
    pub parameters: serde_json::Value,
    pub created_at: String,
}

/// Look up the generation parameters for a file by filename. Returns 404 if
/// no row exists (e.g. older file generated before this table existed, or an
/// upload — uploads don't record parameters).
pub async fn get_file_properties(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(user_id): AuthenticatedUser,
    Query(query): Query<FilePropertiesQuery>,
) -> Result<Json<FilePropertiesResponse>, AppError> {
    let row = generation_parameters::get_by_filename(&state.db, user_id, &query.filename)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(Json(FilePropertiesResponse {
        filename: row.filename,
        source: row.source,
        parameters: row.parameters,
        created_at: row.created_at.to_rfc3339(),
    }))
}

/// Map a completed TTS job into a `UserFile` row. Returns `None` until the
/// audio blob has been written.
fn map_audio_job(job: &crate::db::entities::tts_jobs::Model) -> Option<UserFile> {
    if job.status != "completed" {
        return None;
    }
    let path = job.audio_storage_path.as_deref()?;
    let content_type = job
        .audio_content_type
        .clone()
        .unwrap_or_else(|| "audio/wav".to_string());
    let size_bytes = job.audio_size_bytes.unwrap_or(0);
    let filename = path.rsplit('/').next().unwrap_or("audio.wav").to_string();
    Some(UserFile {
        url: format!("/api/tts/jobs/{}/audio", job.id),
        thumbnail_url: String::new(),
        id: job.id.to_string(),
        kind: "audio".to_string(),
        direction: "output".to_string(),
        source: "tts".to_string(),
        filename,
        content_type,
        width: 0,
        height: 0,
        size_bytes,
        sha256: String::new(),
        job_id: Some(job.id.to_string()),
        created_at: job.created_at.to_rfc3339(),
        is_image: false,
        is_video: false,
        is_audio: true,
        is_starred: false,
        generation: None,
    })
}
