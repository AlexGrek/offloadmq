import { useId } from 'react'
import { Button } from '@/components/ui/button'
import type { PromptMixMode, PromptMixPosition } from '@/lib/promptSegments'
import { cn } from '@/lib/utils'

const MIX_POSITIONS = {
  start: 'Start',
  middle: 'Middle',
  end: 'End',
  'first-half': 'First half',
  'second-half': 'Second half',
} satisfies Record<PromptMixPosition, string>

/**
 * Inline sentence-mixing controls shared by PromptActions (directly in Prompt Studio)
 * and PromptEditor. Lets the user pick a target region and either replace matching
 * sentences or interleave sentences from the chosen source prompt.
 */
export function PromptMixBar({
  mixSource,
  mixPosition,
  onPositionChange,
  onApply,
  onChangeSource,
  onCancel,
  disabled = false,
  testIdPrefix,
  selectId,
  className,
}: {
  mixSource: string
  mixPosition: PromptMixPosition
  onPositionChange: (position: PromptMixPosition) => void
  onApply: (mode: PromptMixMode) => void
  onChangeSource?: () => void
  onCancel: () => void
  disabled?: boolean
  testIdPrefix: string
  selectId?: string
  className?: string
}) {
  const generatedId = useId()
  const positionId = selectId ?? generatedId

  return (
    <div
      className={cn(
        'flex flex-wrap items-center gap-x-4 gap-y-2 text-left',
        className,
      )}
      data-testid={`${testIdPrefix}-mix-bar`}
    >
      <p className="line-clamp-2 min-w-0 basis-full wrap-anywhere text-sm text-foreground sm:flex-1 sm:basis-40">
        <span className="font-medium">Mix with </span>
        {mixSource}
      </p>
      <div className="flex flex-wrap items-center gap-2">
        <label htmlFor={positionId} className="text-sm text-foreground">
          Mix position
        </label>
        <select
          id={positionId}
          value={mixPosition}
          onChange={event => onPositionChange(event.target.value as PromptMixPosition)}
          className="h-9 rounded-md border border-input bg-background px-2 text-sm text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
          data-testid={`${testIdPrefix}-mix-position`}
        >
          {Object.entries(MIX_POSITIONS).map(([position, label]) => (
            <option key={position} value={position}>
              {label}
            </option>
          ))}
        </select>
        <Button
          type="button"
          size="sm"
          disabled={disabled}
          onClick={() => onApply('replace')}
          data-testid={`${testIdPrefix}-mix-apply`}
        >
          Replace sentences
        </Button>
        <Button
          type="button"
          variant="outline"
          size="sm"
          disabled={disabled}
          onClick={() => onApply('add')}
          data-testid={`${testIdPrefix}-mix-insert`}
        >
          Add sentences
        </Button>
        {onChangeSource && (
          <Button
            type="button"
            variant="ghost"
            size="sm"
            onClick={onChangeSource}
            data-testid={`${testIdPrefix}-mix-change`}
          >
            Change
          </Button>
        )}
        <Button
          type="button"
          variant="ghost"
          size="sm"
          onClick={onCancel}
          data-testid={`${testIdPrefix}-mix-cancel`}
        >
          Cancel
        </Button>
      </div>
    </div>
  )
}
