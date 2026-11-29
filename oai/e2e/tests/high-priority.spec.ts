import { expect, test, type Page } from '@playwright/test'

/**
 * "High priority" checkbox on the image generation form (admin-only), plus
 * setting or removing high priority on queued jobs from Job Detail and the
 * Pipelines sidebar. Hidden and never sent for non-admins (except removing an
 * existing high-priority flag). Fully mocked — no backend needed.
 */

const now = '2026-11-07T12:00:00Z'

type MockJobState = {
  id: string
  req: Record<string, unknown>
  status: string
  startedAt: string | null
  highPriority: boolean
}

type Captured = {
  imageJobs: Record<string, unknown>[]
  priorityCalls: { jobId: string; body: Record<string, unknown> }[]
  setJobStatus: (jobId: string, status: string, startedAt?: string | null) => void
}

function buildJobDetail(job: MockJobState) {
  return {
    job_id: job.id,
    display_name: job.id,
    status: job.status,
    prompt: job.req.prompt ?? '',
    negative_prompt: null,
    capability: job.req.capability ?? '',
    workflow: 'txt2img',
    width: job.req.width ?? 0,
    height: job.req.height ?? 0,
    seed: null,
    input_image_id: null,
    // The backend only writes the flag into the snapshot when it is set.
    pipeline_params: job.highPriority ? { high_priority: true, priority: 'high' } : {},
    error: null,
    offload_cap: 'imggen.flux',
    offload_task_id: `task-${job.id}`,
    started_at: job.startedAt,
    files: [],
    events: [],
  }
}

async function mockApi(page: Page, { isAdmin }: { isAdmin: boolean }): Promise<Captured> {
  const jobsById = new Map<string, MockJobState>()
  const captured: Captured = {
    imageJobs: [],
    priorityCalls: [],
    setJobStatus: (jobId, status, startedAt = null) => {
      const existing = jobsById.get(jobId)
      if (existing) {
        existing.status = status
        existing.startedAt = startedAt
      }
    },
  }

  await page.addInitScript(() => localStorage.setItem('oai_token', 'test-token'))
  await page.route('**/api/**', async route => {
    const { pathname } = new URL(route.request().url())
    if (!pathname.startsWith('/api/')) return route.continue()
    const method = route.request().method()
    const json = (body: unknown, status = 200) => route.fulfill({ status, json: body })

    if (pathname === '/api/admin/am_i_admin') return json({ is_admin: isAdmin })
    if (pathname === '/api/me') {
      return json({ id: 1, login: 'tester', google_id: null, created_at: now, used_storage_bytes: 0 })
    }
    if (pathname === '/api/images/external-resize') return json({ available: false, threshold_bytes: 0 })
    if (pathname === '/api/images/capabilities') {
      return json([
        {
          base: 'imggen.flux',
          tags: ['txt2img'],
          raw: 'imggen.flux[txt2img]',
          online: true,
          last_available_at: now,
          usage_count: 0,
        },
      ])
    }
    if (pathname === '/api/admin/settings') return json({ client_api_token: 'x' })

    if (pathname === '/api/images/jobs' && method === 'POST') {
      const req = route.request().postDataJSON() as Record<string, unknown>
      captured.imageJobs.push(req)
      const id = `img-${captured.imageJobs.length}`
      jobsById.set(id, {
        id,
        req,
        status: 'pending',
        startedAt: null,
        highPriority: Boolean(req.high_priority),
      })
      return json({ job_id: id, status: 'submitted' }, 201)
    }
    if (pathname === '/api/images/jobs' && method === 'GET') {
      return json([...jobsById.values()].reverse().map(buildJobDetail))
    }

    const priorityMatch = /^\/api\/images\/jobs\/(img-\d+)\/priority$/.exec(pathname)
    if (priorityMatch && method === 'POST') {
      const job = jobsById.get(priorityMatch[1])
      if (!job) return json({ error: 'Not found' }, 404)
      const body = route.request().postDataJSON() as Record<string, unknown>
      captured.priorityCalls.push({ jobId: job.id, body })
      if (job.startedAt || !['submitted', 'pending', 'queued'].includes(job.status)) {
        return json({ error: 'Task is already executing' }, 409)
      }
      const nextHigh = Boolean(body.high_priority || body.priority === 'high')
      if (nextHigh && !isAdmin) {
        return json({ error: 'high-priority tasks are admin-only' }, 403)
      }
      job.highPriority = nextHigh
      return json(buildJobDetail(job))
    }

    const imageJob = /^\/api\/images\/jobs\/(img-\d+)(\/poll)?$/.exec(pathname)
    if (imageJob) {
      const job = jobsById.get(imageJob[1])
      if (!job) return json({ error: 'Not found' }, 404)
      if (imageJob[2]) {
        return json({
          job_id: job.id,
          status: job.status,
          stage: null,
          error: null,
          started_at: job.startedAt,
          output_images: [],
        })
      }
      return json(buildJobDetail(job))
    }

    if (pathname === '/api/progress/running') return json({ jobs: [] })
    if (pathname.startsWith('/api/prompts/')) return json({})
    if (pathname === '/api/prompt-placeholders') return json([])
    return route.fulfill({ status: 404, json: { error: 'Not mocked' } })
  })
  return captured
}

