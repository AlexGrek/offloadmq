import { useState } from 'react'
import { Check, Copy, Highlighter, ImagePlus, RotateCcw, Shuffle, Sparkles, Undo2, Zap } from 'lucide-react'
import { SavedPromptsDrawer } from '@/components/prompts/SavedPromptsDrawer'
import { useResetOnChange } from '@/hooks/useResetOnChange'
import { useReverseSubstitutions } from '@/hooks/useReverseSubstitutions'
import { mixPromptSentences, type PromptMixMode, type PromptMixPosition } from '@/lib/promptSegments'
import { IMGGEN_PROMPT_BUCKET } from '@/lib/promptStudio'
import { cn } from '@/lib/utils'
import { QuickGenerateDialog } from '../imggen/QuickGenerateDialog'
import { PromptEditor } from './PromptEditor'
import { PromptMixBar } from './PromptMixBar'

type MixSnapshot = {
  prompt: string | null
  reversed: string | null
}

/**
 * The actions every Prompt Studio prompt gets:
 * **Generate** (quick txt2img dialog), **Edit** (smart prompt editor),
 * **Mix** (inline sentence mixing from Starred / Recent / Describe image) and
 * **Use** (open Image Generation with the prompt).
 */
export function PromptActions({
  token,
  prompt: sourcePrompt,
  allowReverse = false,
  onUse,
  onApply,
  applyLabel,
  testIdPrefix = 'prompt-studio',
  tone = 'default',
  className,
}: {
  token: string
  prompt: string
  /** Adds the magic "reverse substitutions" toggle: shows the prompt with values like "red"
   *  turned into `{color}`, and Generate / Edit / Mix / Use then act on that version. */
  allowReverse?: boolean
  onUse: (prompt: string) => void
  /** When set, the editor offers an Apply button and inline Mix writes the result straight back. */
  onApply?: (prompt: string) => void
  applyLabel?: string
  testIdPrefix?: string
  /** `muted` keeps the row quiet (under user messages); `default` is the studio blue. */
  tone?: 'default' | 'muted'
  className?: string
}) {
  const [generateOpen, setGenerateOpen] = useState(false)
  const [editorOpen, setEditorOpen] = useState(false)
  const [mixLibraryOpen, setMixLibraryOpen] = useState(false)
  const [mixSource, setMixSource] = useState('')
  const [mixPosition, setMixPosition] = useState<PromptMixPosition>('middle')
  const [mixed, setMixed] = useState<string | null>(null)
  const [mixPast, setMixPast] = useState<MixSnapshot[]>([])
  const [expectedApplied, setExpectedApplied] = useState<string | null>(null)
  const [copiedMixed, setCopiedMixed] = useState(false)
  const [reversed, setReversed] = useState<string | null>(null)

  const baseForReverse = mixed ?? sourcePrompt
  const reverse = useReverseSubstitutions(token, baseForReverse, setReversed)

  useResetOnChange(sourcePrompt, nextSource => {
    setReversed(null)
    setMixed(null)
    if (expectedApplied !== null && nextSource === expectedApplied) {
      setExpectedApplied(null)
      return
    }
    setExpectedApplied(null)
    setMixPast([])
    setMixSource('')
  })

  const prompt = reversed ?? mixed ?? sourcePrompt
  const disabled = !prompt.trim()
  const buttonClass = cn(
    'flex items-center gap-1.5 text-xs font-medium transition-colors disabled:pointer-events-none disabled:opacity-40',
    tone === 'muted'
      ? 'text-muted-foreground hover:text-blue-600 dark:hover:text-blue-400'
      : 'text-blue-600 hover:text-blue-700 dark:text-blue-400 dark:hover:text-blue-300',
  )

  function applyMix(mode: PromptMixMode) {
    if (disabled || !mixSource) return
    const next = mixPromptSentences(prompt, mixSource, mixPosition, mode).trim()
    setMixSource('')
    if (!next || next === prompt.trim()) return
    if (onApply) {
      setMixPast(prev => [...prev, { prompt: sourcePrompt, reversed: null }])
      setExpectedApplied(next)
      onApply(next)
      return
    }
    setMixPast(prev => [...prev, { prompt: mixed, reversed }])
    setMixed(next)
    setReversed(null)
  }

  function undoMix() {
    if (mixPast.length === 0) return
    const prev = mixPast[mixPast.length - 1]
    setMixPast(p => p.slice(0, -1))
    if (onApply) {
      const target = prev.prompt ?? ''
      setExpectedApplied(target)
      onApply(target)
      return
    }
    setMixed(prev.prompt)
    setReversed(prev.reversed)
  }

  function resetMix() {
    setMixed(null)
    setReversed(null)
    setMixPast([])
  }

  function copyMixed() {
    if (!mixed) return
    void navigator.clipboard.writeText(mixed).then(() => {
      setCopiedMixed(true)
      window.setTimeout(() => setCopiedMixed(false), 1500)
    })
  }

  return (
    <div className={cn('flex flex-wrap items-center gap-x-3 gap-y-1', className)}>
      <button
        type="button"
        onClick={() => setGenerateOpen(true)}
        disabled={disabled}
        className={buttonClass}
        title="Generate an image from this prompt"
        data-testid={`${testIdPrefix}-generate`}
      >
        <Zap className="size-3" />
        Generate
      </button>
      <button
        type="button"
        onClick={() => setEditorOpen(true)}
        disabled={disabled}
        className={buttonClass}
        title="Open in the prompt editor"
        data-testid={`${testIdPrefix}-edit`}
      >
        <Highlighter className="size-3" />
        Edit
      </button>
      <button
        type="button"
        onClick={() => setMixLibraryOpen(true)}
        disabled={disabled}
        className={buttonClass}
        title={mixSource ? 'Change prompt to mix with' : 'Mix sentences from another prompt'}
        data-testid={`${testIdPrefix}-mix`}
      >
        <Shuffle className="size-3" />
        Mix
      </button>
      <button
        type="button"
        onClick={() => onUse(prompt)}
        disabled={disabled}
        className={buttonClass}
        title="Open Image Generation with this prompt"
        data-testid={`${testIdPrefix}-use-as-prompt`}
      >
        <ImagePlus className="size-3" />
        Use
      </button>
      {onApply && mixPast.length > 0 && (
        <button
          type="button"
          onClick={undoMix}
          className="flex items-center gap-1 text-xs text-muted-foreground transition-colors hover:text-foreground"
          title="Undo last prompt mix"
          data-testid={`${testIdPrefix}-mix-undo`}
        >
          <Undo2 className="size-3" />
          Undo mix
        </button>
      )}
      {allowReverse && (
        <button
          type="button"
          onClick={() => (reversed === null ? void reverse.run() : setReversed(null))}
          disabled={!baseForReverse.trim() || reverse.busy}
          aria-pressed={reversed !== null}
          aria-label={reversed === null ? 'Reverse substitutions' : 'Undo reverse substitutions'}
          title={
            reversed === null
              ? 'Magic: turn values like “red” into placeholders like {color}'
              : 'Back to the original prompt'
          }
          data-testid={`${testIdPrefix}-reverse-substitutions`}
          className={cn(
            'flex items-center text-violet-500 transition-colors hover:text-violet-400 disabled:pointer-events-none disabled:opacity-40 dark:text-violet-400',
            reverse.effect === 'miss' && reverse.effectClass,
          )}
        >
          <Sparkles className={cn('size-3.5', reverse.busy && 'animate-pulse', reversed !== null && 'fill-current')} />
        </button>
      )}

      {mixSource && (
        <PromptMixBar
          mixSource={mixSource}
          mixPosition={mixPosition}
          onPositionChange={setMixPosition}
          onApply={applyMix}
          onChangeSource={() => setMixLibraryOpen(true)}
          onCancel={() => setMixSource('')}
          disabled={disabled}
          testIdPrefix={testIdPrefix}
          className="mt-1 w-full basis-full rounded-lg border border-border/70 bg-muted/40 px-3 py-2.5"
        />
      )}

      {!onApply && mixed !== null && reversed === null && (
        <div
          className="mt-1 w-full basis-full rounded-md bg-blue-500/10 px-2.5 py-2 text-left text-xs leading-relaxed text-foreground"
          data-testid={`${testIdPrefix}-mixed-prompt`}
        >
          <div className="mb-1 flex flex-wrap items-center justify-between gap-2 text-[11px] text-muted-foreground">
            <span className="font-medium text-blue-700 dark:text-blue-300">Mixed prompt</span>
            <div className="flex items-center gap-2">
              <button
                type="button"
                onClick={undoMix}
                className="inline-flex items-center gap-1 transition-colors hover:text-foreground"
                data-testid={`${testIdPrefix}-mix-undo`}
              >
                <Undo2 className="size-3" />
                Undo
              </button>
              {mixPast.length > 1 && (
                <button
                  type="button"
                  onClick={resetMix}
                  className="inline-flex items-center gap-1 transition-colors hover:text-foreground"
                  data-testid={`${testIdPrefix}-mix-reset`}
                >
                  <RotateCcw className="size-3" />
                  Reset
                </button>
              )}
              <button
                type="button"
                onClick={copyMixed}
                className="inline-flex items-center gap-1 transition-colors hover:text-foreground"
                data-testid={`${testIdPrefix}-mix-copy`}
              >
                {copiedMixed ? <Check className="size-3" /> : <Copy className="size-3" />}
                {copiedMixed ? 'Copied' : 'Copy'}
              </button>
            </div>
          </div>
          <p className="whitespace-pre-wrap break-words">{mixed}</p>
        </div>
      )}

      {reversed !== null && (
        <p
          className={cn(
            'basis-full rounded-md bg-violet-500/10 px-2 py-1.5 text-left text-xs leading-relaxed text-foreground',
            reverse.effect === 'hit' && reverse.effectClass,
          )}
          data-testid={`${testIdPrefix}-reversed-prompt`}
        >
          {reversed}
        </p>
      )}

      {mixLibraryOpen && (
        <SavedPromptsDrawer
          open={mixLibraryOpen}
          onOpenChange={setMixLibraryOpen}
          bucket={IMGGEN_PROMPT_BUCKET}
          token={token}
          value={prompt}
          onPick={content => setMixSource(content.trim())}
          initialKind="starred"
          previews
          includeDescribe
        />
      )}
      {generateOpen && (
        <QuickGenerateDialog
          open={generateOpen}
          onOpenChange={setGenerateOpen}
          prompt={prompt}
          token={token}
          description="Start a text-to-image job with this prompt."
          testIdPrefix={`${testIdPrefix}-generate`}
        />
      )}
      {editorOpen && (
        <PromptEditor
          open={editorOpen}
          onOpenChange={setEditorOpen}
          token={token}
          prompt={prompt}
          onUse={edited => {
            setEditorOpen(false)
            onUse(edited)
          }}
          onApply={onApply}
          applyLabel={applyLabel}
        />
      )}
    </div>
  )
}
