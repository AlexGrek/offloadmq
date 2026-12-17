import { apiRequest as request } from './http'

export interface TtsCapability {
  base: string
  voices: string[]
  raw: string
  online: boolean
  last_available_at: string
}

export const FISH_AUDIO_CAPABILITY = 'tts.fishaudios2'

export interface FishAudioOptions {
  max_tokens?: number
  min_tokens_before_end?: number
  temperature?: number
  top_p?: number
  top_k?: number
  threads?: number
  codec_context_frames?: number
  stream_decode_stride?: number
  stream_file?: boolean
  trim_silence?: boolean
  normalize?: boolean
  dynamic_normalize?: boolean
}

export interface TtsJob {
  job_id: string
  status: string
  text: string
  capability: string
  voice: string
  model: string
  fishaudios2?: FishAudioOptions | null
  reference_text?: string | null
  audio_content_type: string | null
  audio_size_bytes: number | null
  stage: string | null
  error: string | null
  offload_cap: string | null
  offload_task_id: string | null
  created_at: string
  updated_at: string
}

export interface StartTtsJobRequest {
  capability: string
  voice: string
  text: string
  fishaudios2?: FishAudioOptions
  reference_text?: string
  reference_job_id?: string
}

export interface StartTtsJobResponse {
  job_id: string
  status: string
}

export interface CancelTtsJobResponse {
  job_id: string
  status: string
  message: string
}

export function listTtsCapabilities(token: string): Promise<{ capabilities: TtsCapability[] }> {
  return request('/api/tts/capabilities', token)
}

export function startTtsJob(
  token: string,
  payload: StartTtsJobRequest,
  reference?: File,
): Promise<StartTtsJobResponse> {
  if (reference) {
    const body = new FormData()
    body.set('request', JSON.stringify(payload))
    body.set('reference_audio', reference)
    return request('/api/tts/jobs', token, { method: 'POST', body })
  }
  return request('/api/tts/jobs', token, {
    method: 'POST',
    body: JSON.stringify(payload),
  })
}

export function listTtsJobs(token: string): Promise<TtsJob[]> {
  return request('/api/tts/jobs', token)
}

export function getTtsJob(token: string, jobId: string): Promise<TtsJob> {
  return request(`/api/tts/jobs/${encodeURIComponent(jobId)}`, token)
}

export function pollTtsJob(token: string, jobId: string): Promise<TtsJob> {
  return request(`/api/tts/jobs/${encodeURIComponent(jobId)}/poll`, token, {
    method: 'POST',
  })
}

export function cancelTtsJob(token: string, jobId: string): Promise<CancelTtsJobResponse> {
  return request(`/api/tts/jobs/${encodeURIComponent(jobId)}/cancel`, token, {
    method: 'POST',
  })
}

export function retryTtsJob(token: string, jobId: string): Promise<StartTtsJobResponse> {
  return request(`/api/tts/jobs/${encodeURIComponent(jobId)}/retry`, token, {
    method: 'POST',
  })
}

export function deleteTtsJob(token: string, jobId: string): Promise<void> {
  return request(`/api/tts/jobs/${encodeURIComponent(jobId)}`, token, {
    method: 'DELETE',
  })
}

/** URL for the synthesized audio blob — JWT travels in `?token=` (browsers omit Authorization on <audio>). */
export function ttsAudioUrl(jobId: string, token: string | null | undefined): string {
  const base = `/api/tts/jobs/${encodeURIComponent(jobId)}/audio`
  return token ? `${base}?token=${encodeURIComponent(token)}` : base
}
