import { useRef, useState } from 'react'
import { Loader2, Minus, Plus, RefreshCw, X } from 'lucide-react'
import { ImageSizePicker } from '@/components/ImageSizePicker'
import { reverseManyTexts, useReverseEffect } from '@/hooks/useReverseSubstitutions'
import { useResetOnChange } from '@/hooks/useResetOnChange'
import { rememberedImageSize } from '@/lib/imageSizes'
import { cn } from '@/lib/utils'
import type { DescribeJob } from '../../api/describe'
import { MODE_DEFAULTS } from '../../lib/imggen'
import { capabilityBaseLabel } from '../../lib/modelAvailability'
import { JobErrorBanner } from '../JobErrorBanner'
import { ReverseSubstitutionsButton } from '../imggen/ReverseSubstitutionsButton'
import {
  clampGenerateCount,
  GENERATE_COUNT_PRESETS,
  MAX_QUICK_GENERATE,
  useQuickTxt2Img,
} from '../imggen/useQuickTxt2Img'
import { Button } from '../ui/button'
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '../ui/dialog'
import { Input } from '../ui/input'
import { Label } from '../ui/label'

const TID = 'describe-batch'
const tid = (suffix: string) => `${TID}-${suffix}`

/** How many recent results can be pulled in at once. */
const MIN_LAST_N = 1
const MAX_LAST_N = 50
const DEFAULT_LAST_N = 5

function clampLastN(raw: string | number): number {
  const n = typeof raw === 'number' ? raw : parseInt(raw, 10)
  if (!Number.isFinite(n)) return MIN_LAST_N
  return Math.min(MAX_LAST_N, Math.max(MIN_LAST_N, Math.trunc(n)))
}
/** Upper bound on prompts × images, so one click cannot flood the queue. */
const MAX_BATCH_RUNS = 48

type Card = { id: string; text: string }

/** The newest `n` describe results (the list is newest first), as editable cards. */
function seedCards(jobs: readonly DescribeJob[], n: number): Card[] {
  return jobs
    .filter(job => Boolean(job.result?.trim()))
    .slice(0, n)
    .map(job => ({ id: job.job_id, text: job.result ?? '' }))
}

type DescribeBatchGenerateDialogProps = {
  open: boolean
  onOpenChange: (open: boolean) => void
  /** Describe history, newest first. */
  jobs: readonly DescribeJob[]
  token: string
}

/**
 * "Generate last N prompts": the Quick generate dialog for several recent Describe
 * results at once. Each result is a card (editable, removable with ✕); model, size and
 * images-per-prompt apply to all of them, and the ✨ button reverses substitutions in
 * every card. Starts independent txt2img jobs — the user stays on the page.
 */
