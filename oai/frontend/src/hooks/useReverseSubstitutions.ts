import { useCallback, useEffect, useRef, useState } from 'react'
import { listPromptPlaceholders } from '@/api/promptPlaceholders'
import { getReverseExclusions } from '@/api/userSettings'
import { NO_REVERSE_EXCLUSIONS, reversePromptSubstitutions } from '@/lib/promptPlaceholders'

export type ReverseEffect = 'hit' | 'miss' | null

const EFFECT_MS = 1000

/**
 * Reverses `texts` in one go: both lookups (custom placeholders, user exclusions) are
 * fetched once and are optional — without them builtin categories still work, unfiltered.
 * `count` is the total number of replacements across all texts.
 */
export async function reverseManyTexts(
  token: string,
  texts: readonly string[],
): Promise<{ texts: string[]; count: number }> {
  const [defs, exclusions] = await Promise.all([
    listPromptPlaceholders(token)
      .then(items => Object.fromEntries(items.map(i => [i.name.trim().toLowerCase(), i.variants])))
      .catch((): Record<string, string[]> => ({})),
    getReverseExclusions(token).catch(() => NO_REVERSE_EXCLUSIONS),
  ])
  let count = 0
  const out = texts.map(text => {
    const res = reversePromptSubstitutions(text, defs, exclusions)
    count += res.count
    return res.text
  })
  return { texts: out, count }
}

/** Plays the one-shot hit/miss animation class (`magic-reverse-hit` / `-miss`). */
export function useReverseEffect() {
  const [effect, setEffect] = useState<ReverseEffect>(null)
  const timer = useRef<number | undefined>(undefined)

  useEffect(() => () => window.clearTimeout(timer.current), [])

  const play = useCallback((kind: Exclude<ReverseEffect, null>) => {
    window.clearTimeout(timer.current)
    setEffect(null)
    // One frame with no class so the same animation can replay on a repeat click.
    requestAnimationFrame(() => {
      setEffect(kind)
      timer.current = window.setTimeout(() => setEffect(null), EFFECT_MS)
    })
  }, [])

  const effectClass =
    effect === 'hit' ? 'magic-reverse-hit' : effect === 'miss' ? 'magic-reverse-miss' : ''
  return { play, effect, effectClass }
}

/**
 * "Reverse substitutions" for a prompt field: swaps literal values for the
 * `{placeholder}`s they could have come from. `effectClass` goes on the textarea
 * — a magic sweep when something was replaced, a small nudge when nothing was.
 */
export function useReverseSubstitutions(
  token: string | null,
  value: string,
  onChange: (next: string) => void,
) {
  const { play, effect, effectClass } = useReverseEffect()
  const [busy, setBusy] = useState(false)

  const run = useCallback(async () => {
    if (!token || !value.trim() || busy) return
    setBusy(true)
    const { texts, count } = await reverseManyTexts(token, [value])
    setBusy(false)
    if (count === 0) {
      play('miss')
      return
    }
    onChange(texts[0])
    play('hit')
  }, [token, value, busy, onChange, play])

  return { run, busy, effect, effectClass }
}
