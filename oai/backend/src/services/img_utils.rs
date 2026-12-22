//! Image Tools job orchestration. A job stages one or two stored images into an
//! OffloadMQ input bucket, submits a task with an output bucket, and downloads
//! the produced image back into `image_files` on completion.
//!
//! Two capability families share this lifecycle:
//!
//! * `img-utils.*` — single-purpose ComfyUI transforms (depth map, face swap).
//!   The tool exists only if the operator installed its workflow, and the knobs
//!   travel as `payload.secondary_prompts`.
//! * `image_resize` — the built-in Pillow resize ("Basic resize"). Needs no
//!   ComfyUI, so it is online wherever any agent is, and its knobs are flat
//!   payload fields validated by [`image_resize::ResizeOptions`].
//!
//! Both produce the same `images[]` output shape, so everything downstream of
//! submit is shared. The poll/cancel/reconcile state machine is the generic
//! [`offload_job`] driver; this module supplies only the feature-specific
//! pieces. Output arrives as bucket files, so — like music generation — it
//! polls with the image client.

use std::collections::{BTreeMap, HashMap, HashSet};

use async_trait::async_trait;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, Set, sea_query::OnConflict};
use serde::Serialize;

use crate::{
    db::{
        entities::img_utils_jobs::Entity as ImgUtilsJobEntity, generation_parameters,
        image_generation, img_utils, offload_jobs,
    },
    error::AppError,
    offload::task_status::{self, NormalizedPoll, OffloadPoller},
    services::{
        image_jobs,
        image_pipeline_params::ImagePipelineParams,
        image_processing,
        image_resize::ResizeOptions,
        offload_factory,
        offload_job::{self, CancelOutcome, JobReconciler},
        storage,
    },
    state::AppState,
};

pub const CAPABILITY_PREFIX: &str = "img-utils.";

/// The agent's built-in Pillow resize. A *bare* capability — it has no sub-name
/// because there is a single implementation; the resampling filters it supports
/// are its bracket attributes instead.
pub const RESIZE_CAPABILITY: &str = "image_resize";

/// Synthetic operation name stored in `img_utils_jobs.workflow` for resize jobs.
/// Nothing is sent to the agent under this name (the payload has no `workflow`
/// field) — it exists so listings, labels and retry treat resize like any other
/// tool. `prettyLabel` renders it as "Basic resize".
pub const RESIZE_WORKFLOW: &str = "basic_resize";

/// Which family a capability belongs to. Serialized to the client so the page
/// knows whether to render the resize controls or a plain image-in form.
pub const KIND_COMFY: &str = "comfy";
pub const KIND_RESIZE: &str = "resize";

pub fn is_resize_capability(capability: &str) -> bool {
    capability == RESIZE_CAPABILITY
}

/// One Image Tools capability advertised by an online agent.
#[derive(Debug, Serialize)]
pub struct ImgUtilCapability {
    /// Base capability, e.g. `img-utils.image_lotus_depth_v1_1` or `image_resize`.
    pub base: String,
    /// Capability minus the prefix — the workflow pack, named after the model
    /// (`image_lotus_depth_v1_1`), *not* the operation. `image_resize` for resize.
    pub utility: String,
    /// Operations the pack installs, from the agent's bracket attributes
    /// (`["depth"]`). These are the values `workflow` accepts. Resize reports a
    /// single synthetic operation, [`RESIZE_WORKFLOW`].
    pub workflows: Vec<String>,
    pub raw: String,
    /// True when one of the operations consumes a second "source" image.
    pub needs_source_image: bool,
    /// [`KIND_COMFY`] or [`KIND_RESIZE`].
    pub kind: &'static str,
    /// Resampling filters this agent offers — resize only, empty otherwise.
    pub methods: Vec<String>,
    /// False for a tool no agent reports now but one did in the last 48 h.
    pub online: bool,
    /// RFC3339 time an agent last reported this capability.
    pub last_available_at: String,
    /// Upscale operation → its share of the user's recent upscales. Filled by
    /// [`list_capabilities_for_user`] only; empty otherwise.
    pub upscale_usage: BTreeMap<String, u32>,
}

/// Number of the user's most recent upscales considered when ranking upscalers.
const USAGE_HISTORY_RUNS: u64 = 20;

