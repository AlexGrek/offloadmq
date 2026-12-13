import { expect, test } from '@playwright/test'

const now = '2026-12-13T12:00:00Z'

const base = {
  prompt: 'Describe this image',
  capability: 'llm.vision',
  input_image_id: null,
  stage: null,
  error: null,
  offload_cap: null,
  offload_task_id: null,
  created_at: now,
  updated_at: now,
}

const jobs = [
  { ...base, job_id: 'd-1', status: 'completed', result: 'A fox.', started_at: now, queued_seconds: 4, execution_seconds: 83 },
  // Ran before start times were recorded: no timings, and nothing invented.
  { ...base, job_id: 'd-2', status: 'completed', result: 'A whale.', started_at: null, queued_seconds: null, execution_seconds: null },
]

test('shows how long each describe job queued and ran', async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem('oai_token', 'test-token'))
  await page.route('**/api/**', async route => {
    const { pathname } = new URL(route.request().url())
    if (!pathname.startsWith('/api/')) return route.continue()
    const json = (body: unknown) => route.fulfill({ json: body })
    if (pathname === '/api/me') return json({ id: 1, login: 'tester', google_id: null, created_at: now, used_storage_bytes: 0 })
    if (pathname === '/api/describe/jobs') return json(jobs)
    if (pathname === '/api/describe/jobs/d-1') return json(jobs[0])
    if (pathname === '/api/describe/jobs/d-2') return json(jobs[1])
    if (pathname === '/api/describe/capabilities') return json({ capabilities: [] })
    if (pathname === '/api/images/external-resize') return json({ available: false, threshold_bytes: 0 })
    if (pathname === '/api/progress/running') return json({ jobs: [] })
    if (pathname.startsWith('/api/prompts/')) return json({})
    return route.fulfill({ status: 404, json: { error: 'Not mocked' } })
  })

  await page.goto('/app/describe')
  await expect(page.getByTestId('describe-item-time-d-1')).toHaveText('Completed · 1m 23s')
  await expect(page.getByTestId('describe-item-time-d-2')).toHaveText('Completed')

  await page.getByTestId('describe-item-d-1').click()
  await expect(page.getByTestId('describe-job-timing')).toHaveText('Queued 4s · Ran 1m 23s')

  await page.getByTestId('describe-item-d-2').click()
  await expect(page.getByTestId('describe-result')).toContainText('A whale.')
  await expect(page.getByTestId('describe-job-timing')).toHaveCount(0)
})
