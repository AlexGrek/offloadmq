---
name: oai-img
description: >-
  OAI image generation — ImageGenerationPage, txt2img/img2img, upload/buckets,
  dataPreparation rescale, job poll/cancel, pipeline events, background worker,
  ProgressContext, ToolDebug, imggen.* OffloadMQ tasks. Also Image Tools at
  /app/img-utils (one-shot transforms: img-utils.* depth map and face swap, plus the
  built-in image_resize "Basic resize"). Use when
  working on oai/frontend imggen or imgutils files, oai/backend image routes/services/jobs
  (image_jobs/, routes/images.rs, routes/img_utils.rs, image_pipeline_worker), or image
  pipeline debugging.
---

# OAI Image Generation — Engineering Context

End-user image pipelines at `/app/images`. **REST-only** (no WebSocket). OAI owns Postgres jobs, pipeline events, and **OpenDAL** file storage; **OffloadMQ** runs `imggen.*` tasks (submit + poll, buckets for img2img).

**Related:** SPA shell → `.claude/skills/oai-frontend/SKILL.md`. Chat + shared progress/debug → `.claude/skills/oai-chat/SKILL.md`.

---

## MCP entry point

Image generation is also driven by the MCP server at `/mcp` (`backend/src/mcp/tools/images.rs`, skill `oai-mcp`). It calls `image_jobs::{start_job, poll_job, retry_job, cancel_job, delete_job}` directly and expands `{placeholders}` server-side (`services/prompt_expansion.rs`). Changes to `StartJobParams`, job statuses or output storage must keep those tools working.

---

## Running locally

```bash
# From oai/ — Postgres :5432, backend :3001, Vite :5174
task dev

task dev:backend
task dev:frontend
task kill
```

- Vite proxies `/api` → `http://localhost:3001`
- OffloadMQ URL + **client API token**: admin settings (`/app/settings/server`)
- JWT: `localStorage` `oai_token`; `<img src>` uses `imageFileUrl(id, token)` → `?token=`
- Backend starts **`image_pipeline_worker`** on boot (`main.rs`)
- Worker env: `IMAGE_PIPELINE_WORKER_TICK_SECS` (default **20**), `IMAGE_PIPELINE_WORKER_BATCH_SIZE` (default **20**)
- Needs **imggen agent** online on OffloadMQ with matching capability tags

---

## Architecture

```mermaid
sequenceDiagram
  participant UI as ImageGenerationPage
  participant OAI as image_jobs
  participant DB as Postgres
  participant FS as OpenDAL
  participant MQ as OffloadMQ

  opt img2img
    UI->>OAI: POST /api/images/upload
    OAI->>FS: users/{uid}/images/input/{id}.jpg
  end
  UI->>OAI: POST /api/images/jobs
  OAI->>DB: job created
  OAI->>MQ: bucket + submit (non-urgent)
  loop Page 5s OR worker 20s
    UI->>OAI: POST /api/images/jobs/{id}/poll
    OAI->>MQ: poll
    OAI->>FS: store outputs on completed
  end
```

**Layers:** Page poll advances a **viewed** job; background worker reconciles **all** in-flight (and completed-missing-output) jobs; progress drawer reads **DB snapshot** only (`GET /api/progress/running`).

---

## Routing

| Path | Component |
|------|-----------|
| `/app/images` | `ImageGenerationPage` |
| `/images` | redirect → `/app/images` |
| `/app/gallery` | `GalleryPage` (phone-style image gallery) |
| `/app/settings/worker-logs` | `ImageWorkerLogsPage` (admin) |

`AppShell` → `ProgressProvider` + `GlobalProgressDrawer` + `WorkloadProvider` (chat section separate).

---

## Frontend file map

| Path | Role |
|------|------|
| `frontend/src/pages/ImageGenerationPage.tsx` | Modes, form, submit, 5s auto-poll, job detail, cancel, ToolDebug |
| `frontend/src/components/imggen/ImageJobHistorySidebar.tsx` | Pipelines list; `IMGGEN_NEW_PANEL = 'new'` |
| `frontend/src/components/imggen/ImageQueueEstimate.tsx` | "Queue: N jobs · ~time" under the sidebar's New button while anything is in flight. Counts **every image source** in the Progress feed — generation, Describe image, Image Tools, Background Remover, VR worlds (`queueJobs` in `ImageGenerationPage`). Math in `estimateQueue` (`lib/imggen.ts`): sequential sum of `typical − elapsed` (running) / `typical` (queued); missing typicals fall back to same-capability history → same-capability in-flight mean → same-`source` in-flight mean; `≥` prefix when some jobs couldn't be estimated. Every source's feed row carries `started_at`/`typical_runtime_seconds` (describe since migration `…_000050`, skipping the external-resize pre-step). `data-testid=imggen-queue-estimate` |
| `frontend/src/components/imggen/RescaleControls.tsx` | img2img `dataPreparation` (exact / max) |
| `frontend/src/components/imggen/InputImageGrid.tsx` | Removable thumbnail grid for a multi-image input set (shared with Describe image) |
| `frontend/src/components/imggen/ImagePickerModal.tsx` | Library picker; passing `onSelectMany` turns on multi-select (img2img/img2video, Describe) |
| `frontend/src/components/imggen/VideoPromptGenerator.tsx` | img2video "what happens next" prompt generator (vision LLM over `/api/ws/promptgen`) |
| `frontend/src/components/prompts/SavedPromptsDrawer.tsx` | Saved prompts drawer; opened by the Starred prompts button and the textarea list icon |
| `frontend/src/lib/imggen.ts` | `rescaleDataPrep`, capability filter, pipeline UI helpers, `MODE_DEFAULTS` |
| `frontend/src/lib/promptPlaceholders.ts` | `{color}`/`{animal}`/etc. client-side prompt placeholders (unique-names-generator); `{?}` stays server-side |
| `frontend/src/components/RandomNamesWidget.tsx` | TopBar widget documenting `{?}` and `{category}` placeholders |
| `frontend/src/api/images.ts` | REST + `imageFileUrl()` |
| `frontend/src/hooks/useRunningImageJobs.ts` | Polls running jobs every **5s** |
| `frontend/src/contexts/ProgressContext.tsx` | Drawer + `refreshRunningImageJobs` |
| `frontend/src/components/GlobalProgressDrawer.tsx` | `cancelImageJob` on image rows |
| `frontend/src/components/ToolDebugModal.tsx` | Shared; raw OffloadMQ poll JSON |
| `frontend/src/pages/FilesPage.tsx` | `GET /api/files`; appends `?token=` to URLs |
| `frontend/src/pages/GalleryPage.tsx` | Gallery: day-grouped thumbnail grid over `GET /api/files/images` (filters Generated/Starred/Uploads/All, infinite scroll). Opens `ImageLightbox` in **gallery mode** (`slides`/`index`/`onIndexChange` = horizontal scroll-snap track + arrow keys; `promptPanel` = prompt sheet that dims the bottom of the image, toggled by the Prompt button or `p`). Library files carry `generation` (prompt, negative, model, seed) — `routes/files.rs::GenerationInfo`, outputs of an existing imggen job only. Mocked e2e: `oai/e2e/tests/gallery.spec.ts` |
| `frontend/src/pages/ImageWorkerLogsPage.tsx` | Admin worker pass logs |