pub struct StartJobParams {
    pub priority: crate::offload::image_tasks::ImageTaskPriority,
    pub capability: String,
    /// Operation to run. When omitted it is resolved from the capability's
    /// advertised operations — unambiguous for the usual single-operation pack.
    pub workflow: Option<String>,
    pub input_image_id: i64,
    pub source_image_id: Option<i64>,
    /// ComfyUI tools: extra workflow knobs forwarded verbatim as
    /// `payload.secondary_prompts`. Resize: the resize parameters.
    pub options: Option<serde_json::Map<String, serde_json::Value>>,
}

/// Whether an operation takes a second image. Keyed on the *operation* rather
/// than the pack directory: a pack is named after its model, so
/// `img-utils.face_swap_reactor` and `img-utils.roop` must both be recognised
/// via their `face_swap` task type.
fn workflow_needs_source_image(workflow: &str) -> bool {
    workflow.starts_with("face_swap") || workflow.starts_with("face-swap")
}

/// Drives the generic poll/cancel/reconcile lifecycle for img-utils jobs.
struct ImgUtilsReconciler;

#[async_trait]
impl JobReconciler for ImgUtilsReconciler {
    type Entity = ImgUtilsJobEntity;

    fn label(&self) -> &'static str {
        "img_utils"
    }

    fn failure_fallback(&self) -> &'static str {
        "image task failed"
    }

    async fn poller(&self, state: &AppState) -> Result<Box<dyn OffloadPoller>, AppError> {
        Ok(Box::new(offload_factory::image_client(state).await?))
    }

    /// Keep the progress-bar inputs current: when execution began on an agent,
    /// and how long this capability usually takes.
    async fn on_poll(
        &self,
        state: &AppState,
        job: &img_utils::ImgUtilsJob,
        poll: &NormalizedPoll,
    ) -> Result<(), AppError> {
        img_utils::record_progress(
            &state.db,
            job.id,
            task_status::is_executing(&poll.status),
            poll.typical_runtime_seconds,
        )
        .await
    }

    async fn on_completed(
        &self,
        state: &AppState,
        job: &img_utils::ImgUtilsJob,
        poll: &NormalizedPoll,
    ) -> Result<(), AppError> {
        // Already finalized by a concurrent poll — nothing to download twice.
        if job.output_image_id.is_some() {
            return Ok(());
        }
        let fail = |reason: &'static str| async move {
            offload_jobs::update_status::<ImgUtilsJobEntity>(
                &state.db,
                job.id,
                "failed",
                None,
                Some(reason),
            )
            .await
        };

        let Some(output) = poll.output.as_ref() else {
            return fail("image task returned no output").await;
        };
        let Some(image) = output
            .get("images")
            .and_then(|v| v.as_array())
            .and_then(|a| a.last())
        else {
            return fail("image task returned no output images").await;
        };
        // No reference to fetch means retrying can never succeed — fail now rather
        // than let the background worker re-poll this job forever.
        if image.get("file_uid").and_then(|v| v.as_str()).is_none()
            && image.get("data_base64").and_then(|v| v.as_str()).is_none()
        {
            return fail("img-utils output image has neither file_uid nor data_base64").await;
        }
        let Some(bucket) = job
            .output_bucket_uid
            .as_deref()
            .or_else(|| output.get("output_bucket").and_then(|v| v.as_str()))
        else {
            return fail("img-utils task output has no bucket to download from").await;
        };

        // Resize's own request-side cap already matches MAX_IMAGE_EDGE (see
        // `image_resize::ResizeOptions`), so storing to that cap is a no-op for it. The
        // ComfyUI family (upscale, depth, face_swap) gets no cap — crushing e.g. an
        // upscale result back down to MAX_IMAGE_EDGE would throw away the resolution the
        // tool was asked to produce.
        let (source, max_edge) = if is_resize_capability(&job.capability) {
            (
                RESIZE_CAPABILITY.to_string(),
                image_processing::MAX_IMAGE_EDGE,
            )
        } else {
            (
                format!("img-utils/{}", job.utility),
                image_processing::NO_MAX_EDGE,
            )
        };
        // The input this output was derived from: its EXIF and generation parameters
        // are handed on, so a tool run doesn't launder away where the picture came from.
        let input = match job.input_image_id {
            Some(id) => image_generation::get_image_file(&state.db, id, job.user_id).await?,
            None => None,
        };
        let input_bytes = match input.as_ref() {
            Some(input) => read_stored_image(state, input).await,
            None => None,
        };
        let file = image_jobs::store_offload_output_image(
            state,
            job.user_id,
            image_jobs::OffloadOutputImage {
                source: &source,
                output_bucket: bucket,
                image,
                // Embedded as the image's provenance — unless the input already
                // carries a description of its own, which then wins.
                metadata_text: &job.capability,
                max_edge,
                exif_source: input_bytes.as_deref(),
            },
        )
        .await?;
        if let Some(input) = input.as_ref() {
            carry_generation_parameters(state, job, input, &file).await;
        }
        // The output bucket is released by the generic driver once this returns
        // — see `offload_job::release_bucket`.
        img_utils::set_output_image(&state.db, job.id, file.id).await
    }
}

