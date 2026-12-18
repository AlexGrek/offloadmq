import { expect, test, type Page } from '@playwright/test'

/**
 * Image generation plays a chime when the running image queue drops to empty;
 * the header bell turns it off. Fully mocked — no backend needed.
 */

const now = '2026-11-08T12:00:00Z'
const runningJob = {
  key: 'image:img-1',
  source: 'image',
  label: 'a fox',
  status: 'running',
  stage: null,
  job_id: 'img-1',
  offload_cap: 'imggen.flux',
  offload_task_id: 't1',
}
const secondImage = { ...runningJob, key: 'image:img-2', job_id: 'img-2', offload_task_id: 't2' }
const describeJob = { ...runningJob, key: 'describe:desc-1', job_id: 'desc-1', source: 'describe' }

async function openImagePage(page: Page, initialJobs: typeof runningJob[]) {
  const state = { running: initialJobs }
  await page.clock.install()
  await page.route('https://fonts.googleapis.com/**', route =>
    route.fulfill({ contentType: 'text/css', body: '' }),
  )
  await page.addInitScript(() => {
    localStorage.setItem('oai_token', 'test-token')
    const w = window as unknown as { __chimeNotes: number; AudioContext: unknown }
    w.__chimeNotes = 0
    w.AudioContext = class {
      currentTime = 0
      state = 'suspended'
      destination = {}
      async resume() { this.state = 'running' }
      async close() { this.state = 'closed' }
      createGain() {
        return {
          connect: (node: unknown) => node,
          gain: { setValueAtTime() {}, exponentialRampToValueAtTime() {} },
        }
      }
      createOscillator() {
        return {
          connect: (node: unknown) => node,
          frequency: { value: 0 },
          start() { w.__chimeNotes++ },
          stop() {},
        }
      }
    }
  })
  await page.route(url => url.pathname.startsWith('/api/'), async route => {
    const { pathname } = new URL(route.request().url())
    const json = (body: unknown) => route.fulfill({ status: 200, json: body })
    if (pathname === '/api/admin/am_i_admin') return json({ is_admin: false })
    if (pathname === '/api/me') {
      return json({ id: 1, login: 'tester', google_id: null, created_at: now, used_storage_bytes: 0 })
    }
    if (pathname === '/api/images/external-resize') return json({ available: false, threshold_bytes: 0 })
    if (pathname === '/api/images/capabilities') return json([])
    if (pathname === '/api/admin/settings') return json({ client_api_token: 'x' })
    if (pathname === '/api/images/jobs') return json([])
    if (pathname === '/api/images/stash') return json([])
    if (pathname === '/api/progress/running') return json({ jobs: state.running })
    if (pathname.startsWith('/api/prompts/')) return json({})
    if (pathname === '/api/prompt-placeholders') return json([])
    return route.fulfill({ status: 404, json: { error: 'Not mocked' } })
  })
  await page.goto('/app/images', { waitUntil: 'domcontentloaded' })
  return state
}

const notes = (page: Page) => page.evaluate(() => (window as unknown as { __chimeNotes: number }).__chimeNotes)

async function tickProgress(page: Page) {
  await Promise.all([
    page.waitForResponse(response => new URL(response.url()).pathname === '/api/progress/running'),
    page.clock.runFor(5_000),
  ])
}

test('chimes once when the last image job clears in a hidden tab', async ({ page }) => {
  const state = await openImagePage(page, [runningJob, secondImage, describeJob])
  const estimate = page.getByTestId('imggen-queue-estimate')
  await expect(page.getByTestId('imggen-chime-toggle')).toHaveAttribute('aria-pressed', 'true')
  await expect(estimate).toContainText('Queue: 3 jobs')
  await page.getByTestId('imggen-prompt').click()
  await page.evaluate(() => Object.defineProperty(document, 'hidden', { value: true }))

  state.running = [secondImage, describeJob]
  await tickProgress(page)
  await expect(estimate).toContainText('Queue: 2 jobs')
  expect(await notes(page)).toBe(0)

  state.running = [describeJob]
  await tickProgress(page)
  await expect(estimate).toContainText('Queue: 1 job')
  await expect.poll(() => notes(page)).toBe(2)

  state.running = []
  await tickProgress(page)
  await expect(estimate).toHaveCount(0)
  expect(await notes(page)).toBe(2)
})

test('stays silent on idle polls and when the persisted toggle is off', async ({ page }) => {
  const state = await openImagePage(page, [])
  const toggle = page.getByTestId('imggen-chime-toggle')
  const estimate = page.getByTestId('imggen-queue-estimate')
  await expect(toggle).toHaveAttribute('aria-pressed', 'true')
  await tickProgress(page)
  expect(await notes(page)).toBe(0)

  await toggle.click()
  await expect(toggle).toHaveAttribute('aria-pressed', 'false')
  state.running = [runningJob]
  await page.reload({ waitUntil: 'domcontentloaded' })
  await expect(toggle).toHaveAttribute('aria-pressed', 'false')
  await expect(estimate).toContainText('Queue: 1 job')

  state.running = []
  await tickProgress(page)
  await expect(estimate).toHaveCount(0)
  expect(await notes(page)).toBe(0)
})
