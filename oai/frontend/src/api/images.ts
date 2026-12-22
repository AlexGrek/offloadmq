import { apiRequest as request } from './http'

export interface UploadedImage {
  image_id: string
  filename: string
  content_type: string
  width: number
  height: number
  size_bytes: number
  rescaled: boolean
  reencoded: boolean
}

export interface ImagePipelineRescaleParams {
  enabled: boolean
  mode: 'exact' | 'max'
  width: number
  height: number
  px?: number | null
  mp?: number | null
}

export interface ImageUpscaleParams {
  capability: string
  workflow: string
  scale: number
}

/** Full pipeline snapshot stored on each job and returned in job details. */
export interface ImagePipelineParams {
  upscale?: ImageUpscaleParams
  priority?: 'low' | 'normal' | 'high'
  capability: string
  prompt: string
  negative_prompt?: string | null
  override_negative: boolean
  width: number
  height: number
  seed?: number | null
  workflow: 'txt2img' | 'img2img' | 'txt2video' | 'img2video'
  input_image_id?: string | null
  input_mask_id?: string | null
  data_preparation?: Record<string, string> | null
  rescale?: ImagePipelineRescaleParams | null
  video_length?: number | null
  /** Whether the input was shrunk by an `image_resize` agent pre-step. */
  external_resize?: boolean
  /** Whether the job's OffloadMQ tasks were queued at high priority. On a job's
   *  own snapshot absent = regular; `undefined` after `pipelineParamsFromStored`
   *  with no snapshot = unknown (the form keeps its current choice). */
  high_priority?: boolean
  /** The prompt as typed, before placeholder substitution. Absent on older jobs. */
  prompt_template?: string | null
  /** steps / cfg / denoise / temperature overrides; absent = workflow default. */
  workflow_params?: Record<string, number>
}

export interface StartImageJobRequest {
  upscale?: ImageUpscaleParams
  priority?: 'low' | 'normal' | 'high'
  capability: string
  prompt: string
  negative_prompt?: string | null
  /** When true, send negative_prompt to OffloadMQ; when false, use workflow default. */
  override_negative?: boolean
  width: number
  height: number
  seed?: number | null
  workflow?: 'txt2img' | 'img2img' | 'txt2video' | 'img2video'
  input_image_id?: string | null
  input_mask_id?: string | null
  /** OffloadMQ dataPreparation (glob → action), e.g. `{ "*": "scale/768x768" }`. */
  data_preparation?: Record<string, string> | null
  /** UI rescale state at submit time (img2img). */
  rescale?: ImagePipelineRescaleParams | null
  /** Number of frames for video generation workflows. */
  video_length?: number | null
  /** Shrink the input image with an `image_resize` task on an agent before the
   *  generation task runs, instead of decoding it in the backend. img2img /
   *  img2video only — ignored when there is no input image. */
  external_resize?: boolean
  /** Queue the job's OffloadMQ tasks at high priority instead of regular, so
   *  they are picked up before regular jobs waiting for the same model.
   *  Admin-only: the backend answers 403 for anyone else. */
  high_priority?: boolean
  /** Prompt as typed, before placeholder expansion. The finished job's thumbnail
   *  becomes the preview of the saved prompt with exactly this text. */
  prompt_template?: string | null
  /** steps / cfg / denoise / temperature overrides; omitted knobs use the workflow default. */
  workflow_params?: Record<string, number>
}

/** Whether the External resize option can be offered, and when it defaults on. */
export interface ExternalResizeInfo {
  /** True when an online agent advertises `image_resize`. */
  available: boolean
  /** Uploads larger than this get the option ticked automatically. */
  threshold_bytes: number
}

export function getExternalResizeInfo(token: string): Promise<ExternalResizeInfo> {
  return request('/api/images/external-resize', token)
}

/** Whether External resize should start ticked for a given stored input size.
 *  Pass `Infinity` as the threshold while the info request is still in flight —
 *  the option is hidden then anyway. */
export function externalResizeDefault(
  sizeBytes: number | null | undefined,
  thresholdBytes: number,
): boolean {
  return sizeBytes != null && sizeBytes > thresholdBytes
}