/// Best-effort read of a stored image's bytes — the EXIF hand-over is a bonus and
/// must never fail the job.
async fn read_stored_image(
    state: &AppState,
    file: &image_generation::ImageFile,
) -> Option<Vec<u8>> {
    let op = storage::operator(state).ok()?;
    match storage::read(op, &file.storage_path).await {
        Ok(bytes) => Some(bytes),
        Err(e) => {
            tracing::warn!("img_utils: cannot read input {} for EXIF: {e:?}", file.id);
            None
        }
    }
}

/// Copies the input's generation parameters (keyed by filename in
/// `generation_parameters`) to the output's filename, annotated with the tool run that
/// produced it. Earlier tool runs are kept in `img_utils_steps`, so a chain of tools
/// stays readable. Inputs without recorded parameters (plain uploads) have nothing to
/// carry. Best-effort, like the EXIF hand-over.
async fn carry_generation_parameters(
    state: &AppState,
    job: &img_utils::ImgUtilsJob,
    input: &image_generation::ImageFile,
    output: &image_generation::ImageFile,
) {
    let result: Result<(), AppError> = async {
        let Some(row) =
            generation_parameters::get_by_filename(&state.db, job.user_id, &input.filename).await?
        else {
            return Ok(());
        };
        let mut parameters = match row.parameters {
            serde_json::Value::Object(map) => map,
            other => serde_json::Map::from_iter([("original".to_string(), other)]),
        };
        let mut steps = match parameters.remove("img_utils_steps") {
            Some(serde_json::Value::Array(steps)) => steps,
            _ => Vec::new(),
        };
        steps.push(serde_json::json!({
            "capability": job.capability,
            "workflow": job.workflow,
            "options": job
                .options_json
                .as_deref()
                .and_then(|o| serde_json::from_str::<serde_json::Value>(o).ok()),
            "job_id": job.id.to_string(),
        }));
        parameters.insert("img_utils_steps".into(), steps.into());
        parameters.insert(
            "derived_from".into(),
            serde_json::json!({
                "image_id": input.id.to_string(),
                "filename": input.filename,
            }),
        );
        generation_parameters::upsert(
            &state.db,
            generation_parameters::UpsertInput {
                id: state.next_id(),
                user_id: job.user_id,
                filename: &output.filename,
                source: &row.source,
                parameters: parameters.into(),
            },
        )
        .await
    }
    .await;
    if let Err(e) = result {
        tracing::warn!(
            "img_utils: could not carry generation parameters for job {}: {e:?}",
            job.id
        );
    }
}

