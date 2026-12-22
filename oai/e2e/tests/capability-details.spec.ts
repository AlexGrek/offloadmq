import { expect, test, type Page } from '@playwright/test'

/**
 * Agent-pushed capability details drive the image Advanced section: workflow
 * defaults become placeholders and knobs the workflow doesn't map are hidden.
 * A model without details keeps every knob. Fully mocked — no backend needed.
 */

const now = '2026-12-22T12:00:00Z'

const cap = (base: string) => ({
  base, tags: ['txt2img'], raw: `${base}[txt2img]`, online: true, last_available_at: now, usage_count: 0,
})

async function mockApi(page: Page, details: Record<string, unknown>) {
  await page.addInitScript(() => localStorage.setItem('oai_token', 'test-token'))
  await page.route('**/api/**', async route => {
    const { pathname } = new URL(route.request().url())
    if (!pathname.startsWith('/api/')) return route.continue()
    const json = (body: unknown, status = 200) => route.fulfill({ status, json: body })
    if (pathname === '/api/admin/am_i_admin') return json({ is_admin: false })
    if (pathname === '/api/me') {
      return json({ id: 1, login: 'tester', google_id: null, created_at: now, used_storage_bytes: 0 })
    }
    if (pathname === '/api/capability-details') return json({ details })
    if (pathname === '/api/images/external-resize') return json({ available: false, threshold_bytes: 0 })
    if (pathname === '/api/images/capabilities') return json([cap('imggen.flux')])
    if (pathname === '/api/admin/settings') return json({ client_api_token: 'x' })
    if (pathname === '/api/images/jobs') return json([])
    if (pathname === '/api/progress/running') return json({ jobs: [] })
    if (pathname.startsWith('/api/prompts/')) return json({})
    if (pathname === '/api/prompt-placeholders') return json([])
    return route.fulfill({ status: 404, json: { error: 'Not mocked' } })
  })
}

test('workflow defaults become placeholders and unmapped knobs are hidden', async ({ page }) => {
  await mockApi(page, {
    'imggen.flux': {
      fields: {
        'txt2img.steps': { type: 'input', input: { kind: 'numericBounded', min: 1, max: 150 }, default: 28 },
        'txt2img.cfg': { type: 'input', input: { kind: 'numericBounded', min: 0, max: 30 }, default: 3.5 },
      },
    },
  })
  await page.goto('/app/images')
  await page.getByTestId('imggen-advanced-toggle').click()

  await expect(page.getByTestId('imggen-param-steps')).toHaveAttribute('placeholder', '28 (default)')
  await expect(page.getByTestId('imggen-param-cfg')).toHaveAttribute('placeholder', '3.5 (default)')
  await expect(page.getByTestId('imggen-param-denoise')).toHaveCount(0)
  await expect(page.getByTestId('imggen-param-temperature')).toHaveCount(0)
})

test('without details every knob is shown with a generic placeholder', async ({ page }) => {
  await mockApi(page, {})
  await page.goto('/app/images')
  await page.getByTestId('imggen-advanced-toggle').click()

  for (const key of ['steps', 'cfg', 'denoise', 'temperature']) {
    await expect(page.getByTestId(`imggen-param-${key}`)).toHaveAttribute('placeholder', 'default')
  }
})