async function submitPrompt(page: Page, prompt: string) {
  await page.getByTestId('imggen-prompt').fill(prompt)
  const submit = page.getByTestId('imggen-submit-job')
  await expect(submit).toBeEnabled()
  await submit.click()
}

test.describe('image generation priority', () => {
  test('admin: regular by default, high when ticked; detail labels high-priority jobs', async ({ page }) => {
    const captured = await mockApi(page, { isAdmin: true })
    await page.goto('/app/images')

    const checkbox = page.getByTestId('imggen-high-priority-checkbox')
    await expect(checkbox).not.toBeChecked()

    await submitPrompt(page, 'a regular cat')
    await expect.poll(() => captured.imageJobs.length).toBe(1)
    expect(captured.imageJobs[0].high_priority).toBe(false)
    await expect(page.getByTestId('imggen-job-detail')).toBeVisible()
    await expect(page.getByTestId('imggen-job-high-priority')).toBeHidden()

    await page.getByTestId('imggen-pipeline-new').click()
    await checkbox.check()
    await submitPrompt(page, 'an urgent cat')
    await expect.poll(() => captured.imageJobs.length).toBe(2)
    expect(captured.imageJobs[1].high_priority).toBe(true)
    await expect(page.getByTestId('imggen-job-high-priority')).toHaveText(/High priority/)
  })

  test('admin: can set and remove high priority on queued items from detail and sidebar', async ({ page }) => {
    const captured = await mockApi(page, { isAdmin: true })
    await page.goto('/app/images')

    await submitPrompt(page, 'queued landscape')
    await expect(page.getByTestId('imggen-job-detail')).toBeVisible()

    const detailToggle = page.getByTestId('imggen-priority-toggle')
    const sidebarToggle = page.getByTestId('imggen-pipeline-priority-toggle-img-1')
    await expect(detailToggle).toHaveText(/Set high priority/)
    await expect(page.getByTestId('imggen-job-high-priority')).toBeHidden()
    await expect(page.getByTestId('imggen-pipeline-high-priority-img-1')).toBeHidden()

    // Promote queued job to high priority from Job Detail
    await detailToggle.click()
    await expect.poll(() => captured.priorityCalls.length).toBe(1)
    expect(captured.priorityCalls[0]).toEqual({
      jobId: 'img-1',
      body: { high_priority: true },
    })
    await expect(detailToggle).toHaveText(/Remove high priority/)
    await expect(page.getByTestId('imggen-job-high-priority')).toHaveText(/High priority/)
    await expect(page.getByTestId('imggen-pipeline-high-priority-img-1')).toBeVisible()

    // Demote back to regular priority from the Pipelines sidebar
    await sidebarToggle.click()
    await expect.poll(() => captured.priorityCalls.length).toBe(2)
    expect(captured.priorityCalls[1]).toEqual({
      jobId: 'img-1',
      body: { high_priority: false },
    })
    await expect(detailToggle).toHaveText(/Set high priority/)
    await expect(page.getByTestId('imggen-job-high-priority')).toBeHidden()
    await expect(page.getByTestId('imggen-pipeline-high-priority-img-1')).toBeHidden()
  })

  test('priority toggle hides once a job is running on an agent', async ({ page }) => {
    const captured = await mockApi(page, { isAdmin: true })
    await page.goto('/app/images')

    await submitPrompt(page, 'soon running')
    await expect(page.getByTestId('imggen-priority-toggle')).toBeVisible()
    await expect(page.getByTestId('imggen-pipeline-priority-toggle-img-1')).toBeVisible()

    captured.setJobStatus('img-1', 'running', '2026-11-07T12:00:05Z')
    await page.getByTestId('imggen-poll-job').click()

    await expect(page.getByTestId('imggen-priority-toggle')).toBeHidden()
    await expect(page.getByTestId('imggen-pipeline-priority-toggle-img-1')).toBeHidden()
  })

  test('non-admin: no checkbox, always submits regular, and no promote button on queued jobs', async ({ page }) => {
    const captured = await mockApi(page, { isAdmin: false })
    await page.goto('/app/images')

    await submitPrompt(page, 'a cat')
    await expect.poll(() => captured.imageJobs.length).toBe(1)
    expect(captured.imageJobs[0].high_priority).toBe(false)
    await expect(page.getByTestId('imggen-high-priority')).toHaveCount(0)
    await expect(page.getByTestId('imggen-job-detail')).toBeVisible()
    await expect(page.getByTestId('imggen-priority-toggle')).toBeHidden()
    await expect(page.getByTestId('imggen-pipeline-priority-toggle-img-1')).toBeHidden()
  })
})