/// Online tools and tools seen within the last 48 hours.
pub async fn list_capabilities(state: &AppState) -> Result<Vec<ImgUtilCapability>, AppError> {
    let client = offload_factory::chat_client(state).await?;
    let raw = match client.list_capabilities_raw().await {
        Ok(raw) => raw,
        Err(e) => {
            tracing::warn!("img_utils: capability listing failed: {e}");
            Vec::new()
        }
    };
    use crate::db::entities::img_utils_capabilities::{ActiveModel, Column, Entity};
    let now = chrono::Utc::now().fixed_offset();
    let online: Vec<_> = raw
        .iter()
        .filter(|s| {
            let base = crate::offload::base_capability(s);
            base.starts_with(CAPABILITY_PREFIX) || is_resize_capability(base)
        })
        .cloned()
        .collect();
    for cap in &online {
        let base = crate::offload::base_capability(cap);
        let row = ActiveModel {
            base: Set(base.to_string()),
            tags_json: Set(String::new()),
            raw: Set(cap.clone()),
            last_available_at: Set(now),
            created_at: Set(now),
        };
        Entity::insert(row)
            .on_conflict(
                OnConflict::column(Column::Base)
                    .update_columns([Column::Raw, Column::LastAvailableAt])
                    .to_owned(),
            )
            .exec(&state.db)
            .await?;
    }
    let rows = Entity::find()
        .filter(Column::LastAvailableAt.gte(now - chrono::Duration::hours(48)))
        .all(&state.db)
        .await?;
    // (online now, last seen) per base capability.
    let live: HashSet<&str> = online
        .iter()
        .map(|s| crate::offload::base_capability(s))
        .collect();
    let seen: HashMap<String, (bool, String)> = rows
        .iter()
        .map(|r| {
            (
                r.base.clone(),
                (
                    live.contains(r.base.as_str()),
                    r.last_available_at.to_rfc3339(),
                ),
            )
        })
        .collect();
    let availability = |base: &str| seen.get(base).cloned().unwrap_or_default();
    let raw: Vec<String> = rows.into_iter().map(|row| row.raw).collect();

    let mut caps: Vec<ImgUtilCapability> =
        crate::offload::parse_capabilities_with_prefix(&raw, CAPABILITY_PREFIX)
            .into_iter()
            .map(|c| {
                let utility = c
                    .base
                    .strip_prefix(CAPABILITY_PREFIX)
                    .unwrap_or(&c.base)
                    .to_string();
                let (online, last_available_at) = availability(&c.base);
                ImgUtilCapability {
                    online,
                    last_available_at,
                    upscale_usage: BTreeMap::new(),
                    needs_source_image: c.tags.iter().any(|t| workflow_needs_source_image(t)),
                    utility,
                    base: c.base,
                    workflows: c.tags,
                    raw: c.raw,
                    kind: KIND_COMFY,
                    methods: Vec::new(),
                }
            })
            .collect();

    // A bare capability, so match it exactly: `image_resize_v2` on some future
    // agent must not be mistaken for this one.
    caps.extend(
        crate::offload::parse_capabilities_with_prefix(&raw, RESIZE_CAPABILITY)
            .into_iter()
            .filter(|c| is_resize_capability(&c.base))
            .map(|c| (availability(&c.base), c))
            .map(|((online, last_available_at), c)| ImgUtilCapability {
                online,
                last_available_at,
                upscale_usage: BTreeMap::new(),
                base: c.base,
                utility: RESIZE_CAPABILITY.to_string(),
                workflows: vec![RESIZE_WORKFLOW.to_string()],
                raw: c.raw,
                needs_source_image: false,
                kind: KIND_RESIZE,
                // Bracket attributes are the resampling filters, not operations.
                methods: c.tags,
            }),
    );

    Ok(caps)
}

/// [`list_capabilities`] plus how often this user ran each upscaler lately — as an
/// Image Tools job or as the upscale stage of an image generation — for the picker's
/// "most used first" order.
pub async fn list_capabilities_for_user(
    state: &AppState,
    user_id: i64,
) -> Result<Vec<ImgUtilCapability>, AppError> {
    let mut caps = list_capabilities(state).await?;
    let mut runs = img_utils::recent_upscale_runs(&state.db, user_id, USAGE_HISTORY_RUNS).await?;
    for (at, json) in
        image_generation::recent_upscaled_job_params(&state.db, user_id, USAGE_HISTORY_RUNS).await?
    {
        if let Some(u) = ImagePipelineParams::from_json(&json)
            .ok()
            .and_then(|p| p.upscale)
        {
            runs.push((at, u.capability, u.workflow));
        }
    }
    stamp_upscale_usage(&mut caps, runs);
    Ok(caps)
}

/// Counts the newest [`USAGE_HISTORY_RUNS`] of `runs` onto their capabilities.
fn stamp_upscale_usage(
    caps: &mut [ImgUtilCapability],
    mut runs: Vec<(chrono::DateTime<chrono::FixedOffset>, String, String)>,
) {
    runs.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, capability, workflow) in runs.into_iter().take(USAGE_HISTORY_RUNS as usize) {
        if let Some(cap) = caps.iter_mut().find(|c| c.base == capability) {
            *cap.upscale_usage.entry(workflow).or_insert(0) += 1;
        }
    }
}

