import { expect, test, type Request } from '@playwright/test'

const now = '2026-09-30T12:00:00Z'

function describeJob(n: number, result: string | null) {
  return {
    job_id: `describe-${n}`,
    status: result ? 'completed' : 'failed',
    prompt: 'Describe this image',
    capability: 'llm.vision',
    input_image_id: null,
    result,
    stage: null,
    error: null,
    offload_cap: null,
    offload_task_id: null,
    created_at: now,
    updated_at: now,
  }
}

// Newest first, like the backend list. describe-3 has no result and must be skipped.
const jobs = [
  describeJob(1, 'A red fox resting under a pine tree.'),
  describeJob(2, 'A blue whale gliding past a lighthouse.'),
  describeJob(3, null),
  describeJob(4, 'A green dragon asleep on a hill.'),
]

async function mockApi(page: import('@playwright/test').Page, describeJobs = jobs) {
  await page.addInitScript(() => localStorage.setItem('oai_token', 'test-token'))
  await page.route('**/api/**', async route => {
    const { pathname } = new URL(route.request().url())
    if (!pathname.startsWith('/api/')) return route.continue()
    const method = route.request().method()
    const json = (body: unknown) => route.fulfill({ json: body })

    if (pathname === '/api/me') {
      return json({ id: 1, login: 'tester', google_id: null, created_at: now, used_storage_bytes: 0 })
    }
    if (pathname === '/api/describe/jobs' && method === 'GET') return json(describeJobs)
    if (pathname === '/api/describe/capabilities') return json({ capabilities: [] })
    if (pathname === '/api/images/external-resize') return json({ available: false, threshold_bytes: 0 })
    if (pathname === '/api/images/capabilities') {
      return json([
        { base: 'imggen.paint', raw: 'imggen.paint[txt2img]', tags: ['txt2img'], online: true, last_available_at: now, usage_count: 0 },
      ])
    }
    if (pathname === '/api/images/jobs' && method === 'POST') return json({ job_id: 'image-1', status: 'submitted' })
    if (pathname === '/api/progress/running') return json({ jobs: [] })
    if (pathname === '/api/me/reverse-exclusions') return json({ words: [], placeholders: [] })
    if (pathname.includes('placeholders')) return json([])
    if (pathname.startsWith('/api/prompts/')) return json({})
    return route.fulfill({ status: 404, json: { error: 'Not mocked' } })
  })
}

test('generates images from the last prompts: remove a card, reverse all, submit', async ({ page }) => {
  await mockApi(page)
  await page.goto('/app/describe')

  await page.getByTestId('describe-batch-open').click()
  const dialog = page.getByTestId('describe-batch-dialog')
  await expect(dialog).toBeVisible()
  await expect(dialog).toContainText('Generate last 5 prompts')

  // Newest results first; the failed job without a result is skipped.
  await expect(page.getByTestId('describe-batch-cards').locator('li')).toHaveCount(3)
  await expect(page.getByTestId('describe-batch-card-text-describe-1')).toHaveValue('A red fox resting under a pine tree.')
  await expect(page.getByTestId('describe-batch-card-describe-3')).toHaveCount(0)

  // Remove one card; it stays out of the batch.
  await page.getByTestId('describe-batch-card-remove-describe-2').click()
  await expect(page.getByTestId('describe-batch-cards').locator('li')).toHaveCount(2)
  await expect(page.getByTestId('describe-batch-submit')).toHaveText('Generate 2 images from 2 prompts')

  // ✨ reverses every remaining card.
  await page.getByTestId('describe-batch-reverse-substitutions').click()
  await expect(page.getByTestId('describe-batch-card-text-describe-1')).toHaveValue(/\{animal\}|\{color\}/)
  await expect(page.getByTestId('describe-batch-card-text-describe-4')).toHaveValue(/\{color\}|\{animal\}/)

  await page.getByTestId('describe-batch-count').fill('2')
  await expect(page.getByTestId('describe-batch-submit')).toHaveText('Generate 4 images from 2 prompts')

  const submitted: Request[] = []
  page.on('request', request => {
    if (request.url().endsWith('/api/images/jobs') && request.method() === 'POST') submitted.push(request)
  })
  await page.getByTestId('describe-batch-submit').click()
  await expect.poll(() => submitted).toHaveLength(4)
  for (const request of submitted) {
    expect(request.postDataJSON()).toEqual(expect.objectContaining({ capability: 'imggen.paint', workflow: 'txt2img' }))
  }
  // Two prompts × two images; the removed prompt is never submitted.
  const templates = submitted.map(r => r.postDataJSON().prompt_template as string)
  expect(new Set(templates).size).toBe(2)
  expect(templates.join('|')).not.toContain('whale')
  await expect(dialog).not.toBeVisible()
  await expect(page).toHaveURL(/\/app\/describe$/)
})

test('button is disabled while there are no finished descriptions', async ({ page }) => {
  await mockApi(page, [describeJob(1, null)])
  await page.goto('/app/describe')
  await expect(page.getByTestId('describe-batch-open')).toBeDisabled()
})

test('too many runs disables submit', async ({ page }) => {
  await mockApi(page)
  await page.goto('/app/describe')
  await page.getByTestId('describe-batch-open').click()
  await page.getByTestId('describe-batch-count').fill('24')
  await expect(page.getByTestId('describe-batch-total')).toContainText('too many')
  await expect(page.getByTestId('describe-batch-submit')).toBeDisabled()
})
