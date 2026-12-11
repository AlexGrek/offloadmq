/**
 * Pure mask math for the inpainting editor (`components/imggen/InpaintMaskEditor.tsx`).
 *
 * A mask is one byte per pixel: 0 keeps the source, 255 regenerates it, values in
 * between blend (the Krea 2 inpainting workflow reads the PNG's red channel as a
 * soft mask for both `SetLatentNoiseMask` and `ImageCompositeMasked`).
 */

export interface InpaintMask {
  width: number
  height: number
  data: Uint8ClampedArray
}

export interface Point {
  x: number
  y: number
}

/** Half-open pixel rectangle `[x0, x1) × [y0, y1)`. */
export interface Rect {
  x0: number
  y0: number
  x1: number
  y1: number
}

/** A pre-rendered brush stamp: `size × size` coverage values. */
export interface Dab {
  size: number
  data: Uint8ClampedArray
}

export type MaskView = 'overlay' | 'mask' | 'impact'

export const MASK_VIEWS: readonly MaskView[] = ['overlay', 'mask', 'impact']

const clamp01 = (v: number) => (v < 0 ? 0 : v > 1 ? 1 : v)

export function emptyMask(width: number, height: number): InpaintMask {
  return { width, height, data: new Uint8ClampedArray(width * height) }
}

/**
 * Builds a round brush stamp.
 * @param softness 0 = hard edge, 1 = falloff from the centre to the rim.
 * @param strength peak coverage, 0..1.
 */
export function makeDab(diameter: number, softness: number, strength: number): Dab {
  const size = Math.max(1, Math.round(diameter))
  const radius = size / 2
  const hard = 1 - clamp01(softness)
  const peak = 255 * clamp01(strength)
  const data = new Uint8ClampedArray(size * size)
  for (let y = 0; y < size; y++) {
    const dy = y + 0.5 - radius
    for (let x = 0; x < size; x++) {
      const dx = x + 0.5 - radius
      const d = Math.sqrt(dx * dx + dy * dy)
      const t = d / radius
      if (t >= 1) continue
      let v = 1
      if (t > hard) {
        const s = 1 - (t - hard) / (1 - hard)
        v = s * s * (3 - 2 * s)
      }
      // One pixel of antialiasing on the rim so hard brushes don't stair-step.
      v *= clamp01(radius - d + 0.5)
      data[y * size + x] = Math.round(v * peak)
    }
  }
  return { size, data }
}

export function unionRect(a: Rect | null, b: Rect | null): Rect | null {
  if (!a) return b
  if (!b) return a
  return {
    x0: Math.min(a.x0, b.x0),
    y0: Math.min(a.y0, b.y0),
    x1: Math.max(a.x1, b.x1),
    y1: Math.max(a.y1, b.y1),
  }
}

/**
 * Stamps `dab` centred on `center`. Painting takes the max of mask and stamp, and
 * erasing caps the mask at `255 - stamp`, so overlapping dabs within a stroke
 * never build up past the brush profile.
 */
export function stampDab(mask: InpaintMask, dab: Dab, center: Point, erase: boolean): Rect | null {
  const left = Math.round(center.x - dab.size / 2)
  const top = Math.round(center.y - dab.size / 2)
  const x0 = Math.max(0, left)
  const y0 = Math.max(0, top)
  const x1 = Math.min(mask.width, left + dab.size)
  const y1 = Math.min(mask.height, top + dab.size)
  if (x0 >= x1 || y0 >= y1) return null
  const { data, width } = mask
  for (let y = y0; y < y1; y++) {
    let mi = y * width + x0
    let di = (y - top) * dab.size + (x0 - left)
    for (let x = x0; x < x1; x++, mi++, di++) {
      const v = dab.data[di]
      if (v === 0) continue
      if (erase) {
        const cap = 255 - v
        if (data[mi] > cap) data[mi] = cap
      } else if (data[mi] < v) {
        data[mi] = v
      }
    }
  }
  return { x0, y0, x1, y1 }
}

/** Distance between dabs, in mask pixels. */
export function dabSpacing(dab: Dab): number {
  return Math.max(1, dab.size * 0.1)
}

export interface StrokeState {
  last: Point
  /** Distance travelled since the last dab. */
  carry: number
}

/** Starts a stroke with a single dab at `at`. */
export function beginStroke(mask: InpaintMask, dab: Dab, at: Point, erase: boolean): { state: StrokeState; rect: Rect | null } {
  return { state: { last: at, carry: 0 }, rect: stampDab(mask, dab, at, erase) }
}