/// The resampling filters the online `image_resize` agents advertise. Empty when
/// none is online or none published any — the caller then skips method checks
/// rather than blocking a submit on a capability listing that may be stale.
async fn resize_methods(state: &AppState) -> Vec<String> {
    match list_capabilities(state).await {
        Ok(caps) => caps
            .into_iter()
            .find(|c| c.kind == KIND_RESIZE)
            .map(|c| c.methods)
            .unwrap_or_default(),
        Err(e) => {
            tracing::warn!("img_utils: could not list capabilities for resize methods: {e}");
            Vec::new()
        }
    }
}

pub async fn start_job(
    state: &AppState,
    user_id: i64,
    params: StartJobParams,
) -> Result<i64, AppError> {
    start_job_with_id(state, user_id, state.next_id(), params).await
}

/// [`start_job`] with a caller-reserved id, for orchestrators (Personas) that
/// persist the child link before any side effect so a restart never submits twice.
pub async fn start_job_with_id(
    state: &AppState,
    user_id: i64,
    job_id: i64,
    params: StartJobParams,
) -> Result<i64, AppError> {
    if params.priority == crate::offload::image_tasks::ImageTaskPriority::High
        && !crate::db::users::find_by_id(&state.db, user_id)
            .await?
            .is_some_and(|u| u.is_admin == Some(true))
    {
        return Err(AppError::Forbidden);
    }
    storage::operator(state)?;

    let capability = crate::offload::base_capability(&params.capability).to_string();
    let resize = is_resize_capability(&capability);
    if !resize && !capability.starts_with(CAPABILITY_PREFIX) {
        return Err(AppError::BadRequest(format!(
            "capability must be `{RESIZE_CAPABILITY}` or start with `{CAPABILITY_PREFIX}`"
        )));
    }
    let utility = if resize {
        RESIZE_CAPABILITY.to_string()
    } else {
        capability[CAPABILITY_PREFIX.len()..].to_string()
    };
    if utility.is_empty() {
        return Err(AppError::BadRequest(
            "capability is missing a utility name".into(),
        ));
    }
    let workflow = if resize {
        // Resize has exactly one operation and sends no `workflow` to the agent.
        RESIZE_WORKFLOW.to_string()
    } else {
        match params
            .workflow
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(w) => w.to_string(),
            // The pack directory is named after the model, so it is never a usable
            // task type — ask the agent which operations it actually installed.
            None => resolve_sole_workflow(state, &capability).await?,
        }
    };

    if workflow_needs_source_image(&workflow) && params.source_image_id.is_none() {
        return Err(AppError::BadRequest(format!(
            "{workflow} requires a source (face reference) image"
        )));
    }

    if !resize && workflow.starts_with("upscale") {
        if let Some(v) = params
            .options
            .as_ref()
            .and_then(|o| o.get("scale_multiplier"))
        {
            use crate::services::image_pipeline_params::{MAX_UPSCALE_SCALE, MIN_UPSCALE_SCALE};
            let ok = v.as_f64().is_some_and(|s| {
                s.is_finite() && (MIN_UPSCALE_SCALE..=MAX_UPSCALE_SCALE).contains(&s)
            });
            if !ok {
                return Err(AppError::BadRequest(format!(
                    "scale_multiplier must be a number between {MIN_UPSCALE_SCALE} and {MAX_UPSCALE_SCALE}"
                )));
            }
        }
    }

    // Validate up front: a typo should be a 400 on submit, not a job that queues
    // for minutes and then fails on the agent.
    let resize_options = if resize {
        Some(ResizeOptions::parse(
            params.options.as_ref(),
            &resize_methods(state).await,
        )?)
    } else {
        None
    };

    let input = image_generation::get_image_file(&state.db, params.input_image_id, user_id)
        .await?
        .ok_or(AppError::NotFound)?;
    let source = match params.source_image_id {
        Some(id) => Some(
            image_generation::get_image_file(&state.db, id, user_id)
                .await?
                .ok_or(AppError::NotFound)?,
        ),
        None => None,
    };

    // Resize stores the *normalized* options, so retry replays something already
    // validated and the job detail shows exactly what ran.
    let stored_options = match resize_options.as_ref() {
        Some(opts) => Some(opts.to_map()),
        None => params.options.clone().filter(|m| !m.is_empty()),
    };
    let options_json = stored_options
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| AppError::Internal(format!("serialize options: {e}")))?;

    img_utils::create_job(
        &state.db,
        img_utils::NewJobInput {
            id: job_id,
            user_id,
            capability: &capability,
            utility: &utility,
            workflow: &workflow,
            input_image_id: Some(input.id),
            source_image_id: source.as_ref().map(|f| f.id),
            options_json: options_json.as_deref(),
            priority: params.priority,
        },
    )
    .await?;

    let client = offload_factory::image_client(state).await?;
    let in_bucket = client.create_bucket(true).await?;
    let out_bucket = client.create_bucket(false).await?;

    // Bucket files are matched by name on the agent, so the two inputs must not
    // collide even when the same upload is used for both slots.
    let input_name = stage_image(state, &client, &in_bucket.bucket_uid, &input, "input").await?;
    let source_name = match source.as_ref() {
        Some(file) => {
            Some(stage_image(state, &client, &in_bucket.bucket_uid, file, "source").await?)
        }
        None => None,
    };

    let payload = match resize_options.as_ref() {
        Some(opts) => opts.to_task_payload(&input_name),
        None => build_task_payload(
            &workflow,
            &input_name,
            source_name.as_deref(),
            &input,
            params.options.as_ref(),
        ),
    };
    let (task_id, _) = client
        .submit_img_task_at_priority(
            &capability,
            payload,
            Some(&in_bucket.bucket_uid),
            &out_bucket.bucket_uid,
            None,
            params.priority,
        )
        .await?;

    offload_jobs::set_offload_task::<ImgUtilsJobEntity>(
        &state.db,
        job_id,
        &task_id.cap,
        &task_id.id,
        Some(&out_bucket.bucket_uid),
    )
    .await?;
    state.watch.track(&task_id.cap, &task_id.id).await;

    Ok(job_id)
}

