import { expect, test, type Page } from '@playwright/test'

/**
 * Inpainting mask editor (img2img + imggen.krea2-turbo-inpainting): soft brush,
 * eraser, undo/redo, invert, preview modes and the uploaded mask. Fully mocked.
 */

const now = '2026-12-11T12:00:00Z'
const SIZE = 300

const PNG = Buffer.from(
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==',
  'base64',
)

type Captured = { uploads: { filename: string; kind: string | null }[]; jobs: Record<string, unknown>[] }

async function mockApi(page: Page): Promise<Captured> {
  const captured: Captured = { uploads: [], jobs: [] }
  let nextId = 500
  await page.addInitScript(() => localStorage.setItem('oai_token', 'test-token'))
  await page.route('**/api/**', async route => {
    const url = new URL(route.request().url())
    const { pathname } = url
    if (!pathname.startsWith('/api/')) return route.continue()
    const method = route.request().method()
    const json = (body: unknown) => route.fulfill({ json: body })

    if (pathname === '/api/me') {
      return json({ id: 1, login: 'tester', google_id: null, created_at: now, used_storage_bytes: 0 })
    }
    if (pathname === '/api/images/upload' && method === 'POST') {
      const body = route.request().postDataBuffer()?.toString('latin1') ?? ''
      const filename = /filename="([^"]+)"/.exec(body)?.[1] ?? 'unknown.png'
      captured.uploads.push({ filename, kind: url.searchParams.get('kind') })
      return json({
        image_id: String(nextId++), filename, content_type: 'image/png', width: SIZE, height: SIZE,
        size_bytes: 68, rescaled: false, reencoded: false,
      })
    }
    if (pathname.startsWith('/api/images/files/')) {
      return route.fulfill({ status: 200, contentType: 'image/png', body: PNG })
    }
    if (pathname === '/api/images/external-resize') return json({ available: false, threshold_bytes: 0 })
    if (pathname === '/api/images/capabilities') {
      return json([{
        base: 'imggen.krea2-turbo-inpainting', tags: ['img2img'], raw: 'imggen.krea2-turbo-inpainting[img2img]',
        online: true, last_available_at: now, usage_count: 0,
      }])
    }
    if (pathname === '/api/admin/settings') return json({ client_api_token: 'x' })
    if (pathname === '/api/images/jobs' && method === 'POST') {
      captured.jobs.push(route.request().postDataJSON() as Record<string, unknown>)
      return json({ job_id: `img-${captured.jobs.length}`, status: 'submitted' })
    }
    if (pathname === '/api/images/jobs' && method === 'GET') return json([])
    const job = /^\/api\/images\/jobs\/(img-\d+)(\/poll)?$/.exec(pathname)
    if (job) {
      if (job[2]) return json({ job_id: job[1], status: 'pending', stage: null, error: null, output_images: [] })
      const req = captured.jobs[Number(job[1].split('-')[1]) - 1] ?? {}
      return json({
        job_id: job[1], display_name: job[1], status: 'pending', prompt: req.prompt ?? '',
        negative_prompt: null, capability: req.capability ?? '', workflow: 'img2img',
        width: SIZE, height: SIZE, seed: null, input_image_id: req.input_image_id ?? null,
        pipeline_params: {}, error: null, offload_cap: null, offload_task_id: null, files: [], events: [],
      })
    }
    if (pathname === '/api/progress/running') return json({ jobs: [] })
    if (pathname.startsWith('/api/prompts/')) return json({})
    if (pathname === '/api/prompt-placeholders') return json([])
    return route.fulfill({ status: 404, json: { error: 'Not mocked' } })
  })
  return captured
}

/** Mask values along the canvas's horizontal centre line, read in the "Mask" view. */
async function maskRow(page: Page): Promise<number[]> {
  await page.getByTestId('imggen-mask-view-mask').click()
  const row = await page.getByTestId('imggen-mask-canvas').evaluate(el => {
    const canvas = el as HTMLCanvasElement
    const y = Math.floor(canvas.height / 2)
    const data = canvas.getContext('2d')!.getImageData(0, y, canvas.width, 1).data
    return Array.from({ length: canvas.width }, (_, x) => data[x * 4])
  })
  await page.getByTestId('imggen-mask-view-overlay').click()
  return row
}

/** Drags across the canvas, from/to given as fractions of its size. */
async function drag(page: Page, from: [number, number], to: [number, number], button: 'left' | 'right' = 'left') {
  const canvas = page.getByTestId('imggen-mask-canvas')
  await expect(canvas).toBeInViewport({ ratio: 1 })
  const box = (await canvas.boundingBox())!
  const at = ([fx, fy]: [number, number]) => [box.x + box.width * fx, box.y + box.height * fy] as const
  await page.mouse.move(...at(from))
  await page.mouse.down({ button })
  await page.mouse.move(...at([(from[0] + to[0]) / 2, (from[1] + to[1]) / 2]), { steps: 4 })
  await page.mouse.move(...at(to), { steps: 4 })
  await page.mouse.up({ button })
}

/** Sets a range input the way a user drag would (Playwright can't `fill` ranges). */
async function setRange(page: Page, testId: string, value: number) {
  await page.getByTestId(testId).evaluate((el, v) => {
    const input = el as HTMLInputElement
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, String(v))
    input.dispatchEvent(new Event('input', { bubbles: true }))
  }, value)
  await expect(page.getByTestId(testId)).toHaveValue(String(value))
}

