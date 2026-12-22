import { useRef } from 'react'
import { Input } from '../ui/input'
import { Label } from '../ui/label'
import { Button } from '../ui/button'
import type { FishAudioOptions } from '../../api/tts'

export interface FishAudioReference {
  file?: File
  jobId?: string
  text: string
}

const numericOptions = [
  { key: 'max_tokens', label: 'Maximum tokens', min: 1, max: 1024, defaultValue: '1024' },
  { key: 'min_tokens_before_end', label: 'Minimum tokens', min: 0, defaultValue: '0' },
  { key: 'temperature', label: 'Temperature', min: 0, max: 10, step: 'any', defaultValue: '0.8' },
  { key: 'top_p', label: 'Top-p', min: 0, max: 1, step: 'any', defaultValue: '0.8' },
  { key: 'top_k', label: 'Top-k', min: 0, max: 2147483647, defaultValue: '30' },
  { key: 'threads', label: 'CPU threads', min: 0, max: 256, defaultValue: 'Auto' },
  { key: 'codec_context_frames', label: 'Codec context frames', min: 0, max: 1024, defaultValue: 'Auto' },
  { key: 'stream_decode_stride', label: 'Decode stride (frames)', min: 0, max: 1024, defaultValue: 'Auto' },
] as const

const processingOptions = [
  { key: 'trim_silence', label: 'Trim trailing silence' },
  { key: 'normalize', label: 'Peak normalization' },
  { key: 'dynamic_normalize', label: 'Dynamic loudness normalization' },
] as const

export function FishAudioControls({
  options, onOptionsChange, reference, onReferenceChange, agentDefaults = {},
}: {
  /** Defaults the agent advertises (capability details); fall back to the built-in ones. */
  agentDefaults?: Record<string, unknown>
  options: FishAudioOptions
  onOptionsChange: (options: FishAudioOptions) => void
  reference: FishAudioReference | null
  onReferenceChange: (reference: FishAudioReference | null) => void
}) {
  const canStream = !processingOptions.some(({ key }) => options[key])
  const fileInput = useRef<HTMLInputElement>(null)
  return (
    <>
      <details open={reference !== null ? true : undefined} className="space-y-3" data-testid="tts-fish-reference">
        <summary className="cursor-pointer text-sm font-medium">Clone from a reference clip</summary>
        <div className="space-y-3 pt-2">
          <Label htmlFor="tts-reference-audio">Reference audio</Label>
          <Input
            ref={fileInput}
            id="tts-reference-audio"
            type="file"
            accept=".wav,.mp3,audio/wav,audio/mpeg"
            onChange={event => {
              const file = event.target.files?.[0]
              if (file) onReferenceChange({ file, text: reference?.text ?? '' })
            }}
          />
          <p className="text-xs text-muted-foreground">WAV or MP3, up to 16 MiB. Use a recording you have permission to clone.</p>
          {reference && (
            <>
              <div className="flex flex-wrap items-center gap-2 text-sm">
                <span className="break-all">{reference.file?.name ?? 'Clip from the original job'}</span>
                <Button type="button" variant="ghost" size="sm" onClick={() => {
                  if (fileInput.current) fileInput.current.value = ''
                  onReferenceChange(null)
                }}>
                  Remove clip
                </Button>
              </div>
              <Label htmlFor="tts-reference-text">Reference transcript</Label>
              <textarea
                id="tts-reference-text"
                required
                rows={3}
                value={reference.text}
                onChange={event => onReferenceChange({ ...reference, text: event.target.value })}
                className="w-full rounded-md border border-input bg-background px-3 py-2 text-sm"
              />
            </>
          )}
        </div>
      </details>
      <details className="space-y-3" data-testid="tts-fish-options">
        <summary className="cursor-pointer text-sm font-medium">Fish Audio generation settings</summary>
        <div className="grid gap-3 pt-2 sm:grid-cols-2">
          {numericOptions.map(option => (
            <div key={option.key} className="space-y-1.5">
              <Label htmlFor={`tts-fish-${option.key}`}>{option.label}</Label>
              <Input
                id={`tts-fish-${option.key}`}
                type="number"
                min={option.min}
                max={option.key === 'min_tokens_before_end' ? (options.max_tokens ?? 1024) : 'max' in option ? option.max : undefined}
                step={'step' in option ? option.step : 1}
                placeholder={agentDefaults[option.key] != null ? String(agentDefaults[option.key]) : option.defaultValue}
                value={options[option.key] ?? ''}
                onChange={event => {
                  const input = event.target
                  onOptionsChange({ ...options, [option.key]: input.value === '' ? undefined : input.valueAsNumber })
                }}
              />
            </div>
          ))}
        </div>
        <div className="grid gap-2">
          {processingOptions.map(({ key, label }) => (
            <label key={key} className="flex items-center gap-2 text-sm">
              <input
                type="checkbox"
                className="size-4 accent-primary"
                disabled={options.stream_file}
                checked={options[key] ?? false}
                onChange={event => onOptionsChange({ ...options, [key]: event.target.checked })}
              />
              {label}
            </label>
          ))}
          <label className="flex items-center gap-2 text-sm">
            <input
              type="checkbox"
              className="size-4 accent-primary"
              disabled={!canStream}
              checked={options.stream_file ?? false}
              onChange={event => onOptionsChange({ ...options, stream_file: event.target.checked })}
            />
            Decode incrementally to WAV
          </label>
          <p className="text-xs text-muted-foreground">Incremental decoding is available when trimming and normalization are off.</p>
        </div>
      </details>
    </>
  )
}

export function FishAudioJobSettings({ options }: { options: FishAudioOptions }) {
  const fields = [
    ...numericOptions,
    ...processingOptions,
    { key: 'stream_file', label: 'Decode incrementally to WAV' } as const,
  ].filter(({ key }) => options[key] !== undefined)
  if (!fields.length) return null
  return (
    <dl className="grid grid-cols-2 gap-x-4 gap-y-1 text-sm sm:grid-cols-3">
      {fields.map(({ key, label }) => (
        <div key={key}>
          <dt className="text-xs text-muted-foreground">{label}</dt>
          <dd>{typeof options[key] === 'boolean' ? (options[key] ? 'On' : 'Off') : options[key]}</dd>
        </div>
      ))}
    </dl>
  )
}