/// The single operation a pack installs, for callers that did not name one.
/// Errors rather than guessing when a pack offers several — running the wrong
/// transform silently would be worse than a 400.
async fn resolve_sole_workflow(state: &AppState, capability: &str) -> Result<String, AppError> {
    let caps = list_capabilities(state).await?;
    let Some(cap) = caps.into_iter().find(|c| c.base == capability) else {
        return Err(AppError::BadRequest(format!(
            "no recently available agent provides `{capability}`"
        )));
    };
    match cap.workflows.as_slice() {
        [only] => Ok(only.clone()),
        [] => Err(AppError::BadRequest(format!(
            "`{capability}` declares no operations"
        ))),
        many => Err(AppError::BadRequest(format!(
            "`{capability}` provides several operations ({}) — specify `workflow`",
            many.join(", ")
        ))),
    }
}

/// Upload one stored image into the task's input bucket under a collision-free
/// name, returning the name the agent will see.
async fn stage_image(
    state: &AppState,
    client: &crate::offload::image_tasks::OffloadImageClient,
    bucket_uid: &str,
    file: &image_generation::ImageFile,
    slot: &str,
) -> Result<String, AppError> {
    let op = storage::operator(state)?;
    let bytes = storage::read(op, &file.storage_path).await?;
    let processed =
        image_processing::process_image_async(bytes, Some(file.content_type.clone())).await?;
    let name = format!("{slot}_{}.jpg", file.id);
    client
        .upload_bucket_file(bucket_uid, processed.bytes, &name, &processed.content_type)
        .await?;
    Ok(name)
}

fn build_task_payload(
    workflow: &str,
    input_name: &str,
    source_name: Option<&str>,
    input: &image_generation::ImageFile,
    options: Option<&serde_json::Map<String, serde_json::Value>>,
) -> serde_json::Value {
    let mut payload = serde_json::json!({
        "workflow": workflow,
        "input_image": input_name,
        // Not injected by any img-utils workflow, but it lets the OffloadMQ
        // scheduler scale its runtime estimate by the work actually requested.
        "resolution": { "width": input.stored_width, "height": input.stored_height },
    });
    if let Some(name) = source_name {
        payload["face_swap"] = serde_json::Value::String(name.to_string());
    }
    if let Some(opts) = options.filter(|m| !m.is_empty()) {
        payload["secondary_prompts"] = serde_json::Value::Object(opts.clone());
    }
    payload
}