### Page constants

- **UI terminal:** `completed`, `failed`, `canceled` — auto-poll stops
- **Non-terminal in UI:** `submitted`, `pending`, `running`, `cancelRequested`, etc.
- **Page poll:** `POLL_MS = 5000`
- **Submit response:** `{ job_id, status: "submitted" }`

### Submit guards (`canSubmit`)

- Non-empty prompt
- Capability starts with `imggen.`
- **img2img / img2video:** at least one input image (`uploadedInputs`)

### Multiple input images (one job per image)

img2img, img2video and Describe image (`DescribeImagePage`) take a **set** of up to
`MAX_BATCH_INPUT_IMAGES` (10, `lib/imggen.ts`) input images; submit creates **one job per
image** with the same settings. Frontend-only — the backend still takes one
`input_image_id` / `image_id` per job.

- State is `uploadedInputs: UploadedImage[]`; `uploadedInput = uploadedInputs[0]` is the
  "primary" that drives the single-image form (dims, presets, preview, copy-from-input).
- Adding **appends** (upload with `multiple`, library multi-select, Describe paste/drop),
  deduped by `image_id` (`appendInputs`). Thumbnails get their own remove; "Clear all".
  An explicit "use this image" (lightbox Edit/Animate, route state, retry / Edit prompt
  via `setUploadedInput`) **replaces** the set with that one image.
- With >1 input: **"Generate multiple" is disabled** (N inputs already mean N jobs), the
  button reads "Edit N Images" / "Animate N Images" / "Analyze N images",
  `VideoPromptGenerator` is hidden (its prompt comes from one frame but is shared by
  every job), and External resize is ticked if **any** input is over the threshold.
- img2img sizing per job (`batchInputDims`, only when >1 input — a single input submits
  the form's dims unchanged): Original resolution (offered only when **every** input is
  under 4K) → each input's own size; Keep proportions → each input's aspect ratio at the
  form's long edge (`max(width, height)`); neither → the form's fixed size. An exact
  rescale the user hasn't edited follows each job's size.
- Submission goes through `submitBatch(count, requestFor)` — the same loop "Generate
  multiple" uses (shared placeholder usage, partial-failure message, shows the last job).
  Describe loops `startDescribeJob`; on partial failure it keeps only the unsubmitted
  images in the form so re-submitting doesn't duplicate jobs.

---

## Workflows: txt2img vs img2img

| Aspect | txt2img | img2img |
|--------|---------|---------|
| Defaults | 1024×1024 (`MODE_DEFAULTS`) | input-driven: original resolution (sub-4K) or proportional 1024 long edge; keep-proportions on |
| Upload | — | `POST /api/images/upload` |
| `workflow` | `"txt2img"` | `"img2img"` |
| `input_image_id` | null | from upload snowflake id |
| Offload buckets | output only | input (`rm_after_task=true`) + output |
| `data_preparation` | null from UI | `rescaleDataPrep()` → MQ map |

**`rescaleDataPrep`** (`lib/imggen.ts`):

| Mode | OffloadMQ value |
|------|-----------------|
| exact | `{ "*": "scale/{w}x{h}" }` |
| max | `{ "*": "scale/max[px=…,mp=…]" }` (needs px and/or mp) |
| disabled | `null` (omitted) |

**Task payload** (`build_submit_payload` in `image_jobs/start.rs`): `workflow`, `prompt`, `resolution`, optional `secondary_prompts.negative` (if `override_negative`), `seed`, `input_image` filename for img2img.

**Offload submit** (`offload/image_tasks.rs` `submit_img_task` / `submit_img_task_with_priority`): `urgent: false`, `file_bucket`, `output_bucket`, `dataPreparation`, `fetchFiles` for outputs, `priority: 2` only for high-priority jobs.

### External resize (img2img / img2video / Describe image)

Optional **pre-step** that shrinks the input on an `image_resize` agent instead of in the
pod. It exists because `process_image` bypasses decode+resize for JPEGs over
`MAX_TRANSCODE_BYTES` (8 MB) / `MAX_TRANSCODE_EDGE` (6000 px) and stores them **verbatim at
full size** — which the job would otherwise ship whole to the GPU/vision agent.

```text
start_job(external_resize) → submit `image_resize`  ← the job's offload task row
  → poll completed → promote: submit the real task with
    file_bucket = the resize task's output bucket   ← row is *replaced*, not added
  → poll completed → normal result handling
```

- **Phase marker is the capability** — the in-flight task is the pre-step iff
  `external_resize::is_pre_step(offload_cap)`. No phase column.
- imggen: `image_jobs::promote_after_resize`, row swapped via
  `image_generation::replace_offload_task` (one task row per job is assumed by
  `get_offload_task_by_job` and all the progress-meta code).
- describe: `image_analysis::promote_after_resize`, intercepted at the top of the generic
  driver's `on_completed`.
- Persisted for retry / "Edit prompt": `ImagePipelineParams.external_resize` (JSON, no
  migration) and `image_analysis_jobs.external_resize` (column, migration `…_000032`).
- UI: `components/ExternalResizeToggle.tsx`, gated on
  `GET /api/images/external-resize`, default-on above **9 MB** (`externalResizeDefault`
  in `api/images.ts`). Set from `applyInputDefaults` (imggen) / `onUpload` (describe).
- Wire contract + rationale: `docs/image-resize-api.md`.

**Capabilities:** prefix `imggen.` via `POST …/capabilities/list/online_ext`. Tags in brackets e.g. `[txt2img;img2img]` — `filterCapabilitiesByWorkflow` matches workflow; if none match, shows all caps.