async function openEditor(page: Page) {
  await page.goto('/app/images')
  await page.getByTestId('imggen-mode-img2img').click()
  await page.getByTestId('imggen-upload-input').setInputFiles([{ name: 'src.png', mimeType: 'image/png', buffer: PNG }])
  await expect(page.getByTestId('imggen-mask-editor')).toBeVisible()
}

test.describe('inpainting mask editor', () => {
  // Tall enough that the whole canvas is on screen, clear of the sticky submit bar.
  test.use({ viewport: { width: 1280, height: 1400 } })

  test('soft brush, eraser, undo/redo, invert and preview modes', async ({ page }) => {
    const captured = await mockApi(page)
    await openEditor(page)
    expect(captured.uploads).toEqual([{ filename: 'src.png', kind: 'inpaint_source' }])
    await expect(page.getByTestId('imggen-mask-coverage')).toHaveText('Paint the area to regenerate.')
    await expect(page.getByTestId('imggen-submit-job')).toBeDisabled()

    // A wide, fully soft stroke across the middle: solid core, graded rim.
    await setRange(page, 'imggen-mask-size', 120)
    await setRange(page, 'imggen-mask-softness', 100)
    await drag(page, [0.3, 0.5], [0.7, 0.5])
    await expect(page.getByTestId('imggen-mask-coverage')).toContainText('Painted')
    const soft = await maskRow(page)
    expect(soft[SIZE / 2]).toBe(255)
    expect(soft[5]).toBe(0)
    const rim = soft.slice(0, SIZE / 2).filter(v => v > 0 && v < 255)
    expect(rim.length).toBeGreaterThan(10)

    // Hard brush leaves (almost) no grey: only the 1px antialiased rim.
    await page.getByTestId('imggen-mask-clear').click()
    await setRange(page, 'imggen-mask-softness', 0)
    await drag(page, [0.3, 0.5], [0.7, 0.5])
    const hard = await maskRow(page)
    expect(hard.filter(v => v > 0 && v < 255).length).toBeLessThanOrEqual(4)

    // Right-drag erases without switching tools.
    await setRange(page, 'imggen-mask-size', 40)
    await drag(page, [0.45, 0.5], [0.55, 0.5], 'right')
    expect((await maskRow(page))[SIZE / 2]).toBe(0)
    await expect(page.getByTestId('imggen-mask-tool-brush')).toHaveAttribute('aria-pressed', 'true')

    // Undo restores the erased centre; redo erases it again.
    await page.getByTestId('imggen-mask-undo').click()
    expect((await maskRow(page))[SIZE / 2]).toBe(255)
    await page.getByTestId('imggen-mask-redo').click()
    expect((await maskRow(page))[SIZE / 2]).toBe(0)

    // Invert: the untouched edge now regenerates, the painted band is kept.
    await page.getByTestId('imggen-mask-invert').click()
    const inverted = await maskRow(page)
    expect(inverted[5]).toBe(255)
    expect(inverted[Math.round(SIZE * 0.35)]).toBe(0)
    expect(inverted[SIZE / 2]).toBe(255)

    // Preview modes switch the canvas rendering.
    for (const view of ['mask', 'impact', 'overlay'] as const) {
      await page.getByTestId(`imggen-mask-view-${view}`).click()
      await expect(page.getByTestId('imggen-mask-canvas')).toHaveAttribute('data-view', view)
    }

    // Keyboard: X swaps to the eraser, ] grows the brush.
    await page.getByTestId('imggen-mask-canvas').focus()
    await page.keyboard.press('x')
    await expect(page.getByTestId('imggen-mask-tool-eraser')).toHaveAttribute('aria-pressed', 'true')
    await page.keyboard.press(']')
    await expect(page.getByTestId('imggen-mask-size')).toHaveValue('46')
  })

  test('submit uploads the painted mask and references it', async ({ page }) => {
    const captured = await mockApi(page)
    await openEditor(page)
    await drag(page, [0.2, 0.2], [0.8, 0.8])
    await page.getByTestId('imggen-prompt').fill('a red balloon')
    const submit = page.getByTestId('imggen-submit-job')
    await expect(submit).toBeEnabled()
    await submit.click()

    await expect.poll(() => captured.jobs.length).toBe(1)
    const maskUpload = captured.uploads.find(u => u.kind === 'mask')
    expect(maskUpload?.filename).toBe('mask.png')
    const [job] = captured.jobs
    expect(job.capability).toBe('imggen.krea2-turbo-inpainting')
    expect(job.input_mask_id).toBe('501')
    expect([job.width, job.height]).toEqual([SIZE, SIZE])
  })

  test('clearing the mask disables submit again', async ({ page }) => {
    await mockApi(page)
    await openEditor(page)
    await page.getByTestId('imggen-prompt').fill('a red balloon')
    await drag(page, [0.4, 0.4], [0.6, 0.6])
    await expect(page.getByTestId('imggen-submit-job')).toBeEnabled()
    await page.getByTestId('imggen-mask-fill').click()
    await expect(page.getByTestId('imggen-mask-coverage')).toContainText('regenerates ≈100%')
    await page.getByTestId('imggen-mask-clear').click()
    await expect(page.getByTestId('imggen-mask-coverage')).toHaveText('Paint the area to regenerate.')
    await expect(page.getByTestId('imggen-submit-job')).toBeDisabled()
  })
})
