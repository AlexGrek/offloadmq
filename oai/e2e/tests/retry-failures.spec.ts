import { expect, test, type Page } from '@playwright/test'

/**
 * "Restart all recent failures" sidebar button on Image Generation and Describe image:
 * shown only when the loaded history has failed jobs, retries each one, then hides.
 * Fully mocked — no backend needed.
 */

const now = '2026-10-03T12:00:00Z'

function imageJob(id: string, status: string) {
  return {
    job_id: id, display_name: id, status, prompt: `prompt ${id}`, negative_prompt: null,
    capability: 'imggen.flux', workflow: 'txt2img', width: 512, height: 512, seed: null,
    input_image_id: null, pipeline_params: {}, error: status === 'failed' ? 'boom' : null,
    offload_cap: null, offload_task_id: null, files: [], events: [],
  }
}

function describeJob(id: string, status: string) {
  return {
    job_id: id, status, prompt: `prompt ${id}`, capability: 'llm.qwen-vl', input_image_id: 'in-1',
    result: status === 'completed' ? 'ok' : null, stage: null, error: status === 'failed' ? 'boom' : null,
    offload_cap: null, offload_task_id: null, created_at: now, updated_at: now,
  }
}

async function mockApi(page: Page, statuses: Record<string, string>): Promise<string[]> {
  const retried: string[] = []
  await page.addInitScript(() => localStorage.setItem('oai_token', 'test-token'))
  await page.route('**/api/**', async route => {
    const { pathname } = new URL(route.request().url())
    if (!pathname.startsWith('/api/')) return route.continue()
    const method = route.request().method()
    const json = (body: unknown) => route.fulfill({ json: body })

    if (pathname === '/api/me') {
      return json({ id: 1, login: 'tester', google_id: null, created_at: now, used_storage_bytes: 0 })
    }
    const retry = /^\/api\/(images|describe)\/jobs\/([^/]+)\/retry$/.exec(pathname)
    if (retry && method === 'POST') {
      retried.push(retry[2])
      return json({ job_id: `${retry[2]}-r`, status: 'submitted' })
    }
    const ids = Object.keys(statuses)
    if (pathname === '/api/images/jobs' && method === 'GET') return json(ids.map(id => imageJob(id, statuses[id])))
    if (pathname === '/api/describe/jobs' && method === 'GET') {
      return json(ids.map(id => describeJob(id, statuses[id])))
    }
    const one = /^\/api\/(images|describe)\/jobs\/([^/]+?)(\/poll)?$/.exec(pathname)
    if (one) {
      const status = statuses[one[2]] ?? 'pending'
      if (one[3]) return json({ job_id: one[2], status, stage: null, error: null, output_images: [] })
      return json(one[1] === 'images' ? imageJob(one[2], status) : describeJob(one[2], status))
    }
    if (pathname === '/api/images/external-resize') return json({ available: false, threshold_bytes: 0 })
    if (pathname === '/api/images/capabilities') return json([])
    if (pathname === '/api/describe/capabilities') return json({ capabilities: [] })
    if (pathname === '/api/progress/running') return json({ jobs: [] })
    if (pathname.startsWith('/api/prompts/')) return json({})
    if (pathname === '/api/prompt-placeholders') return json([])
    return route.fulfill({ status: 404, json: { error: 'Not mocked' } })
  })
  return retried
}

for (const { name, path, testId, sidebarId } of [
  { name: 'Image Generation', path: '/app/images', testId: 'imggen-retry-failures', sidebarId: 'imggen-pipelines-sidebar' },
  { name: 'Describe image', path: '/app/describe', testId: 'describe-retry-failures', sidebarId: 'describe-sidebar' },
]) {
  test.describe(`${name}: restart all recent failures`, () => {
    test('retries every failed job, then hides', async ({ page }) => {
      const retried = await mockApi(page, { 'j-1': 'failed', 'j-2': 'completed', 'j-3': 'failed', 'j-4': 'canceled' })
      await page.goto(path)

      const button = page.getByTestId(testId)
      await expect(button).toBeVisible()
      await expect(button).toContainText('2')
      await button.click()

      await expect.poll(() => [...retried].sort()).toEqual(['j-1', 'j-3'])
      await expect(button).toBeHidden()
    })

    test('hidden when nothing failed', async ({ page }) => {
      await mockApi(page, { 'j-1': 'completed', 'j-2': 'canceled' })
      await page.goto(path)
      await expect(page.getByTestId(sidebarId)).toBeVisible()
      await expect(page.getByTestId(testId)).toHaveCount(0)
    })
  })
}