**img2img resolution toggles** (page state, near Width/Height; helpers in `lib/imggen.ts`):

- **Original resolution** (`imggen-original-resolution`) — offered only when the input fits under 4K (`fitsOriginalResolution`, `FOUR_K_EDGE = 3840` on the larger edge). Default-**on** after upload/pick for sub-4K inputs. Locks Width/Height to the input's stored dims and submits with `data_preparation = null` (input passed through un-rescaled → output at original size). Hides the "Offload rescaling" advanced section while on.
- **Keep proportions** (`imggen-keep-proportions`) — offered for any img2img input; default-on whenever an input is present (implied + disabled while Original resolution is on). Locks the output aspect ratio to the input: editing one dimension recomputes the other (`proportionalCounterpart`, 8px grid), and the dimension presets become proportional variants (`proportionalPresets` over `PRESET_LONG_EDGES`, 512–2048). Otherwise the preset chips are `DIMENSION_PRESETS` (squares 512–2048, landscape/portrait up to 2048×1536 / 1920×1080). Generated outputs are stored up to `MAX_GENERATED_EDGE` (4096 px), so every preset is kept at its generated size; uploads and Image Tools resize stay capped at 1920. ≥4K inputs default to a proportional 1024 long edge (`proportionalSize`).
- `applyInputDefaults(img)` sets both toggles + dims on every input change (upload, library pick, send-to-img2img, mode switch); `applyPipelineParamsToNewForm` re-derives them on Edit prompt / retry.

### Inpainting mask editor (`imggen.krea2-turbo-inpainting`)

img2img with the inpainting capability swaps the input preview for
`components/imggen/InpaintMaskEditor.tsx`; pure mask math lives in `lib/inpaintMask.ts`
(no React; `Uint8ClampedArray`, one byte per pixel at the source's original resolution).

- **Soft masks are real:** the workflow reads the PNG's red channel (`LoadImageMask`) into
  `SetLatentNoiseMask` + `ImageCompositeMasked`, so grey = partial regenerate/blend.
  `encodeInpaintMask` writes that grayscale PNG.
- Brush = pre-rendered dab (`makeDab`: size, softness = smoothstep falloff, strength = peak);
  strokes stamp with **max** (erase caps at `255 - dab`) so overlaps never build up.
- Tools: brush/eraser (right-drag erases), undo/redo (whole-mask snapshots, ≤40 / 256 MB),
  invert, fill, clear; previews Overlay / Mask (exact upload) / Impact (kept pixels dimmed);
  footer shows painted % and coverage-weighted "regenerates ≈%". Shortcuts: B E X `[ ]` `{ }` I V, Ctrl+Z.
- The editor **owns** the buffer: `pixels` / `savedMaskUrl` are read on mount only. The page
  remounts it via `key={image_id:maskRestoreKey}`; `setSavedMask` (Edit prompt / retry) bumps the key.
- Mocked e2e: `oai/e2e/tests/inpaint-mask.spec.ts` (tall viewport so the canvas clears the sticky submit bar).

---

## Starred prompts button

The **Starred prompts** button on the Prompt label row (`imggen-starred-prompts-open`) opens `SavedPromptsDrawer` on the **Starred** tab (`initialKind="starred"`, bucket `imggen-prompt`, `previews`) — the same drawer as the textarea's list icon, which keeps its last-used tab. Picking a prompt fills the form and closes the drawer. It replaced the old text "Prompt generator" (LLM rewrite of the user's idea), which was removed together with its REST routes (`/api/promptgen/{capabilities,generate,poll}`) and the `generate_prompt` WS command; the per-mode `imggen-promptgen-{mode}` prompt-library rows it left behind are unused.

The same `imggen-prompt` / `imggen-negative` libraries (recent + starred, edit, delete, previews) are
exposed by the Go CLI as `oai image prompts …` and `oai image generate --star` (`oai/cli/prompts.go`,
see the `oai-cli` skill). Changing `routes/prompts.rs` DTOs, bucket names, or dedupe/limit rules
means updating the CLI and `oai/cli/README.md` too.

The **video** prompt generator (img2video, `VideoPromptGenerator` → `generate_video_prompt` on `/api/ws/promptgen`) is a separate feature and is unchanged.

---

## Prompt placeholders (`{?}` and `{category}`)

Two independent substitution mechanisms can appear in the Prompt textarea, both surfaced via the `RandomNamesWidget` hint in `TopBar`:

| Placeholder | Where resolved | Source |
|-------------|-----------------|--------|
| `{?}` | **Server**, at job creation | `image_job_names::expand_prompt_placeholders` (`backend/src/services/image_job_names.rs`) — random two-word name (`names` crate), dashes → spaces |
| `{color}`, `{animal}`, `{adjective}`, `{country}`, `{language}`, `{name}`, `{starwars}` | **Frontend**, before submit | `expandPromptCategoryPlaceholders` (`frontend/src/lib/promptPlaceholders.ts`) — [unique-names-generator](https://www.npmjs.com/package/unique-names-generator) dictionaries |

- Category tokens are matched case-insensitively (`{Color}` works); unknown `{...}` tokens — including `{?}` — are left untouched by the frontend expander so the server still substitutes them.
- **Uniqueness (named placeholders):** each placeholder occurrence gets a distinct value from its dictionary within the same expansion pass. `ImageGenerationPage` creates one `PlaceholderUsage` map (`createPlaceholderUsage()`) per submit call for a single job (`onSubmit`), but shares **one** map across the whole loop in `onSubmitMultiple` — so a "Generate multiple" batch never repeats a `{color}`/`{animal}`/etc. value across jobs, mirroring how `{?}` already guarantees distinct names within one prompt server-side. The dictionary resets (clears used-set) if a batch is larger than the dictionary size, rather than looping forever.
- `buildSubmitRequest(promptOverride?)` takes the already-expanded prompt string instead of reading `prompt` state directly, so the textarea itself still shows the raw `{color}`/`{?}` template — only the submitted payload is resolved.
- Retry / "Generate again" (`onResubmitJob` → `retryImageJob`) replays the **stored, already-expanded** prompt from the original job — no re-expansion, so a retried job keeps the exact values it was first generated with. **Edit original** loads the stored template instead (fresh values on submit) — see below.
- Adding a category: extend `CATEGORY_DICTIONARIES` in `promptPlaceholders.ts` with another `unique-names-generator` dictionary (or a custom `string[]`).

---

### Reverse substitutions (✨ magic button)

Icon-only sparkles button that turns literal values back into placeholders (`red` → `{color}`).
`reversePromptSubstitutions` (`lib/promptPlaceholders.ts`) is the pure matcher: builtin dictionaries
+ the user's custom placeholders, whole-word, case-insensitive, longest value first, entries ≤ 2
words, existing `{…}` left alone; `{?}`/`{random}` never match. A value in several lists goes to
custom first, then builtins alphabetically, **`{adjective}` last**. Hook `hooks/useReverseSubstitutions.ts`
(fetches custom placeholders + the registry, drives the sweep/nudge animation classes in `index.css`) and
`components/imggen/ReverseSubstitutionsButton.tsx` are used on the Prompt row here, in
`QuickGenerateDialog`, the persona photo prompt, and (as a toggle, `allowReverse`) Prompt Studio
assistant replies (`PromptActions`).

Registry (per user, Settings → "Reverse substitutions"): words never substituted + placeholder names
never tried. `GET/PUT /api/me/reverse-exclusions`, table `user_reverse_exclusions`
(`db/reverse_exclusions.rs`, normalization + limits unit-tested), itest `test_reverse_exclusions.py`.

---

### Original vs substituted prompt (`prompt_template`)

Every image job stores both the prompt the model got (`job.prompt`, placeholders
substituted) and the prompt as typed (`ImagePipelineParams.prompt_template`, JSON — no
migration). `start_job` defaults a missing template to the prompt as received, *before*
it resolves `{?}` (`default_prompt_template`), so API/LLM callers (Movie, Image Cycles
without placeholders) still record one. Image Cycles keeps each fresh step's
pre-expansion text in `Step.prompt_template` and forwards it; Hallucinate sends the
template outside studio mode. Read it via `image_jobs::prompt_template_for_job`.

- Surfaces: `JobDetailsResponse.prompt_template`, `GenerationInfo.prompt_template`
  (gallery), top-level `prompt_template` in the per-file `generation_parameters` row
  (survives file deletion; Image Tools carry it to derived files).
- **Backward compatibility:** older jobs/rows have no template → `null`; older
  `generation_parameters` rows may hold it only under `pipeline_params`
  (`storedPromptTemplate` reads both). The UI offers the original only when it exists
  **and differs** from the prompt (`distinctPromptTemplate` in `lib/imggen.ts`).
- UI: job detail shows `Original: …` (`imggen-job-original-prompt`) and **Edit
  original** (`imggen-edit-original`) beside **Edit prompt**; Files properties
  (`file-properties-edit-original`, `generateAgain.useOriginalPrompt`); Gallery prompt
  sheet (`gallery-prompt-use-original`); Model Wars (`wars-edit` = substituted,
  `wars-edit-original`); persona photo sheet (`persona-photo-edit-prompt` /
  `persona-photo-edit-original`); Image Cycles viewer shows the original. CLI
  `oai image job` / `oai persona photo` print an `Original:` line.
- Mocked e2e: `oai/e2e/tests/original-prompt.spec.ts`.

---

### Inline prompt choices

`{a|b|c}` picks one literal option independently per occurrence and per job; repeats
are allowed, unlike the used-value tracking for named placeholders. Options preserve
case and internal spacing, trim surrounding whitespace, and may be empty (`{hat|}`).
Alternatives contain no nested braces. Choices also expand inside custom variants,
subject to the existing recursion limit. Unknown tokens and `{?}` keep their existing
behavior.

Keep all three expanders aligned: `frontend/src/lib/promptPlaceholders.ts`,
`backend/src/services/prompt_expansion.rs`, and `cli/placeholders.go`. The web UI
expands before submission; MCP `generate_images` and `expand_prompt` use the Rust
expander; CLI `image generate` and `image placeholders expand` use the Go expander.
The REST job creator still only resolves `{?}`. Store the raw `prompt_template`;
retry replays the resolved prompt, while a fresh generation from the template picks
again. Pass templates unchanged to MCP rather than selecting their options yourself.

---

## REST API (Bearer)

| Method | Path | Notes |
|--------|------|-------|
| POST | `/api/images/upload` | multipart `file`; max **32MB** |
| GET | `/api/images/external-resize` | `{ available, threshold_bytes }` for the External resize checkbox |
| POST | `/api/images/jobs` | `StartJobParams` → `{ job_id, status: "submitted" }` |
| GET | `/api/images/jobs` | last **50** jobs, full detail |
| GET | `/api/images/jobs/{id}` | job + files + events + offload ids |
| POST | `/api/images/jobs/{id}/poll` | poll MQ + persist + return outputs |
| POST | `/api/images/jobs/{id}/cancel` | **image-specific** cancel (updates DB) |
| GET | `/api/images/files/{id}` | bytes; JWT header or `?token=` |
| GET | `/api/images/capabilities` | empty if no client token |
| GET | `/api/progress/running` | DB-only list for drawer |
| POST | `/api/debug/offload_poll` | `{ cap, id }` raw MQ JSON |
| GET | `/api/files` | user file browser metadata |

**Chat cancel** uses `POST /api/tasks/cancel/{cap}/{id}` — **not** for OAI job rows; images use **`/api/images/jobs/{id}/cancel`**.

### `StartJobParams` (JSON)

`capability`, `prompt`, `negative_prompt?`, `override_negative`, `width`, `height`, `seed?`, `workflow?`, `input_image_id?`, `data_preparation?` (map string→string), `prompt_template?` (raw textarea text before placeholder expansion — stored in `pipeline_params_json`, replayed on retry).

`high_priority` (bool, default false) — the form's **High priority** checkbox
(`imggen-high-priority-checkbox`, below the Generate multiple / Stash / Stashed row). Sends OffloadMQ `priority: 2` on
**every** task the job submits: the main task, the external-resize pre-step, the
promoted task, and the upscale stage (`submit_img_task_with_priority`; regular submits
omit the field). Stored in `ImagePipelineParams.high_priority` (JSON, no migration;
only written when true), so retry / "Edit prompt" replay it. Job detail meta shows
`· High priority` (`imggen-job-high-priority`). OAI deliberately exposes only regular
vs high, not low/critical. **Admin-only**: `image_jobs::start_job` answers 403 when a
non-admin sends `high_priority: true`; `retry_job` silently downgrades a stored high job
to regular for a non-admin; the checkbox renders only for admins (`useAdminStatus`) and
the request sends `isAdmin && highPriority`. Restoring from a job keeps its stored value
(absent = regular); restoring from library-file metadata without a full
`pipeline_params` snapshot leaves the checkbox as it was. The Go CLI exposes it as `oai image generate --high-priority` (same admin gate; `image retry` replays the stored value). MCP, Image Cycles, Model Wars and Movie child jobs
submit regular. Tests: mocked e2e `oai/e2e/tests/high-priority.spec.ts` (admin + non-admin), itest `TestStartImageJob::test_high_priority_is_admin_only`.

### Stash (deferred generations)

**Stash** (`imggen-stash-add`, outline button beside "Generate multiple" in `imggen-secondary-actions`, under Generate) saves what Generate would
submit — one entry per input image — **without** creating a job. It is **never disabled**
(unlike Generate, and not even while a Generate is in flight): a missing prompt, input image
or model is reported in `imggen-error` instead. **Stashed (N)**
(`imggen-stash-open`) — and the inbox icon in the Pipelines toolbar (`imggen-pipelines-stash-open`, count badge `imggen-pipelines-stash-count`) — open `components/imggen/ImageStashDrawer.tsx`, a right `Sheet`
(`imggen-stash-drawer`) listing entries newest first; **Start now**
(`imggen-stash-start-{id}`) removes the entry and submits it (the page then shows the
job like a normal Generate), trash (`imggen-stash-delete-{id}`) discards it, **Start
all** (`imggen-stash-start-all`) runs them oldest first. State: `hooks/useImageStash.ts`.

| Method | Path | Notes |
|--------|------|-------|
| GET | `/api/images/stash` | `[{ id, created_at, request }]`, newest first |
| POST | `/api/images/stash` | body = `StartJobParams`; validated like `start_job` (`image_jobs::validate_request`: capability, prompt, owned input, admin-only `high_priority`) → 201 entry. Cap 200 per user |
| DELETE | `/api/images/stash/{id}` | 204 |
| POST | `/api/images/stash/{id}/start` | → 201 `{ job_id, status }` |

- Table `image_stash_entries` (`request_json` text, migration `…_000040`);
  `db/image_stash.rs`, `services/image_stash.rs`, `routes/image_stash.rs`.
- The stored prompt is the **raw template**: placeholders (`{color}`, custom, `{?}`)
  are expanded **server-side at start** (`PromptExpander`), so each start draws fresh
  values. Recents are recorded when stashing.
- Start "takes" the row (find + delete, only one concurrent caller wins) and
  **restores** it (same id/`created_at`) if the submit fails.
- Tests: itest `oai/itests/tests/test_image_stash.py`, mocked e2e `oai/e2e/tests/stash.spec.ts`.

### Saved-prompt previews

On completion `fetch_and_store_outputs` hands the output thumbnail (384px; video → frame) to `prompt_previews::attach_preview("imggen-prompt", prompt_template ?? job.prompt)`. It copies the JPEG to `users/{u}/prompt_previews/imggen-prompt/{sha256(content)}.jpg` (latest generation wins) and sets `preview_updated_at` on every entry with that exact text. Best-effort — never fails the job. The Prompt textarea passes `previews` to `PromptTextarea`, enabling the drawer's Gallery / Mixed / Text view modes.

---

## Job status transitions

### DB `image_generation_jobs.status`

| Status | Source |
|--------|--------|
| `created` | `create_job` |
| `submitted` | after OffloadMQ submit |
| MQ mirrors | `pending`, `running`, … from poll |
| `cancelRequested` | MQ cancel on running task |
| `completed` | outputs stored |
| `failed` / `canceled` | MQ terminal + `mark_failed` (`job.error` from `output.error`) |

**Service terminal:** `completed` \| `failed` \| `canceled` only (`is_terminal`).

### Poll handling (`poll_job` / worker)

| MQ status | Action |
|-----------|--------|
| `completed` | `fetch_and_store_outputs` |
| `failed` \| `canceled` | `mark_failed` |
| `cancelRequested` | update job status, keep polling |
| other | update job status to poll status |

### Pipeline events (`image_pipeline_events`)

Examples: `job.created`, `offload.output_bucket.create`, `offload.input.upload`, `offload.submit`, `offload.poll`, `worker.offload.poll`, `offload.cancel`, `download.outputs`, `job.finalize`.

**UI:** hides `offload.poll` / `worker.offload.poll` via `pipelineEventsWithoutPolls` (`POLL_EVENT_STEPS` in `imggen.ts`).

---

## Polling

| Layer | Interval | Behavior |
|-------|----------|----------|
| **ImageGenerationPage** | 5s | `POST …/poll` while active job non-terminal |
| **useRunningImageJobs** | 5s | `GET /api/progress/running` |
| **image_pipeline_worker** | 20s | `run_background_reconcile_pass` — poll in-flight + reconcile completed missing files |

**Frontend polling rules (keep these — they're what stops the page lagging):**

- `ProgressContext`'s background loop is a chained `setTimeout` (never overlaps), polls at most 3 jobs at once, skips hidden tabs, and **skips the job the page is showing** (`setForegroundImageJob`) — except while it is `cancelRequested`, since only that loop re-issues the cancel.
- `useRunningImageJobs` background ticks are silent (no `loading` flip) and publish a new array only when the payload changed; `refresh()` (drawer button) shows the spinner.
- Page `runPoll` has a per-job in-flight guard, applies all state in one batch after its last `await`, and only drives the `polling` spinner for manual "Poll now" (`{ manual: true }`).
- Job lists/details go through `mergeJob` / `mergeJobList` / `upsertJob` (`lib/imggen.ts`), which keep object identity for unchanged jobs. `ImageJobHistorySidebar` and its `PipelineRow` are `memo`'d and need stable callbacks (`onSidebarSelectNew/Job`). Don't put `layout` back on the row `motion.li` — framer-motion measures every row on every render.

**No-flash rules (placeholders):**

- `selectedJob` is **derived**: the fetched job if it matches `viewedJobId`, else the entry from `jobs` (the list endpoint returns full details). Selecting a listed job renders instantly; `imggen-job-detail-skeleton` is only for a job not in the list. Never gate the detail on the per-job fetch.
- `displayStatus` / `displayStage` ignore `activePoll` unless `activePoll.job_id === viewedJobId` — a late poll for the previous job must not leak in.
- Images go through `components/LoadingImage.tsx` with intrinsic `width`/`height` (`intrinsicSize()`), so the box is reserved at the right aspect ratio with a pulse placeholder, then fades in; memory-cached images skip both. Sidebar thumbnails use `placeholderClassName="opacity-0"` over the tile fill.
- Initial fetches (settings, jobs, capabilities, external-resize) run in parallel. `capabilitiesStatus` starts as `'loading'`, and the picker stays on its skeleton (`pickerStatus`) until the first model is picked in a `useLayoutEffect` that waits for the job list, so the last-used model wins. This avoids the old "No models" → "Pick model" → model sequence.
- The sidebar skeleton shows only while the list is empty; manual refresh just spins the icon.

**Running list:** `list_user_active_offload_tasks` — non-terminal jobs with offload row; display status prefers `task.last_poll_status` else `job.status`.

---

## Restart all recent failures

Sidebar-header icon button (`imggen-retry-failures` / `describe-retry-failures`, with a count badge) on
Image Generation and Describe image. It shows only when the loaded history (the newest jobs from the list
endpoint) has `failed` jobs, and it calls the existing per-job retry on each one. Already-retried ids live in
page state (`recentFailedJobs` in `lib/imggen.ts`), so a reload offers them again. Mocked e2e:
`oai/e2e/tests/retry-failures.spec.ts`.

## Cancel

| UI | API |
|----|-----|
| Job detail `imggen-cancel-job` | `cancelImageJob` |
| Progress drawer `progress-cancel-image:{job_id}` | same |

Backend: `image_jobs::cancel_job` → `OffloadImageClient::cancel_task` → `update_job_status` with MQ response → event `offload.cancel`.

- Disabled until `selectedJob.offload_task_id` exists
- Fails if job already terminal
- Page: `refreshJob` + `runPoll` + `refreshRunningImageJobs` after cancel

---

## Debug (ToolDebug)

- `tool-debug-open` on job header when `toolDebugReady(offload_cap, offload_task_id)`
- `POST /api/debug/offload_poll` — `debug_offload.rs` uses **`chat_client`** + `poll_task_raw` (same API key as image pipeline)
- Output: pretty-printed **JSON** in `tool-debug-poll` (not YAML)

---

## Storage

| Kind | Path pattern |
|------|----------------|
| Upload input | `users/{user_id}/images/input/{image_id}.jpg` |
| Job output | `users/{user_id}/images/output/{job_id}/{image_id}.jpg` |
| Processing | `image_processing::process_image` — `vipsthumbnail`/`vipsheader` CLI subprocesses; max edge **1920** for uploads / **4096** (`MAX_GENERATED_EDGE`) for imggen outputs, JPEG q=90; EXIF orientation baked in and dropped; uploads keep other EXIF via `process_upload`, Image Tools outputs inherit the input's EXIF + generation parameters (`CarriedExif`) |

`imageFileUrl(imageId, token)` → `/api/images/files/{id}?token=…` for `<img>` / links.

**Outputs:** if MQ returns multiple images, backend stores **last** image in list.

**Reconcile:** completed job without files → worker/user poll retries download; admin `POST …/reconcile`.

**vips CLI dependency:** `image_processing.rs` shells out to the `vipsthumbnail`/`vipsheader` binaries as subprocesses — no libvips linking at build time. Every resize/reencode spawn (plus the `ffmpeg` video-thumbnail spawn) is serialized through a process-wide gate (`SUBPROCESS_GATE` in `image_processing.rs`) so only one runs at a time. Dev requires `brew install vips` (macOS) or `apt-get install libvips-tools` (Linux) — the CLI must be on `PATH` at runtime. Docker image installs `libvips-tools` in the runtime stage. `task dev` / `task build:backend` check for the CLI on `PATH` and fail fast with a hint if missing.

---

## Backend file map

| Path | Role |
|------|------|
| `backend/src/routes/images.rs` | Handlers + DTOs |
| `backend/src/services/image_jobs/` | `start.rs` upload/start/retry · `poll.rs` poll/cancel/reconcile/worker pass · `outputs.rs` download + persist · `files.rs` file ops/cleanup · `details.rs` job views + capabilities · `mod.rs` shared helpers (`record_event`) |
| `backend/src/services/image_processing.rs` | Normalize bytes (no I/O) |
| `backend/src/db/image_generation.rs` | Jobs, files, events, offload tasks |
| `backend/src/offload/image_tasks.rs` | `OffloadImageClient` |
| `backend/src/services/offload_factory.rs` | `image_client` / `chat_client` |
| `backend/src/jobs/image_pipeline_worker.rs` | Background ticker |
| `backend/src/services/progress.rs` | Running jobs for drawer |
| `backend/src/routes/progress.rs`, `files.rs`, `admin.rs`, `debug.rs` | |
| `backend/src/services/promptgen.rs` + `backend/src/ws/promptgen.rs` | Video prompt generator (vision LLM, WS only) |
| `backend/src/app.rs` | Route registration |

### DB tables

`image_generation_jobs`, `image_files`, `image_offload_tasks`, `image_pipeline_events`, `image_worker_logs`, `image_stash_entries`.

---

## Admin routes (admin middleware)

| Method | Path |
|--------|------|
| GET | `/api/admin/images/jobs` |
| GET | `/api/admin/images/jobs/{id}` |
| POST | `/api/admin/images/jobs/{id}/reconcile` |
| GET | `/api/admin/images/files` |
| GET | `/api/admin/images/events` |
| GET | `/api/admin/images/offload_tasks` |
| GET | `/api/admin/images/worker_logs` |

Frontend: `listImageWorkerLogs` in `api/admin.ts`; link from Settings `settings-worker-logs-link`.

---

## ProgressContext / GlobalProgressDrawer

- `useRunningImageJobs` → all rows from `/api/progress/running` (5s refresh); `ProgressContext` splits them by `source`: `runningImageJobs` (`image`), `runningDescribeJobs` (`describe`, keys `describe:{job_id}`, cancel `progress-cancel-describe:{job_id}` → `cancelDescribeJob`) and `runningImgUtilsJobs` (`img-utils`, keys `img-utils:{job_id}`, "Image tools" panel, cancel → `cancelImgUtilsJob`). The shell's background poll calls `pollImageJob` / `pollDescribeJob` / `pollImgUtilsJob` per row by source. TopBar badge counts chat + image + describe + image tools.
- `TopBar` badge: chat running count + image running count
- Drawer image rows: key `image:{job_id}`; cancel → `cancelImageJob`
- `progress-refresh` reloads image list only (chat tasks are in-memory `WorkloadContext`)
- `ImageGenerationPage` calls `refreshRunningImageJobs()` after cancel

---

## data-testid reference

```
image-generation-page, imggen-pipelines-sidebar,
imggen-pipeline-new, imggen-pipeline-item-{job_id},
imggen-new-panel, imggen-mode-tabs, imggen-mode-img2img,
imggen-capability-select, imggen-input-section, imggen-upload-input,
imggen-rescale, imggen-prompt, imggen-negative-toggle,
imggen-starred-prompts-open, prompt-library-drawer, video-promptgen-*,
imggen-width, imggen-height, imggen-swap-dims, imggen-copy-from-input,
imggen-resolution-toggles, imggen-original-resolution, imggen-keep-proportions,
imggen-external-resize, imggen-external-resize-checkbox,
describe-external-resize, describe-external-resize-checkbox,
imggen-input-grid, imggen-input-thumb-{id}, imggen-input-remove-{id}, imggen-input-clear,
imggen-multi-input-dims-hint, imggen-generate-multiple-open, imggen-picker-selected-count,
describe-upload-input, describe-input-grid, describe-input-thumb-{id},
describe-input-remove-{id}, describe-input-clear,
imggen-submit-job, imggen-stash-add, imggen-stash-open, imggen-stash-drawer,
imggen-stash-item-{id}, imggen-stash-start-{id}, imggen-stash-delete-{id}, imggen-stash-start-all,
imggen-job-detail, imggen-poll-job, imggen-cancel-job,
imggen-pipeline, imggen-pipeline-toggle, imggen-pipeline-status,
tool-debug-open, tool-debug-modal, tool-debug-fetch-poll, tool-debug-poll,
progress-toggle, progress-drawer, progress-refresh,
progress-row-image:{job_id}, progress-cancel-image:{job_id}
```

---

## Common tasks

### Add a field to submit payload

1. `StartJobParams` in `image_jobs/start.rs` + `build_submit_payload`
2. `StartImageJobRequest` in `api/images.ts`
3. `ImageGenerationPage` form state + submit body
4. Agent capability schema on OffloadMQ side if needed

### Change rescale / dataPreparation

`RescaleControls.tsx` + `rescaleDataPrep` in `imggen.ts` — must match agent/sandbox glob→action convention.

### Debug stuck job

1. ToolDebug poll JSON
2. Job detail pipeline timeline (non-poll events)
3. Admin worker logs / reconcile
4. Check MQ agent + `imggen.*` capability online
5. Reproduce from a terminal: the `oai` CLI is probably installed on this Mac (`~/go/bin/oai`,
   usually logged in to prod — `oai whoami`). `oai image generate "…" -o /tmp/x.jpg` runs
   the same submit → poll flow as the page; see the `oai-cli` / `oai-app` skills

### New pipeline event for UI

Record via `record_event` (`image_jobs/mod.rs`); add to timeline unless poll noise (extend `POLL_EVENT_STEPS` if hiding).

---

## Pitfalls

1. **No WebSocket** — do not use `ws/` or `WorkloadContext` for image progress.
2. **`cancelRequested` is not UI-terminal** — auto-poll continues until `canceled`/`failed`/`completed`.
3. **Cancel needs offload row** — short window after submit.
4. **Capabilities empty** — missing client token or no `imggen.*` agents.
5. **Debug uses `OffloadClient` (chat factory)** — same MQ poll endpoint as images.
6. **Img2img rescale ≠ upload resize** — OAI normalizes upload to 1920px via `vipsthumbnail`; MQ `dataPreparation` scales bucket files for the agent.
7. **Progress drawer does not poll MQ** — only DB; use page poll or worker for fresh state.
8. **No dedicated image itests** — admin 403 tests only; extend `oai/itests` when adding contract tests.
9. **The vips CLI must be on `PATH` at runtime** — `image_processing.rs` shells out to `vipsthumbnail`/`vipsheader` as subprocesses (no build-time linking). Missing binary = runtime `AppError::Internal("... spawn failed")` on the first upload/job, not a build failure. Run `task install` or `brew install vips` (macOS) / `apt-get install libvips-tools` (Linux) before `task dev`.

---

## Tests

- `oai/itests/tests/test_admin.py` — 403 on `/api/admin/images/jobs`, `/api/admin/images/files`
- No `test_images.py` yet — add when stabilizing REST contract
- Frontend E2E tests (Playwright) live in `oai/e2e/tests/images.spec.ts`.
- `oai/e2e/tests/multi-input.spec.ts` — fully mocked (`page.route('**/api/**')`, no
  backend) multi-image input for img2img and Describe: one job per image, per-input dims,
  Generate multiple disabled, append/remove/clear, library multi-select.
  - **Run E2E tests:** `cd oai/e2e && npm test` (Requires `task dev` running)

---

## Image Tools (`/app/img-utils`) — moved to its own skill

The `img-utils.*` / `image_resize` "Image Tools" feature (one-shot transforms: depth, face
swap, SeedVR2 upscale, Basic resize) now has a **dedicated skill**:
`.claude/skills/oai-img-tools/SKILL.md`. Read that when touching
`frontend/src/pages/ImgUtilsPage.tsx`, `components/imgutils/**`, `api/imgUtils.ts`,
`backend/src/{routes,services,db}/img_utils.rs`, `jobs/img_utils_worker.rs`, or the agent's
img-utils workflow/autowiring. The overview below is kept as a quick orientation only.

Where image generation is a bespoke multi-file pipeline, Image Tools is a plain
**offload-job framework** feature (`db/offload_jobs.rs` + `services/offload_job.rs` +
`worker_runtime`) — see `.claude/skills/oai-new-feature/SKILL.md` for that shape.

**What it is:** one-shot transforms with no prompt — an image in, one image out.
**Two capability families** share the page, the `img_utils_jobs` table and every endpoint:

| Family | `kind` | Tools | Contract |
|--------|--------|-------|----------|
| `img-utils.*` | `comfy` | `img-utils.depth` (Lotus), `img-utils.face_swap` (ReActor) — need ComfyUI + an installed workflow | `docs/img-utils-api.md` |
| `image_resize` | `resize` | **Basic resize** — Pillow only, no GPU, so it is online wherever any agent is | `docs/image-resize-api.md` |

**File map**

| Layer | File |
|-------|------|
| Page | `frontend/src/pages/ImgUtilsPage.tsx` |
| Sidebar | `frontend/src/components/imgutils/ImgUtilsHistorySidebar.tsx` |
| Resize form | `frontend/src/components/imgutils/ResizeControls.tsx` |
| API client | `frontend/src/api/imgUtils.ts` (resize form model + `resizeOptionsFromForm`) |
| Routes | `backend/src/routes/img_utils.rs` |
| Service | `backend/src/services/img_utils.rs` |
| Resize payload rules | `backend/src/services/image_resize.rs` (`ResizeOptions`, unit-tested) |
| DB | `backend/src/db/img_utils.rs`, `db/entities/img_utils_jobs.rs` |
| Worker | `backend/src/jobs/img_utils_worker.rs` (`IMG_UTILS_WORKER_TICK_SECS`, `IMG_UTILS_WORKER_BATCH_SIZE`) |

**Basic resize specifics**

- `img_utils_jobs.workflow` holds the synthetic `basic_resize` (`RESIZE_WORKFLOW`); the
  agent payload has no `workflow` field, so the name never leaves OAI. `prettyLabel`
  renders it as "Basic resize".
- Options are the payload (flat `method`/`mode`/`width`/`height`/`scale`/`format`/
  `quality`/`allow_upscale`), **not** `secondary_prompts`. They are validated on submit and
  stored normalized, so **Retry** replays them.
- `method` is checked against the filters the online agent published in its brackets
  (`image_resize[nearest;box;…]`), surfaced as `ImgUtilCapability.methods`.
- Dimensions are capped at `MAX_IMAGE_EDGE` (1920) — OAI downscales every stored image to
  that, so a bigger request could never be delivered.
- `list_capabilities` fetches both families in **one** round trip via
  `OffloadClient::list_capabilities_raw` + `parse_capabilities_with_prefix`.

**Key differences from image generation**

1. **No `image_generation_jobs` row.** `img_utils_jobs` is its own table; there are no
   pipeline events and no `image_offload_tasks` row, so there is no Progress-drawer entry
   and no ToolDebug view. The page's own 3 s auto-poll is the only progress signal — but
   `img_utils_jobs.started_at` / `typical_runtime_seconds` (set in `on_poll` of
   `ImgUtilsReconciler`, mirroring the image pipeline's `mark_offload_task_started`) feed
   the same `JobProgressBar` component image generation uses, so the running-job bar looks
   identical on both pages.
2. **Reuses `image_files` for both ends.** Inputs come from the shared
   `POST /api/images/upload`; the result is stored via
   `image_jobs::store_offload_output_image` with `job_id = None` and
   `direction = "output"`, so it is served by `/api/images/files/{id}`, gets a thumbnail,
   counts toward the user's quota, and shows up in **My Files**.
3. **Tools are discovered, not hardcoded.** `GET /api/img-utils/capabilities` lists
   whatever `img-utils.*` agents are online (plus `image_resize`). Adding a workflow on an
   agent adds a tool to the UI with no OAI change. Only two name-based special cases exist: a utility whose
   name starts with `face_swap` gets a second upload slot
   (`utility_needs_source_image` in `services/img_utils.rs`, `needs_source_image` in the
   DTO), and `UTILITY_HINTS` in `ImgUtilsPage.tsx` holds the blurbs.
4. **Two buckets per job.** Input bucket is created with `rm_after_task=true`; the output
   bucket is persisted in `img_utils_jobs.output_bucket_uid`. Bucket files are named
   `input_<image_id>.jpg` / `source_<image_id>.jpg` so the same upload can fill both slots
   without colliding on the agent.
5. **`delete_job` removes the output image only** — the input is a user upload shared with
   the rest of the app.
6. **Same `ImageLightbox` as image generation.** The job-detail image (and both panes of
   compare mode) use `components/ImageLightbox.tsx` with the same action set as
   `ImageGenerationPage`: Edit → img2img, Animate → img2video (both via
   `ImggenRouteState.useInputImage`, `navigate('/app/images', { state })`), Image Tools →
   reload as this page's own input (`applyAsInput`, in-page — no navigation), NSFW scan,
   star, download, delete (output only). `GET`/`poll` responses resolve `input_image` /
   `source_image` / `output_image` (`JobImageRef`, extends `UploadedImage`) so the page
   never needs a second lookup to get filename/dimensions for these actions; the list
   endpoint leaves them `null`.
7. **Compare mode** (`imgutils-compare-toggle`, shown once a job has both an input and an
   output) toggles a two-pane before/after grid — the same pattern as img2img compare on
   `ImageGenerationPage`, reset to off on every job switch.

---

## Prompt Studio entry points

The Prompt label row has **Prompt studio** (`imggen-prompt-studio-open`) and the Describe result
header has one too (`describe-prompt-studio-open`). Both `navigate('/app/prompt-studio', { state:
{ examplePrompt } })` (`PromptStudioRouteState`, `lib/promptStudio.ts`). Studio replies come back
through the existing `ImggenRouteState.usePrompt`. See `oai/docs/oai-prompt-studio.md`.

**Quick txt2img dialog** — `components/imggen/QuickGenerateDialog.tsx` (moved from
`components/describe/`) + hook `components/imggen/useQuickTxt2Img.ts` (model list, first-online pick,
N independent `startImageJob` submits, records the prompt in `imggen-prompt`). Used by Describe Image
(`testIdPrefix` default `describe-generate`) and Prompt Studio's Generate action / prompt editor.
The dialog deliberately does not focus the prompt field on open.

**Generate last N prompts** — `components/describe/DescribeBatchGenerateDialog.tsx`, opened by the
icon-only `describe-batch-open` button in the Describe header (disabled with no finished results;
`testIdPrefix` `describe-batch`). Takes the newest N (3/5/8/10, default 5) Describe results from the
page's job list as editable cards, each with a ✕ (`describe-batch-card-remove-{id}`) that only drops it
from the batch — it never deletes the job. Model / size / images-per-prompt apply to every card; the ✨
button reverses substitutions across all cards (`reverseManyTexts`, one lookup of placeholders +
exclusions). Submit goes through `useQuickTxt2Img().generateMany`, which shares **one** placeholder-usage
map across the whole batch (no repeated `{color}` values across prompts). Prompts × images is capped at
48. Mocked e2e: `oai/e2e/tests/describe-batch-generate.spec.ts`.
