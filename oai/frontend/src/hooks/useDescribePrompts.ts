import { useEffect, useMemo, useRef, useState } from 'react'
import { listDescribeJobs, type DescribeJob } from '@/api/describe'

export interface DescribePromptItem {
  jobId: string
  content: string
  inputImageId: string | null
  timestamp: string
}

type Options = {
  token: string | null
  query: string
  enabled: boolean
  /** Incremented by the caller (e.g. on drawer open) to refresh completed jobs. */
  refreshKey?: number
}

/**
 * Completed Describe Image results for reuse as prompts in Prompt Studio.
 * Fetches only when `enabled` is true (e.g. while the Describe image tab is open),
 * filters out incomplete/empty jobs, and applies case-insensitive substring search.
 */
export function useDescribePrompts({ token, query, enabled, refreshKey = 0 }: Options) {
  const [jobs, setJobs] = useState<DescribeJob[]>([])
  const [error, setError] = useState<string | null>(null)
  const [loadedKey, setLoadedKey] = useState<string | null>(null)
  const generation = useRef(0)

  const key = `${token ?? ''}\u0000${refreshKey}`

  useEffect(() => {
    if (!enabled || !token) return
    const gen = ++generation.current
    listDescribeJobs(token)
      .then(list => {
        if (gen !== generation.current) return
        setJobs(list)
        setError(null)
        setLoadedKey(key)
      })
      .catch(e => {
        if (gen !== generation.current) return
        setError(e instanceof Error ? e.message : 'Failed to load image descriptions')
        setLoadedKey(key)
      })
  }, [enabled, token, key])

  const loading = enabled && Boolean(token) && loadedKey !== key

  const items = useMemo<DescribePromptItem[]>(() => {
    const q = query.trim().toLowerCase()
    const out: DescribePromptItem[] = []
    for (const job of jobs) {
      if (job.status !== 'completed') continue
      const content = job.result?.trim()
      if (!content) continue
      if (q && !content.toLowerCase().includes(q)) continue
      out.push({
        jobId: job.job_id,
        content,
        inputImageId: job.input_image_id,
        timestamp: job.updated_at || job.created_at,
      })
    }
    return out
  }, [jobs, query])

  return { items, loading, error }
}
