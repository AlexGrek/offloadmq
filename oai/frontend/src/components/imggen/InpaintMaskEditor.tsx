import { useEffect, useId, useRef, useState, type PointerEvent } from 'react'
import { Button } from '@/components/ui/button'

type Point = { x: number; y: number }

interface Props {
  sourceUrl: string
  width: number
  height: number
  savedMaskUrl?: string
  pixels?: ImageData
  onChange: (pixels: ImageData | null) => void
}

export function InpaintMaskEditor({ sourceUrl, width, height, savedMaskUrl, pixels, onChange }: Props) {
  const canvasRef = useRef<HTMLCanvasElement>(null)
  const stroke = useRef<{ id: number; point: Point } | null>(null)
  const [erase, setErase] = useState(false)
  const [brushSize, setBrushSize] = useState(40)
  const [loadedMaskUrl, setLoadedMaskUrl] = useState<string>()
  const [failedMaskUrl, setFailedMaskUrl] = useState<string>()
  const brushId = useId()

  useEffect(() => {
    const ctx = canvasRef.current?.getContext('2d', { willReadFrequently: true })
    if (!ctx) return
    if (pixels) {
      ctx.putImageData(pixels, 0, 0)
      return
    }
    ctx.clearRect(0, 0, width, height)
    if (!savedMaskUrl) return
    const image = new Image()
    image.onload = () => {
      if (image.naturalWidth !== width || image.naturalHeight !== height) {
        setFailedMaskUrl(savedMaskUrl)
        return
      }
      ctx.drawImage(image, 0, 0)
      const overlay = ctx.getImageData(0, 0, width, height)
      for (let i = 0; i < overlay.data.length; i += 4) {
        overlay.data[i + 3] = overlay.data[i]
        overlay.data[i] = overlay.data[i + 1] = overlay.data[i + 2] = 255
      }
      ctx.putImageData(overlay, 0, 0)
      setLoadedMaskUrl(savedMaskUrl)
    }
    image.onerror = () => setFailedMaskUrl(savedMaskUrl)
    image.src = savedMaskUrl
    return () => { image.onload = image.onerror = null }
  }, [width, height, pixels, savedMaskUrl])

  function pointAt(event: PointerEvent<HTMLCanvasElement>): Point {
    const rect = event.currentTarget.getBoundingClientRect()
    return {
      x: (event.clientX - rect.left) * width / rect.width,
      y: (event.clientY - rect.top) * height / rect.height,
    }
  }

  function draw(canvas: HTMLCanvasElement, from: Point, to: Point) {
    const ctx = canvas.getContext('2d')
    if (!ctx) return
    ctx.globalCompositeOperation = erase ? 'destination-out' : 'source-over'
    ctx.strokeStyle = ctx.fillStyle = 'white'
    ctx.lineWidth = brushSize
    ctx.lineCap = 'round'
    ctx.beginPath()
    if (from.x === to.x && from.y === to.y) {
      ctx.arc(to.x, to.y, brushSize / 2, 0, 2 * Math.PI)
      ctx.fill()
    } else {
      ctx.moveTo(from.x, from.y)
      ctx.lineTo(to.x, to.y)
      ctx.stroke()
    }
    ctx.globalCompositeOperation = 'source-over'
  }

  function finishStroke(event: PointerEvent<HTMLCanvasElement>) {
    if (stroke.current?.id !== event.pointerId) return
    stroke.current = null
    const selection = event.currentTarget.getContext('2d')?.getImageData(0, 0, width, height)
    if (selection) {
      const hasPaint = selection.data.some((value, index) => index % 4 === 3 && value > 0)
      onChange(hasPaint ? selection : null)
    }
  }

  return (
    <section className="space-y-2" aria-label="Inpainting mask editor">
      <div className="flex flex-wrap items-center gap-2">
        <Button type="button" size="sm" variant={erase ? 'outline' : 'secondary'} aria-pressed={!erase} onClick={() => setErase(false)}>
          Paint
        </Button>
        <Button type="button" size="sm" variant={erase ? 'secondary' : 'outline'} aria-pressed={erase} onClick={() => setErase(true)}>
          Erase
        </Button>
        <Button type="button" size="sm" variant="ghost" onClick={() => onChange(null)} disabled={!pixels && !savedMaskUrl}>
          Clear mask
        </Button>
        <label htmlFor={brushId} className="flex items-center gap-2 text-sm">
          Brush {brushSize} px
          <input id={brushId} aria-label="Brush size" type="range" min={1} max={256} value={brushSize} onChange={event => setBrushSize(Number(event.target.value))} />
        </label>
      </div>
      <p className="text-xs text-muted-foreground">
        White regenerates. Black preserves. {width}×{height} px
      </p>
      {savedMaskUrl && failedMaskUrl === savedMaskUrl && (
        <p className="text-sm text-destructive">Couldn’t load the saved mask. Clear it to paint a new one.</p>
      )}
      <div className="relative w-fit max-w-full overflow-hidden rounded-lg">
        <img src={sourceUrl} width={width} height={height} alt="Source image for inpainting"
          draggable={false} className="block h-auto max-w-full" />
        <canvas
          ref={canvasRef} width={width} height={height} aria-label="Paint over the source image"
          data-testid="imggen-mask-canvas"
          className="absolute inset-0 size-full touch-none cursor-crosshair opacity-55"
          onPointerDown={event => {
            if (event.button !== 0 || stroke.current || (savedMaskUrl && loadedMaskUrl !== savedMaskUrl)) return
            event.currentTarget.setPointerCapture(event.pointerId)
            const point = pointAt(event)
            stroke.current = { id: event.pointerId, point }
            draw(event.currentTarget, point, point)
          }}
          onPointerMove={event => {
            const active = stroke.current
            if (active?.id !== event.pointerId) return
            const next = pointAt(event)
            draw(event.currentTarget, active.point, next)
            active.point = next
          }}
          onPointerUp={finishStroke}
          onLostPointerCapture={finishStroke}
        />
      </div>
    </section>
  )
}

export async function encodeInpaintMask(pixels: ImageData): Promise<File> {
  const canvas = document.createElement('canvas')
  canvas.width = pixels.width
  canvas.height = pixels.height
  const ctx = canvas.getContext('2d')
  if (!ctx) throw new Error('Couldn’t create the mask image.')
  ctx.putImageData(pixels, 0, 0)
  ctx.globalCompositeOperation = 'destination-over'
  ctx.fillStyle = 'black'
  ctx.fillRect(0, 0, canvas.width, canvas.height)
  const blob = await new Promise<Blob | null>(resolve => canvas.toBlob(resolve, 'image/png'))
  if (!blob) throw new Error('Couldn’t encode the mask image.')
  return new File([blob], 'mask.png', { type: 'image/png' })
}