export interface StartImageJobResponse {
  job_id: string
  status: string
}

export interface ImageRef {
  image_id: string
  filename: string
  width: number
  height: number
  content_type: string
  size_bytes: number
}

export interface PollImageJobResponse {
  job_id: string
  status: string
  stage: string | null
  error: string | null
  output_images: ImageRef[]
  /** RFC3339 time the task began executing on an agent; null while still queued. */
  started_at?: string | null
  /** Heuristic execution-time estimate in seconds; null when unknown. */
  typical_runtime_seconds?: number | null
  /** RFC3339 time the task was submitted to OffloadMQ. */
  submitted_at?: string | null
  /** Time spent waiting in queue before an agent began execution, in seconds. */
  queued_seconds?: number | null
  /** Time spent actually executing on an agent, in seconds; null until terminal. */
  execution_seconds?: number | null
}

export interface ImageJobEvent {
  step: string
  state: string
  details: string | null
  created_at: string
}

export interface ImageJobFile {
  image_id: string
  direction: string
  source: string
  filename: string
  content_type: string
  width: number
  height: number
  size_bytes: number
  rescaled: boolean
  reencoded: boolean
}

export interface ImageJobDetails {
  job_id: string
  /** Human-readable name (e.g. `rusty-nail`). */
  display_name: string
  status: string
  /** The prompt the model received (placeholders substituted). */
  prompt: string
  /** The prompt as originally written, before substitution. `null`/absent on
   *  older jobs that never recorded one — then `prompt` is all there is. */
  prompt_template?: string | null
  negative_prompt: string | null
  capability: string
  workflow: string
  width: number
  height: number
  seed: number | null
  input_image_id: string | null
  pipeline_params: ImagePipelineParams
  error: string | null
  offload_cap: string | null
  offload_task_id: string | null
  started_at?: string | null
  typical_runtime_seconds?: number | null
  submitted_at?: string | null
  /** Time spent waiting in queue before an agent began execution, in seconds. */
  queued_seconds?: number | null
  /** Time spent actually executing on an agent, in seconds; null until terminal. */
  execution_seconds?: number | null
  files: ImageJobFile[]
  events: ImageJobEvent[]
}

export interface ImgGenCapability {
  base: string
  tags: string[]
  raw: string
  online: boolean
  last_available_at: string // RFC3339
  usage_count: number // times used in the requesting user's last 20 runs
}

export function uploadImage(token: string, file: File, kind?: 'inpaint_source' | 'mask'): Promise<UploadedImage> {
  const form = new FormData()
  form.append('file', file)
  return request(kind ? `/api/images/upload?kind=${kind}` : '/api/images/upload', token, { method: 'POST', body: form })
}

export function startImageJob(token: string, payload: StartImageJobRequest, signal?: AbortSignal): Promise<StartImageJobResponse> {
  return request('/api/images/jobs', token, { method: 'POST', body: JSON.stringify(payload), signal })
}

/** A generation request saved to run later (`/api/images/stash`). `request` is
 *  the stored job body with the prompt still unexpanded — placeholders are
 *  resolved server-side when the entry is started. */
export interface ImageStashEntry {
  id: string
  created_at: string
  request: StartImageJobRequest
}

export function listImageStash(token: string): Promise<ImageStashEntry[]> {
  return request('/api/images/stash', token)
}

export function stashImageJob(token: string, payload: StartImageJobRequest): Promise<ImageStashEntry> {
  return request('/api/images/stash', token, { method: 'POST', body: JSON.stringify(payload) })
}

export function deleteImageStashEntry(token: string, id: string): Promise<void> {
  return request(`/api/images/stash/${encodeURIComponent(id)}`, token, { method: 'DELETE' })
}

/** Removes the entry from the stash and submits it as an image job. */
export function startImageStashEntry(token: string, id: string): Promise<StartImageJobResponse> {
  return request(`/api/images/stash/${encodeURIComponent(id)}/start`, token, { method: 'POST' })
}

