import { useCallback, useEffect, useId, useMemo, useRef, useState, type KeyboardEvent, type PointerEvent, type RefObject } from 'react'
import { Brush, Contrast, Eraser, Layers, PaintBucket, Redo2, ScanEye, SquareDashed, Trash2, Undo2 } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { cn } from '@/lib/utils'
import {
  beginStroke, defaultBrushSize, emptyMask, hasPaint, invertMask, makeDab, maskFromRgba, maskStats,
  maxBrushSize, renderMask, strokeTo, unionRect, type InpaintMask, type MaskStats, type MaskView, type Point,
  type Rect, type StrokeState,
} from '@/lib/inpaintMask'

interface Props {
  sourceUrl: string
  width: number
  height: number
  savedMaskUrl?: string
  pixels?: InpaintMask
  onChange: (mask: InpaintMask | null) => void
}

type Tool = 'brush' | 'eraser'
type LoadStatus = 'ready' | 'loading' | 'failed'

/** Undo snapshots are whole masks; cap them so a 4K source can't eat the tab. */
const HISTORY_MAX_ENTRIES = 40
const HISTORY_MAX_BYTES = 256 * 1024 * 1024

const VIEWS: { id: MaskView; label: string; icon: typeof Layers; hint: string }[] = [
  { id: 'overlay', label: 'Overlay', icon: Layers, hint: 'Painted area tinted over the source' },
  { id: 'mask', label: 'Mask', icon: SquareDashed, hint: 'The exact mask sent to the model' },
  { id: 'impact', label: 'Impact', icon: ScanEye, hint: 'Preserved pixels dimmed — only what changes stays bright' },
]

const pct = (v: number) => (v > 0 && v < 0.01 ? '<1' : String(Math.round(v * 100)))

/**
 * Paints the inpainting mask over the source image. The editor owns the mask
 * buffer: `pixels` / `savedMaskUrl` are read once on mount, so the parent
 * remounts it (via `key`) when it restores a different mask from outside.
 */