pub async fn retry_job(state: &AppState, user_id: i64, job_id: i64) -> Result<i64, AppError> {
    let job = offload_jobs::get_job::<ImgUtilsJobEntity>(&state.db, job_id, user_id)
        .await?
        .ok_or(AppError::NotFound)?;
    if !matches!(job.status.as_str(), "failed" | "canceled") {
        return Err(AppError::BadRequest(format!(
            "only failed or canceled jobs can be retried (status={})",
            job.status
        )));
    }
    let input_image_id = job
        .input_image_id
        .ok_or_else(|| AppError::BadRequest("retry requires the original input image".into()))?;
    start_job(
        state,
        user_id,
        StartJobParams {
            capability: job.capability.clone(),
            workflow: Some(job.workflow.clone()),
            input_image_id,
            source_image_id: job.source_image_id,
            options: parse_options(job.options_json.as_deref()),
            priority: if job.priority == "high"
                && !crate::db::users::find_by_id(&state.db, user_id)
                    .await?
                    .is_some_and(|u| u.is_admin == Some(true))
            {
                Default::default()
            } else {
                serde_json::from_value(serde_json::json!(job.priority)).unwrap_or_default()
            },
        },
    )
    .await
}

pub fn parse_options(json: Option<&str>) -> Option<serde_json::Map<String, serde_json::Value>> {
    json.and_then(|s| serde_json::from_str(s).ok())
}

pub async fn cancel_job(
    state: &AppState,
    user_id: i64,
    job_id: i64,
) -> Result<CancelOutcome, AppError> {
    offload_job::cancel_job(&ImgUtilsReconciler, state, user_id, job_id).await
}

/// Delete a job and the image it produced. The *input* image is a user upload
/// shared with the rest of the app, so it is deliberately left alone.
pub async fn delete_job(state: &AppState, user_id: i64, job_id: i64) -> Result<(), AppError> {
    let job = offload_jobs::get_job::<ImgUtilsJobEntity>(&state.db, job_id, user_id)
        .await?
        .ok_or(AppError::NotFound)?;
    if let Some(image_id) = job.output_image_id
        && let Err(e) = image_jobs::remove_user_image(state, user_id, image_id).await
    {
        tracing::warn!("img_utils: failed to remove output image {image_id}: {e}");
    }
    offload_jobs::delete_job::<ImgUtilsJobEntity>(&state.db, job_id, user_id).await
}

pub async fn poll_job(
    state: &AppState,
    user_id: i64,
    job_id: i64,
) -> Result<img_utils::ImgUtilsJob, AppError> {
    offload_job::poll_job(&ImgUtilsReconciler, state, user_id, job_id).await
}

pub async fn get_user_job(
    state: &AppState,
    user_id: i64,
    job_id: i64,
) -> Result<img_utils::ImgUtilsJob, AppError> {
    offload_jobs::get_job::<ImgUtilsJobEntity>(&state.db, job_id, user_id)
        .await?
        .ok_or(AppError::NotFound)
}

pub async fn list_user_jobs(
    state: &AppState,
    user_id: i64,
    limit: u64,
) -> Result<Vec<img_utils::ImgUtilsJob>, AppError> {
    offload_jobs::list_jobs::<ImgUtilsJobEntity>(&state.db, user_id, limit).await
}

/// Background worker pass: advances in-flight img-utils jobs.
pub async fn run_background_reconcile_pass(
    state: &AppState,
    batch_size: u64,
) -> Result<(), AppError> {
    offload_job::reconcile_pass(&ImgUtilsReconciler, state, batch_size).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upscale_usage_counts_only_the_newest_runs() {
        let mut caps = vec![ImgUtilCapability {
            base: "img-utils.a".into(),
            utility: "a".into(),
            workflows: vec!["upscale".into()],
            raw: "img-utils.a".into(),
            needs_source_image: false,
            kind: KIND_COMFY,
            methods: Vec::new(),
            online: true,
            last_available_at: String::new(),
            upscale_usage: BTreeMap::new(),
        }];
        let start = chrono::Utc::now().fixed_offset();
        let run = |minutes, cap: &str| {
            (
                start + chrono::Duration::minutes(minutes),
                cap.to_string(),
                "upscale".to_string(),
            )
        };
        // 15 old runs listed first, then 10 newer ones from the other source.
        let mut runs: Vec<_> = (0..15).map(|i| run(i, "img-utils.a")).collect();
        runs.extend((100..110).map(|i| run(i, "img-utils.gone")));
        stamp_upscale_usage(&mut caps, runs);
        assert_eq!(caps[0].upscale_usage.get("upscale"), Some(&10));
    }
}
