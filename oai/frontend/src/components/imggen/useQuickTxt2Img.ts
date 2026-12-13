import { useCallback, useEffect, useMemo, useState } from 'react'
import { listImgGenCapabilities, startImageJob, type ImageUpscaleParams, type ImgGenCapability } from '../../api/images'
import { listPromptPlaceholders } from '../../api/promptPlaceholders'
import { recordRecentPrompt } from '../../api/prompts'
import { useProgress } from '../../contexts/ProgressContext'
import { isListedCapability } from '../../lib/capability-picker'
import type { CapabilitiesStatus } from '../../lib/capabilitiesStatus'
import { filterCapabilitiesByWorkflow } from '../../lib/imggen'
import { sortCapabilitiesForPicker } from '../../lib/modelAvailability'
import { createPlaceholderUsage, expandPromptPlaceholders } from '../../lib/promptPlaceholders'
import { recordPlaceholdersUsed } from '../../lib/recentPlaceholders'

export const MAX_QUICK_GENERATE = 24
export const GENERATE_COUNT_PRESETS = [1, 2, 3, 4, 5, 8] as const

export function clampGenerateCount(raw: string | number): number {
  const count = typeof raw === 'number' ? raw : parseInt(raw, 10)
  if (!Number.isFinite(count)) return 1
  return Math.min(MAX_QUICK_GENERATE, Math.max(1, Math.trunc(count)))
}

/**
 * Quick txt2img from anywhere (Describe Image result, Prompt Studio): loads the txt2img
 * models while `enabled`, picks the first online one, and starts N independent jobs that
 * show up in Progress — the user stays on the current page. `{placeholders}` are expanded
 * per job like Image Generation does (distinct values across the batch); the raw text is
 * kept as `prompt_template` and recorded in the prompt library.
 */
export function useQuickTxt2Img(token: string, enabled: boolean) {
  const { refreshRunningImageJobs } = useProgress()
  const [allCapabilities, setAllCapabilities] = useState<ImgGenCapability[]>([])
  const [status, setStatus] = useState<CapabilitiesStatus>('loading')
  const [error, setError] = useState<string | null>(null)
  const [capability, setCapability] = useState('')

  const capabilities = useMemo(
    () => sortCapabilitiesForPicker(filterCapabilitiesByWorkflow(allCapabilities, 'txt2img')),
    [allCapabilities],
  )

  const onLoaded = useCallback((listed: ImgGenCapability[]) => {
    const eligible = filterCapabilitiesByWorkflow(listed, 'txt2img')
    setAllCapabilities(listed)
    setCapability(prev =>
      eligible.some(cap => cap.base === prev)
        ? prev
        : eligible.find(cap => cap.online)?.base ?? eligible[0]?.base ?? '',
    )
    setStatus('ready')
  }, [])

  const onError = useCallback((e: unknown) => {
    setError(e instanceof Error ? e.message : 'Failed to load models')
    setStatus('error')
  }, [])

  useEffect(() => {
    if (!enabled) return
    let current = true
    void listImgGenCapabilities(token)
      .then(listed => { if (current) onLoaded(listed) })
      .catch(e => { if (current) onError(e) })
    return () => { current = false }
  }, [enabled, token, onLoaded, onError])

  const refresh = useCallback(() => {
    setStatus('loading')
    setError(null)
    void listImgGenCapabilities(token).then(onLoaded).catch(onError)
  }, [token, onLoaded, onError])

  const ready = status === 'ready' && isListedCapability(capability, capabilities)

  /**
   * Starts `count` txt2img jobs for each prompt (in order); throws on the first failed
   * submit. One placeholder-usage map spans the whole batch, so `{color}` etc. never repeat
   * across prompts. Returns started job ids.
   */
  const generateMany = useCallback(
    async ({ prompts, width, height, count, upscale }: {
      prompts: readonly string[]
      width: number
      height: number
      count: number
      upscale?: ImageUpscaleParams
    }) => {
      const texts = prompts.map(p => p.trim()).filter(Boolean)
      const customDefs = await customPlaceholderDefs(token)
      const usage = createPlaceholderUsage()
      const ids: string[] = []
      try {
        for (const text of texts) {
          for (let index = 0; index < clampGenerateCount(count); index += 1) {
            const started = await startImageJob(token, {
              capability,
              prompt: expandPromptPlaceholders(text, usage, customDefs).trim(),
              prompt_template: text,
              width,
              height,
              workflow: 'txt2img',
              override_negative: false,
              upscale,
            })
            ids.push(started.job_id)
          }
          recordPlaceholdersUsed(text)
          void recordRecentPrompt(token, 'imggen-prompt', text).catch(() => {})
        }
      } finally {
        if (ids.length > 0) void refreshRunningImageJobs()
      }
      return ids
    },
    [token, capability, refreshRunningImageJobs],
  )

  /** Starts `count` txt2img jobs from one prompt; throws on the first failed submit. */
  const generate = useCallback(
    (args: { prompt: string; width: number; height: number; count: number; upscale?: ImageUpscaleParams }) =>
      generateMany({ ...args, prompts: [args.prompt] }),
    [generateMany],
  )

  return { capabilities, status, error, capability, setCapability, refresh, ready, generate, generateMany }
}

/** The user's own `{name}` placeholders; optional — built-in ones work without them. */
async function customPlaceholderDefs(token: string): Promise<Record<string, string[]>> {
  try {
    const items = await listPromptPlaceholders(token)
    return Object.fromEntries(items.map(i => [i.name.trim().toLowerCase(), i.variants]))
  } catch {
    return {}
  }
}