export function InpaintMaskEditor({ sourceUrl, width, height, savedMaskUrl, pixels, onChange }: Props) {
  const initialPixels = pixels && pixels.width === width && pixels.height === height ? pixels : undefined
  const loadUrl = initialPixels ? undefined : savedMaskUrl
  const [initialMask] = useState<InpaintMask>(() =>
    initialPixels ? { width, height, data: initialPixels.data.slice() } : emptyMask(width, height))

  const canvasRef = useRef<HTMLCanvasElement>(null)
  const cursorRef = useRef<HTMLDivElement>(null)
  const maskRef = useRef<InpaintMask>(initialMask)
  const stroke = useRef<{ id: number; erase: boolean; state: StrokeState } | null>(null)
  const undoStack = useRef<Uint8ClampedArray[]>([])
  const redoStack = useRef<Uint8ClampedArray[]>([])
  const pointer = useRef<{ x: number; y: number; inside: boolean }>({ x: 0, y: 0, inside: false })

  const [tool, setTool] = useState<Tool>('brush')
  const [brushSize, setBrushSize] = useState(() => defaultBrushSize(width, height))
  const [softness, setSoftness] = useState(35)
  const [strength, setStrength] = useState(100)
  const [view, setView] = useState<MaskView>('overlay')
  const [status, setStatus] = useState<LoadStatus>(loadUrl ? 'loading' : 'ready')
  const [stats, setStats] = useState<MaskStats>(() => maskStats(initialMask))
  const [history, setHistory] = useState({ undo: 0, redo: 0 })
  const ids = { size: useId(), softness: useId(), strength: useId() }

  const maxBrush = maxBrushSize(width, height)
  const dab = useMemo(() => makeDab(brushSize, softness / 100, strength / 100), [brushSize, softness, strength])

  const render = useCallback((rect?: Rect | null) => {
    const ctx = canvasRef.current?.getContext('2d')
    if (!ctx) return
    const r = rect ?? { x0: 0, y0: 0, x1: width, y1: height }
    if (r.x1 <= r.x0 || r.y1 <= r.y0) return
    ctx.putImageData(renderMask(maskRef.current, view, r), r.x0, r.y0)
  }, [view, width, height])

  // First paint, and a full redraw whenever the preview mode changes.
  useEffect(() => { render() }, [render])

  // A mask restored from a previous job arrives as an uploaded PNG; its red
  // channel is the mask. Painting stays locked until it has loaded.
  const renderRef = useRef(render)
  useEffect(() => { renderRef.current = render }, [render])
  useEffect(() => {
    if (!loadUrl) return
    const image = new Image()
    image.onload = () => {
      const ctx = document.createElement('canvas').getContext('2d', { willReadFrequently: true })
      if (image.naturalWidth !== width || image.naturalHeight !== height || !ctx) {
        setStatus('failed')
        return
      }
      ctx.canvas.width = width
      ctx.canvas.height = height
      ctx.drawImage(image, 0, 0)
      maskRef.current = maskFromRgba(ctx.getImageData(0, 0, width, height).data, width, height)
      setStats(maskStats(maskRef.current))
      renderRef.current()
      setStatus('ready')
    }
    image.onerror = () => setStatus('failed')
    image.src = loadUrl
    return () => { image.onload = image.onerror = null }
  }, [loadUrl, width, height])

  const syncHistory = () => setHistory({ undo: undoStack.current.length, redo: redoStack.current.length })

  function pushUndo() {
    const stack = undoStack.current
    stack.push(maskRef.current.data.slice())
    const bytes = width * height
    while (stack.length > HISTORY_MAX_ENTRIES || (stack.length > 1 && stack.length * bytes > HISTORY_MAX_BYTES)) stack.shift()
    redoStack.current = []
    syncHistory()
  }

  /** Publishes the current mask: stats + a copy to the parent (null when blank). */
  function publish() {
    const mask = maskRef.current
    setStats(maskStats(mask))
    onChange(hasPaint(mask) ? { width, height, data: mask.data.slice() } : null)
  }

  /** Runs a whole-mask edit (invert, fill, clear) as one undoable step. */
  function applyEdit(edit: (mask: InpaintMask) => void) {
    pushUndo()
    edit(maskRef.current)
    setStatus('ready')
    render()
    publish()
  }

  function restore(from: RefObject<Uint8ClampedArray[]>, to: RefObject<Uint8ClampedArray[]>) {
    const snapshot = from.current.pop()
    if (!snapshot) return
    to.current.push(maskRef.current.data.slice())
    maskRef.current.data.set(snapshot)
    syncHistory()
    render()
    publish()
  }
  const undo = () => restore(undoStack, redoStack)
  const redo = () => restore(redoStack, undoStack)

  // ----- brush cursor -----

  const placeCursor = useCallback(() => {
    const canvas = canvasRef.current
    const cursor = cursorRef.current
    if (!canvas || !cursor) return
    const { x, y, inside } = pointer.current
    const scale = canvas.getBoundingClientRect().width / width
    const diameter = Math.max(4, brushSize * scale)
    cursor.style.display = inside && status === 'ready' ? 'block' : 'none'
    cursor.style.width = cursor.style.height = `${diameter}px`
    cursor.style.transform = `translate(${x - diameter / 2}px, ${y - diameter / 2}px)`
    cursor.style.setProperty('--core', `${Math.max(0, 100 - softness)}%`)
  }, [brushSize, softness, status, width])

  useEffect(() => { placeCursor() }, [placeCursor])

  function trackPointer(event: PointerEvent<HTMLCanvasElement>, inside = true) {
    const rect = event.currentTarget.getBoundingClientRect()
    pointer.current = { x: event.clientX - rect.left, y: event.clientY - rect.top, inside }
    placeCursor()
  }

  function pointAt(event: PointerEvent<HTMLCanvasElement>): Point {
    const rect = event.currentTarget.getBoundingClientRect()
    return {
      x: (event.clientX - rect.left) * width / rect.width,
      y: (event.clientY - rect.top) * height / rect.height,
    }
  }

  // ----- strokes -----

  function onPointerDown(event: PointerEvent<HTMLCanvasElement>) {
    if ((event.button !== 0 && event.button !== 2) || stroke.current || status !== 'ready') return
    event.preventDefault()
    event.currentTarget.focus({ preventScroll: true })
    event.currentTarget.setPointerCapture(event.pointerId)
    // Right button erases without switching tools.
    const erase = tool === 'eraser' || event.button === 2
    pushUndo()
    const { state, rect } = beginStroke(maskRef.current, dab, pointAt(event), erase)
    stroke.current = { id: event.pointerId, erase, state }
    render(rect)
  }

  function onPointerMove(event: PointerEvent<HTMLCanvasElement>) {
    trackPointer(event)
    const active = stroke.current
    if (active?.id !== event.pointerId) return
    const events = event.nativeEvent.getCoalescedEvents?.() ?? []
    const rect = event.currentTarget.getBoundingClientRect()
    const points = events.length > 0
      ? events.map(e => ({ x: (e.clientX - rect.left) * width / rect.width, y: (e.clientY - rect.top) * height / rect.height }))
      : [pointAt(event)]
    let dirty: Rect | null = null
    for (const p of points) {
      dirty = unionRect(dirty, strokeTo(maskRef.current, dab, active.state, p, active.erase))
    }
    if (dirty) render(dirty)
  }

  function finishStroke(event: PointerEvent<HTMLCanvasElement>) {
    if (stroke.current?.id !== event.pointerId) return
    stroke.current = null
    publish()
  }

  // ----- keyboard -----

  function onKeyDown(event: KeyboardEvent<HTMLElement>) {
    if (event.target instanceof HTMLInputElement && event.target.type !== 'range') return
    const mod = event.metaKey || event.ctrlKey
    const key = event.key.toLowerCase()
    let handled = true
    if (mod && key === 'z') {
      if (event.shiftKey) redo()
      else undo()
    } else if (mod && key === 'y') redo()
    else if (mod || event.altKey) handled = false
    else if (key === 'b') setTool('brush')
    else if (key === 'e') setTool('eraser')
    else if (key === 'x') setTool(t => (t === 'brush' ? 'eraser' : 'brush'))
    else if (event.key === '[') setBrushSize(s => Math.max(1, Math.min(s - 1, Math.round(s / 1.15))))
    else if (event.key === ']') setBrushSize(s => Math.min(maxBrush, Math.max(s + 1, Math.round(s * 1.15))))
    else if (event.key === '{') setSoftness(s => Math.max(0, s - 10))
    else if (event.key === '}') setSoftness(s => Math.min(100, s + 10))
    else if (key === 'i') applyEdit(invertMask)
    else if (key === 'v') setView(v => VIEWS[(VIEWS.findIndex(x => x.id === v) + 1) % VIEWS.length].id)
    else handled = false
    if (handled) event.preventDefault()
  }

  const blank = stats.painted === 0
  const locked = status === 'loading'

  return (
    <section className="space-y-3 outline-none" aria-label="Inpainting mask editor" data-testid="imggen-mask-editor"
      onKeyDown={onKeyDown}>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
        <div className="flex rounded-lg bg-muted/50 p-0.5" role="group" aria-label="Tool">
          {([['brush', 'Brush', Brush, 'B'], ['eraser', 'Eraser', Eraser, 'E']] as const).map(([id, label, Icon, key]) => (
            <Button key={id} type="button" size="sm" variant={tool === id ? 'secondary' : 'ghost'} aria-pressed={tool === id}
              title={`${label} (${key}, X swaps)`} data-testid={`imggen-mask-tool-${id}`} onClick={() => setTool(id)}>
              <Icon /> {label}
            </Button>
          ))}
        </div>
        <div className="flex items-center gap-0.5" role="group" aria-label="Mask actions">
          <Button type="button" size="icon-sm" variant="ghost" title="Undo (Ctrl+Z)" aria-label="Undo"
            disabled={history.undo === 0 || locked} onClick={undo} data-testid="imggen-mask-undo"><Undo2 /></Button>
          <Button type="button" size="icon-sm" variant="ghost" title="Redo (Ctrl+Shift+Z)" aria-label="Redo"
            disabled={history.redo === 0 || locked} onClick={redo} data-testid="imggen-mask-redo"><Redo2 /></Button>
          <Button type="button" size="icon-sm" variant="ghost" title="Invert mask (I) — regenerate everything except what you painted"
            aria-label="Invert mask" disabled={locked} onClick={() => applyEdit(invertMask)} data-testid="imggen-mask-invert"><Contrast /></Button>
          <Button type="button" size="icon-sm" variant="ghost" title="Fill — regenerate the whole image" aria-label="Fill mask"
            disabled={locked} onClick={() => applyEdit(m => m.data.fill(255))} data-testid="imggen-mask-fill"><PaintBucket /></Button>
          <Button type="button" size="icon-sm" variant="ghost" title="Clear mask" aria-label="Clear mask"
            disabled={(blank && status !== 'failed') || locked} onClick={() => applyEdit(m => m.data.fill(0))}
            data-testid="imggen-mask-clear"><Trash2 /></Button>
        </div>
        <div className="ml-auto flex rounded-lg bg-muted/50 p-0.5" role="group" aria-label="Preview">
          {VIEWS.map(({ id, label, icon: Icon, hint }) => (
            <Button key={id} type="button" size="sm" variant={view === id ? 'secondary' : 'ghost'} aria-pressed={view === id}
              title={`${hint} (V cycles)`} data-testid={`imggen-mask-view-${id}`} onClick={() => setView(id)}>
              <Icon /> {label}
            </Button>
          ))}
        </div>
      </div>

      <div className="grid gap-x-4 gap-y-2 sm:grid-cols-3">
        <MaskSlider id={ids.size} label="Size" value={brushSize} min={1} max={maxBrush} display={`${brushSize} px`}
          title="Brush diameter in source pixels ([ and ])" testId="imggen-mask-size" onChange={setBrushSize} />
        <MaskSlider id={ids.softness} label="Softness" value={softness} min={0} max={100} display={`${softness}%`}
          title="Edge falloff — soft edges blend the new pixels into the old ({ and })" testId="imggen-mask-softness" onChange={setSoftness} />
        <MaskSlider id={ids.strength} label="Strength" value={strength} min={5} max={100} step={5} display={`${strength}%`}
          title="Peak mask value — below 100% only partly regenerates" testId="imggen-mask-strength" onChange={setStrength} />
      </div>

      {status === 'failed' && (
        <p className="text-sm text-destructive">Couldn’t load the saved mask. Clear it to paint a new one.</p>
      )}

      <div className="relative w-fit max-w-full overflow-hidden rounded-lg bg-muted/50">
        <img src={sourceUrl} width={width} height={height} alt="Source image for inpainting"
          draggable={false} className="block h-auto max-w-full select-none" />
        <canvas
          ref={canvasRef} width={width} height={height} tabIndex={0}
          aria-label="Paint the area to regenerate. Right-drag erases."
          data-testid="imggen-mask-canvas" data-view={view}
          className={cn('absolute inset-0 size-full touch-none outline-none',
            status === 'ready' ? 'cursor-none' : 'cursor-wait')}
          onPointerDown={onPointerDown}
          onPointerMove={onPointerMove}
          onPointerEnter={trackPointer}
          onPointerLeave={event => trackPointer(event, false)}
          onPointerUp={finishStroke}
          onPointerCancel={finishStroke}
          onLostPointerCapture={finishStroke}
          onContextMenu={event => event.preventDefault()}
        />
        <div ref={cursorRef} aria-hidden data-testid="imggen-mask-cursor"
          className="pointer-events-none absolute top-0 left-0 hidden rounded-full border border-white shadow-[0_0_0_1px_rgba(0,0,0,0.6)]"
          style={{
            background: tool === 'eraser'
              ? 'radial-gradient(circle closest-side, rgba(255,255,255,0.3) var(--core, 65%), transparent 100%)'
              : 'radial-gradient(circle closest-side, rgba(255,40,110,0.4) var(--core, 65%), transparent 100%)',
          }}
        />
        {locked && (
          <div className="absolute inset-0 grid place-items-center bg-background/40 text-sm">Loading saved mask…</div>
        )}
      </div>

      <div className="flex flex-wrap items-baseline justify-between gap-x-4 gap-y-1 text-xs text-muted-foreground">
        <p data-testid="imggen-mask-coverage">
          {blank
            ? 'Paint the area to regenerate.'
            : <>Painted {pct(stats.painted)}% · regenerates ≈{pct(stats.impact)}% of the image</>}
        </p>
        <p>
          White regenerates, black keeps, grey blends · {width}×{height} px ·{' '}
          <span title="B brush · E eraser · X swap · [ ] size · { } softness · I invert · V preview · Ctrl+Z undo · right-drag erases">
            shortcuts
          </span>
        </p>
      </div>
    </section>
  )
}

function MaskSlider({ id, label, value, min, max, step = 1, display, title, testId, onChange }: {
  id: string
  label: string
  value: number
  min: number
  max: number
  step?: number
  display: string
  title: string
  testId: string
  onChange: (v: number) => void
}) {
  return (
    <div className="space-y-1" title={title}>
      <div className="flex items-baseline justify-between text-xs">
        <label htmlFor={id} className="font-medium">{label}</label>
        <span className="tabular-nums text-muted-foreground">{display}</span>
      </div>
      <input id={id} type="range" min={min} max={max} step={step} value={Math.min(value, max)} data-testid={testId}
        className="w-full accent-primary" onChange={event => onChange(Number(event.target.value))} />
    </div>
  )
}