/** Continues a stroke to `to`, placing evenly spaced dabs along the segment. */
export function strokeTo(mask: InpaintMask, dab: Dab, state: StrokeState, to: Point, erase: boolean): Rect | null {
  const dx = to.x - state.last.x
  const dy = to.y - state.last.y
  const dist = Math.hypot(dx, dy)
  if (dist === 0) return null
  const spacing = dabSpacing(dab)
  let next = spacing - state.carry
  let rect: Rect | null = null
  let lastDabAt = -state.carry
  while (next <= dist) {
    const t = next / dist
    rect = unionRect(rect, stampDab(mask, dab, { x: state.last.x + dx * t, y: state.last.y + dy * t }, erase))
    lastDabAt = next
    next += spacing
  }
  state.carry = dist - lastDabAt
  state.last = to
  return rect
}

export function invertMask(mask: InpaintMask): void {
  const { data } = mask
  for (let i = 0; i < data.length; i++) data[i] = 255 - data[i]
}

export interface MaskStats {
  /** Share of pixels with any paint, 0..1. */
  painted: number
  /** Coverage-weighted share — how much of the image actually changes, 0..1. */
  impact: number
}

export function maskStats(mask: InpaintMask): MaskStats {
  const { data } = mask
  if (data.length === 0) return { painted: 0, impact: 0 }
  let painted = 0
  let sum = 0
  for (let i = 0; i < data.length; i++) {
    const v = data[i]
    if (v !== 0) {
      painted++
      sum += v
    }
  }
  return { painted: painted / data.length, impact: sum / (255 * data.length) }
}

export function hasPaint(mask: InpaintMask): boolean {
  const { data } = mask
  for (let i = 0; i < data.length; i++) if (data[i] !== 0) return true
  return false
}

const OVERLAY_RGB = [255, 40, 110] as const
const OVERLAY_ALPHA = 0.6
const IMPACT_DIM = 0.72

/**
 * Renders `rect` of the mask as RGBA for the editor canvas, which sits on top of
 * the source image:
 * - `overlay`: translucent pink where the image is regenerated;
 * - `mask`: the exact black/white image sent to the model;
 * - `impact`: preserved pixels dimmed, so only what changes stays bright and
 *   soft edges show as a gradual fade.
 */
export function renderMask(mask: InpaintMask, view: MaskView, rect: Rect, out?: ImageData): ImageData {
  const w = rect.x1 - rect.x0
  const h = rect.y1 - rect.y0
  const image = out && out.width === w && out.height === h ? out : new ImageData(w, h)
  const px = image.data
  const { data, width } = mask
  let o = 0
  for (let y = rect.y0; y < rect.y1; y++) {
    let i = y * width + rect.x0
    for (let x = 0; x < w; x++, i++, o += 4) {
      const v = data[i]
      if (view === 'overlay') {
        px[o] = OVERLAY_RGB[0]
        px[o + 1] = OVERLAY_RGB[1]
        px[o + 2] = OVERLAY_RGB[2]
        px[o + 3] = v * OVERLAY_ALPHA
      } else if (view === 'mask') {
        px[o] = px[o + 1] = px[o + 2] = v
        px[o + 3] = 255
      } else {
        px[o] = px[o + 1] = px[o + 2] = 0
        px[o + 3] = (255 - v) * IMPACT_DIM
      }
    }
  }
  return image
}

/** Reads a mask from decoded RGBA (red channel), e.g. a previously uploaded mask PNG. */
export function maskFromRgba(rgba: Uint8ClampedArray, width: number, height: number): InpaintMask {
  const mask = emptyMask(width, height)
  for (let i = 0, p = 0; i < mask.data.length; i++, p += 4) mask.data[i] = rgba[p]
  return mask
}

/** Default brush diameter for an image: ~4% of the long edge. */
export function defaultBrushSize(width: number, height: number): number {
  return Math.min(200, Math.max(8, Math.round(Math.max(width, height) / 25)))
}

/** Largest brush offered: a third of the long edge, never below 256 px. */
export function maxBrushSize(width: number, height: number): number {
  return Math.max(256, Math.round(Math.max(width, height) / 3))
}

/** Encodes a mask as the grayscale PNG the inpainting workflow reads (red channel). */
export async function encodeInpaintMask(mask: InpaintMask): Promise<File> {
  const canvas = document.createElement('canvas')
  canvas.width = mask.width
  canvas.height = mask.height
  const ctx = canvas.getContext('2d')
  if (!ctx) throw new Error('Couldn’t create the mask image.')
  ctx.putImageData(renderMask(mask, 'mask', { x0: 0, y0: 0, x1: mask.width, y1: mask.height }), 0, 0)
  const blob = await new Promise<Blob | null>(resolve => canvas.toBlob(resolve, 'image/png'))
  if (!blob) throw new Error('Couldn’t encode the mask image.')
  return new File([blob], 'mask.png', { type: 'image/png' })
}