export function DescribeBatchGenerateDialog({
  open,
  onOpenChange,
  jobs,
  token,
}: DescribeBatchGenerateDialogProps) {
  const models = useQuickTxt2Img(token, open)
  const {
    capabilities,
    status: capabilitiesStatus,
    error: capabilitiesError,
    capability,
    setCapability,
    refresh: refreshCapabilities,
  } = models
  const contentRef = useRef<HTMLDivElement>(null)
  const [lastNInput, setLastNInput] = useState(String(DEFAULT_LAST_N))
  const lastN = clampLastN(lastNInput)
  const [cards, setCards] = useState<Card[]>([])
  const [size, setSize] = useState<readonly [number, number]>(() =>
    rememberedImageSize([MODE_DEFAULTS.txt2img.width, MODE_DEFAULTS.txt2img.height]),
  )
  const [countInput, setCountInput] = useState('1')
  const [submitting, setSubmitting] = useState(false)
  const [reversing, setReversing] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const reverseEffect = useReverseEffect()

  // Reseed on open and whenever N changes; history refreshes while open do not reshuffle
  // the cards (the user may be mid-edit, and removed cards must stay removed).
  useResetOnChange(open ? lastN : null, key => {
    if (key == null) return
    setCards(seedCards(jobs, key))
    setSize(rememberedImageSize())
  })

  const filled = cards.filter(card => card.text.trim())
  const perPrompt = clampGenerateCount(countInput)
  const totalRuns = filled.length * perPrompt
  const overLimit = totalRuns > MAX_BATCH_RUNS
  const available = jobs.filter(job => job.result?.trim()).length

  const canGenerate =
    models.ready &&
    filled.length > 0 &&
    !overLimit &&
    size.every(n => Number.isInteger(n) && n > 0 && n <= 8192) &&
    !submitting

  function setCardText(id: string, text: string) {
    setCards(prev => prev.map(card => (card.id === id ? { ...card, text } : card)))
  }

  function removeCard(id: string) {
    setCards(prev => prev.filter(card => card.id !== id))
  }

  async function onReverseAll() {
    if (reversing || filled.length === 0) return
    setReversing(true)
    try {
      const { texts, count } = await reverseManyTexts(token, cards.map(card => card.text))
      if (count === 0) {
        reverseEffect.play('miss')
        return
      }
      setCards(prev => prev.map((card, i) => ({ ...card, text: texts[i] ?? card.text })))
      reverseEffect.play('hit')
    } finally {
      setReversing(false)
    }
  }

  async function onGenerate() {
    if (!canGenerate) return
    setSubmitting(true)
    setError(null)
    try {
      await models.generateMany({
        prompts: filled.map(card => card.text),
        width: size[0],
        height: size[1],
        count: perPrompt,
      })
      onOpenChange(false)
    } catch (e) {
      setError(e instanceof Error ? e.message : 'Could not start image generation')
    } finally {
      setSubmitting(false)
    }
  }

  function handleOpenChange(next: boolean) {
    if (submitting && !next) return
    onOpenChange(next)
  }

  return (
    <Dialog open={open} onOpenChange={handleOpenChange}>
      <DialogContent
        ref={contentRef}
        tabIndex={-1}
        className="sm:max-w-2xl"
        data-testid={tid('dialog')}
        onOpenAutoFocus={event => {
          // Keep focus on the dialog, not the first prompt card.
          event.preventDefault()
          contentRef.current?.focus({ preventScroll: true })
        }}
      >
        <DialogHeader>
          <DialogTitle>Generate last {lastN} prompts</DialogTitle>
          <DialogDescription>
            Turn your latest descriptions into new images. Remove the ones you do not want.
          </DialogDescription>
        </DialogHeader>
        <DialogBody className="space-y-4">
          <div className="space-y-1.5">
            <Label htmlFor={tid('n')}>How many recent prompts</Label>
            <div className="flex items-center gap-1.5" data-testid={tid('n-stepper')}>
              <Button
                type="button"
                variant="outline"
                size="icon"
                className="size-11 shrink-0"
                onClick={() => setLastNInput(String(clampLastN(lastN - 1)))}
                disabled={lastN <= MIN_LAST_N}
                aria-label="Fewer recent prompts"
                data-testid={tid('n-minus')}
              >
                <Minus className="size-4" />
              </Button>
              <Input
                id={tid('n')}
                type="number"
                inputMode="numeric"
                min={MIN_LAST_N}
                max={MAX_LAST_N}
                value={lastNInput}
                onChange={e => setLastNInput(e.target.value)}
                onBlur={() => setLastNInput(String(lastN))}
                aria-label="Number of recent prompts"
                className="min-h-11 text-center font-mono tabular-nums"
                data-testid={tid('n')}
              />
              <Button
                type="button"
                variant="outline"
                size="icon"
                className="size-11 shrink-0"
                onClick={() => setLastNInput(String(clampLastN(lastN + 1)))}
                disabled={lastN >= MAX_LAST_N}
                aria-label="More recent prompts"
                data-testid={tid('n-plus')}
              >
                <Plus className="size-4" />
              </Button>
            </div>
          </div>

          <div className="space-y-1.5">
            <div className="flex items-center gap-0.5">
              <Label>
                Prompts ({cards.length}
                {available < lastN ? `, only ${available} available` : ''})
              </Label>
              <ReverseSubstitutionsButton
                onClick={() => void onReverseAll()}
                disabled={filled.length === 0}
                busy={reversing}
                data-testid={tid('reverse-substitutions')}
              />
            </div>
            {cards.length === 0 ? (
              <p
                className="rounded-md bg-muted/40 px-3 py-4 text-sm text-muted-foreground"
                data-testid={tid('empty')}
              >
                {available === 0
                  ? 'No finished descriptions yet.'
                  : 'All prompts removed. Pick a number above to load them again.'}
              </p>
            ) : (
              <ul
                className={cn('space-y-2', reverseEffect.effectClass)}
                data-testid={tid('cards')}
              >
                {cards.map((card, index) => (
                  <li
                    key={card.id}
                    className="relative rounded-lg bg-muted/40 p-2 pr-10"
                    data-testid={tid(`card-${card.id}`)}
                  >
                    <textarea
                      value={card.text}
                      onChange={event => setCardText(card.id, event.target.value)}
                      rows={3}
                      aria-label={`Prompt ${index + 1}`}
                      className="max-h-48 min-h-16 w-full resize-y rounded-md border border-input bg-background px-3 py-2 text-sm text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring"
                      data-testid={tid(`card-text-${card.id}`)}
                    />
                    <Button
                      type="button"
                      variant="ghost"
                      size="icon-sm"
                      onClick={() => removeCard(card.id)}
                      disabled={submitting}
                      title="Remove this prompt"
                      aria-label="Remove prompt"
                      className="absolute right-1.5 top-1.5 text-muted-foreground hover:text-destructive"
                      data-testid={tid(`card-remove-${card.id}`)}
                    >
                      <X className="size-4" />
                    </Button>
                  </li>
                ))}
              </ul>
            )}
          </div>

          <div className="space-y-1.5">
            <Label htmlFor={tid('model')}>Model</Label>
            <div className="flex gap-2">
              <select
                id={tid('model')}
                value={capability}
                onChange={e => setCapability(e.target.value)}
                disabled={capabilitiesStatus !== 'ready' || capabilities.length === 0}
                className="min-h-11 min-w-0 flex-1 rounded-md border border-input bg-background px-3 text-sm text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-60"
                data-testid={tid('model')}
              >
                {capabilities.length === 0 && (
                  <option value="">
                    {capabilitiesStatus === 'loading' ? 'Loading models…' : 'No models'}
                  </option>
                )}
                {capabilities.map(cap => (
                  <option key={cap.raw} value={cap.base}>
                    {capabilityBaseLabel(cap.base)}{cap.online ? '' : ' (offline)'}
                  </option>
                ))}
              </select>
              <Button
                type="button"
                variant="outline"
                size="icon"
                onClick={refreshCapabilities}
                disabled={capabilitiesStatus === 'loading'}
                title="Refresh models"
                aria-label="Refresh models"
              >
                <RefreshCw className="size-4" />
              </Button>
            </div>
            {capabilitiesStatus === 'error' && capabilitiesError && (
              <JobErrorBanner message={capabilitiesError} testId={tid('model-error')} />
            )}
            {capabilitiesStatus === 'ready' && capabilities.length === 0 && (
              <p className="text-xs text-muted-foreground">
                No text-to-image models found. Start an imggen agent or check the OffloadMQ connection in Settings.
              </p>
            )}
          </div>

          <div className="space-y-1.5">
            <Label>Size</Label>
            <ImageSizePicker
              width={size[0]}
              height={size[1]}
              testIdPrefix={TID}
              presetId={(w, h) => tid(`size-${w}x${h}`)}
              onChange={setSize}
              onWidthChange={v => setSize([Number(v), size[1]])}
              onHeightChange={v => setSize([size[0], Number(v)])}
            />
          </div>

          <div className="space-y-1.5">
            <Label htmlFor={tid('count')}>Images per prompt</Label>
            <div
              className="flex flex-wrap gap-1.5"
              role="group"
              aria-label="Images per prompt presets"
              data-testid={tid('count-presets')}
            >
              {GENERATE_COUNT_PRESETS.map(preset => {
                const active = countInput.trim() !== '' && Number(countInput) === preset
                return (
                  <Button
                    key={preset}
                    type="button"
                    variant={active ? 'default' : 'outline'}
                    size="sm"
                    onClick={() => setCountInput(String(preset))}
                    aria-pressed={active}
                    className="min-w-10 flex-1 font-mono tabular-nums"
                    data-testid={tid(`count-preset-${preset}`)}
                  >
                    {preset}
                  </Button>
                )
              })}
            </div>
            <Input
              id={tid('count')}
              type="number"
              inputMode="numeric"
              min={1}
              max={MAX_QUICK_GENERATE}
              value={countInput}
              onChange={e => setCountInput(e.target.value)}
              onBlur={() => setCountInput(String(clampGenerateCount(countInput)))}
              className="min-h-11 font-mono tabular-nums"
              data-testid={tid('count')}
            />
            <p
              className={cn('text-xs', overLimit ? 'text-destructive' : 'text-muted-foreground')}
              data-testid={tid('total')}
            >
              {overLimit
                ? `${totalRuns} runs is too many — at most ${MAX_BATCH_RUNS} at once. Remove prompts or lower the count.`
                : `${totalRuns} separate ${totalRuns === 1 ? 'run' : 'runs'} will appear in Progress.`}
            </p>
          </div>
          {error && <JobErrorBanner message={error} testId={tid('error')} />}
        </DialogBody>
        <DialogFooter>
          <Button
            type="button"
            variant="outline"
            onClick={() => handleOpenChange(false)}
            disabled={submitting}
            className="min-h-11 w-full sm:w-auto"
          >
            Cancel
          </Button>
          <Button
            type="button"
            onClick={() => void onGenerate()}
            disabled={!canGenerate}
            className="min-h-11 w-full sm:w-auto"
            data-testid={tid('submit')}
          >
            {submitting && <Loader2 className="size-4 animate-spin" />}
            {submitting
              ? 'Starting…'
              : `Generate ${totalRuns} ${totalRuns === 1 ? 'image' : 'images'} from ${filled.length} ${filled.length === 1 ? 'prompt' : 'prompts'}`}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
