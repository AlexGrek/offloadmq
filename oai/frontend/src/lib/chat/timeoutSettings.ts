export type ChatTimeoutSettings = {
  timeoutSecs: number | null
  maxWaitSecs: number | null
  runtimeSecs: number | null
}

const DEFAULT_MAX_WAIT_SECS = 24 * 3600
const DEFAULT_RUNTIME_SECS = 15 * 60

export const DEFAULT_TIMEOUT_SETTINGS: ChatTimeoutSettings = {
  timeoutSecs: DEFAULT_MAX_WAIT_SECS + DEFAULT_RUNTIME_SECS,
  maxWaitSecs: DEFAULT_MAX_WAIT_SECS,
  runtimeSecs: DEFAULT_RUNTIME_SECS,
}

export const STUDIO_TIMEOUT_SETTINGS: ChatTimeoutSettings = {
  timeoutSecs: null,
  maxWaitSecs: null,
  runtimeSecs: null,
}