export function pollImageJob(token: string, jobId: string, signal?: AbortSignal): Promise<PollImageJobResponse> {
  return request(`/api/images/jobs/${jobId}/poll`, token, { method: 'POST', signal })
}

export interface CancelImageJobResponse {
  job_id: string
  status: string
  message: string
  offload_cap: string
  offload_task_id: string
}

export function cancelImageJob(token: string, jobId: string, signal?: AbortSignal): Promise<CancelImageJobResponse> {
  return request(`/api/images/jobs/${jobId}/cancel`, token, { method: 'POST', signal })
}

export function retryImageJob(token: string, jobId: string): Promise<StartImageJobResponse> {
  return request(`/api/images/jobs/${jobId}/retry`, token, { method: 'POST' })
}

export interface SetImageJobPriorityRequest {
  high_priority?: boolean
  priority?: 'low' | 'normal' | 'high'
}

export function setImageJobPriority(
  token: string,
  jobId: string,
  payload: SetImageJobPriorityRequest,
  signal?: AbortSignal,
): Promise<ImageJobDetails> {
  return request(`/api/images/jobs/${encodeURIComponent(jobId)}/priority`, token, {
    method: 'POST',
    body: JSON.stringify(payload),
    signal,
  })
}

export function listImageJobs(token: string): Promise<ImageJobDetails[]> {
  return request('/api/images/jobs', token)
}

export function getImageJob(token: string, jobId: string): Promise<ImageJobDetails> {
  return request(`/api/images/jobs/${jobId}`, token)
}

export async function deleteImageJob(token: string, jobId: string, signal?: AbortSignal): Promise<void> {
  const res = await fetch(`/api/images/jobs/${encodeURIComponent(jobId)}`, {
    method: 'DELETE',
    signal,
    headers: { Authorization: `Bearer ${token}` },
  })
  if (!res.ok) {
    const body = await res.json().catch(() => ({}))
    throw new Error((body as { error?: string }).error ?? `HTTP ${res.status}`)
  }
}

/** Bust browser cache for thumbnails after delete or storage changes. */
export function withImageCacheRevision(url: string, revision?: number): string {
  if (!revision) return url
  return `${url}${url.includes('?') ? '&' : '?'}v=${revision}`
}

/** URL for full-size JPEG — includes JWT query param (browsers omit Authorization). */
export function imageFileUrl(
  imageId: string,
  token: string | null | undefined,
  revision?: number,
): string {
  const base = `/api/images/files/${encodeURIComponent(imageId)}`
  const withAuth = token ? `${base}?token=${encodeURIComponent(token)}` : base
  return withImageCacheRevision(withAuth, revision)
}

/** URL for stored thumbnail JPEG (sidebar / list previews). */
export function imageThumbnailUrl(
  imageId: string,
  token: string | null | undefined,
  revision?: number,
): string {
  const base = `/api/images/files/${encodeURIComponent(imageId)}/thumbnail`
  const withAuth = token ? `${base}?token=${encodeURIComponent(token)}` : base
  return withImageCacheRevision(withAuth, revision)
}

export function getImageStarred(
  token: string,
  imageId: string,
): Promise<{ starred: boolean }> {
  return request(`/api/images/files/${encodeURIComponent(imageId)}/starred`, token)
}

export function setImageStarred(
  token: string,
  imageId: string,
  starred: boolean,
): Promise<{ starred: boolean }> {
  return request(`/api/images/files/${encodeURIComponent(imageId)}/starred`, token, {
    method: 'PATCH',
    body: JSON.stringify({ starred }),
  })
}

export async function deleteImage(token: string, imageId: string): Promise<void> {
  const res = await fetch(`/api/images/files/${encodeURIComponent(imageId)}`, {
    method: 'DELETE',
    headers: { Authorization: `Bearer ${token}` },
  })
  if (!res.ok) {
    const body = await res.json().catch(() => ({}))
    throw new Error((body as { error?: string }).error ?? `HTTP ${res.status}`)
  }
}

export function listImgGenCapabilities(token: string): Promise<ImgGenCapability[]> {
  return request('/api/images/capabilities', token)
}
