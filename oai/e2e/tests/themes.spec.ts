import { expect, test, type APIRequestContext, type Page } from '@playwright/test'

async function register(request: APIRequestContext) {
  const response = await request.post('/api/auth/register', {
    data: {
      login: `themes_${Date.now()}_${Math.random().toString(36).slice(2)}`,
      password: 'password123',
    },
  })
  expect(response.ok()).toBeTruthy()
  return (await response.json()) as { token: string }
}

async function signIn(page: Page, token: string) {
  await page.goto('/login')
  await page.evaluate(value => {
    localStorage.setItem('oai_token', value)
    localStorage.setItem('oai_theme', 'light')
  }, token)
}

const html = (page: Page) =>
  page.evaluate(() => ({
    theme: document.documentElement.dataset.theme,
    dark: document.documentElement.classList.contains('dark'),
    // A transparent <body> (glass themes) shows the wallpaper painted on <html>.
    bg: ((body, root) => (body === 'rgba(0, 0, 0, 0)' ? root : body))(
      getComputedStyle(document.body).backgroundColor,
      getComputedStyle(document.documentElement).backgroundColor,
    ),
  }))

const fixedOverlays = (page: Page) =>
  page.evaluate(() =>
    [document.documentElement, document.body].flatMap(el =>
      (['::before', '::after'] as const).filter(pseudo => {
        const s = getComputedStyle(el, pseudo)
        return s.content !== 'none' && s.content !== 'normal' && s.position === 'fixed'
      }),
    ),
  )

test('theme drop-down switches named themes, keeps .dark in sync and persists', async ({ page, request }) => {
  test.slow()
  const account = await register(request)
  await signIn(page, account.token)
  await page.goto('/app/dashboard')

  expect(await html(page)).toMatchObject({ theme: 'light', dark: false })

  const seen = new Set<string>()
  for (const [id, dark] of [
    ['graphite', true],
    ['midnight', true],
    ['sepia', false],
    ['tangerine', false],
    ['sky', false],
    ['ukraine', false],
    ['amethyst', true],
    ['ember', true],
    ['win98', false],
    ['liquid-glass', false],
    ['hacker-green', true],
    ['hacker-blue', true],
    ['hacker-white', true],
    ['aurora', true],
    ['synthwave', true],
    ['nebula', true],
    ['sherbet', false],
    ['lagoon', false],
    ['liquid-glass-dark', true],
    ['win8-dark', true],
    ['crimson', true],
    ['parry-hotter', false],
    ['aero', false],
    ['material', false],
    ['love', false],
    ['monokai', true],
    ['oai-hub', true],
    ['cyberpunk', true],
    ['minimal-light', false],
    ['minimal-dark', true],
    ['noir', true],
    ['apple-2', true],
    ['oaistation', true],
    ['lgbtq', false],
    ['malevich', false],
    ['fine-art', false],
    ['winxp', false],
    ['win98-dark', true],
    ['magma', true],
    ['abyss', true],
    ['prism', true],
    ['flux', true],
    ['candy-pop', false],
    ['citrus-zing', false],
    ['memphis-pop', false],
    ['hyperpop', true],
    ['arcade-neon', true],
    ['acid-berry', true],
    ['gelato-club', false],
    ['lemon-riviera', false],
    ['velvet-disco', true],
    ['electric-reef', true],
    ['dark', true],
  ] as const) {
    await page.getByTestId('theme-picker').click()
    await expect(page.getByTestId('theme-picker-menu')).toBeVisible()
    await page.getByTestId(`theme-option-${id}`).click()
    await expect(page.getByTestId('theme-picker-menu')).toBeHidden()
    const state = await html(page)
    expect(state).toMatchObject({ theme: id, dark })
    seen.add(state.bg)
  }
  // Every theme paints a different background.
  expect(seen.size).toBe(53)

  await page.getByTestId('theme-picker').click()
  await page.getByTestId('theme-option-electric-reef').click()
  await page.reload()
  expect(await html(page)).toMatchObject({ theme: 'electric-reef', dark: true })
  expect(await page.evaluate(() => localStorage.getItem('oai_theme'))).toBe('electric-reef')
})

test('styled themes change radius, fonts and element looks', async ({ page, request }) => {
  test.slow()
  const account = await register(request)
  await signIn(page, account.token)
  await page.goto('/app/dashboard')
  const look = () =>
    page.evaluate(() => {
      const button = document.querySelector('[data-testid="theme-picker"]')!
      return {
        radius: getComputedStyle(document.documentElement).getPropertyValue('--radius').trim(),
        font: getComputedStyle(document.body).fontFamily,
        buttonRadius: getComputedStyle(button).borderTopLeftRadius,
      }
    })
  await expect(page.getByTestId('theme-picker')).toBeVisible()
  const base = await look()

  for (const [id, expected] of [
    ['win98', { radius: '0rem', font: /Tahoma/, buttonRadius: '0px' }],
    ['liquid-glass', { radius: '1.1rem', font: /apple-system/, buttonRadius: '9999px' }],
    ['hacker-green', { radius: '0rem', font: /monospace/, buttonRadius: '0px' }],
    ['liquid-glass-dark', { radius: '1.1rem', font: /apple-system/, buttonRadius: '9999px' }],
    ['win8-dark', { radius: '0rem', font: /Segoe UI/, buttonRadius: '0px' }],
    ['parry-hotter', { radius: '0.3rem', font: /EB Garamond/, buttonRadius: '3.84px' }],
    ['aero', { radius: '0.4rem', font: /Segoe UI/, buttonRadius: '5.12px' }],
    ['material', { radius: '0.25rem', font: /Roboto/, buttonRadius: '3.2px' }],
    ['love', { radius: '1rem', font: /Geist/, buttonRadius: '9999px' }],
    ['monokai', { radius: '0.25rem', font: /Geist/, buttonRadius: '3.2px' }],
    ['oai-hub', { radius: '0.25rem', font: /Arial/, buttonRadius: '3.2px' }],
    ['cyberpunk', { radius: '0rem', font: /Chakra Petch/, buttonRadius: '0px' }],
    ['minimal-light', { radius: '0.375rem', font: /Inter/, buttonRadius: '4.8px' }],
    ['minimal-dark', { radius: '0.375rem', font: /Inter/, buttonRadius: '4.8px' }],
    ['noir', { radius: '0.125rem', font: /Geist/, buttonRadius: '1.6px' }],
    ['apple-2', { radius: '0rem', font: /IBM Plex Mono/, buttonRadius: '0px' }],
    ['oaistation', { radius: '0.5rem', font: /M PLUS 1p/, buttonRadius: '6.4px' }],
    ['lgbtq', { radius: '0.8rem', font: /Nunito/, buttonRadius: '10.24px' }],
    ['malevich', { radius: '0rem', font: /Jost/, buttonRadius: '0px' }],
    ['fine-art', { radius: '0.15rem', font: /Geist/, buttonRadius: '1.92px' }],
    ['winxp', { radius: '0.3rem', font: /Tahoma/, buttonRadius: '3.84px' }],
    ['win98-dark', { radius: '0rem', font: /Tahoma/, buttonRadius: '0px' }],
    ['magma', { radius: '0.9rem', font: /Geist/, buttonRadius: '11.52px' }],
    ['flux', { radius: '0.75rem', font: /Geist/, buttonRadius: '9.6px' }],
    ['candy-pop', { radius: '1.15rem', font: /Nunito/, buttonRadius: '9999px' }],
    ['citrus-zing', { radius: '1rem', font: /Fredoka/, buttonRadius: '12px' }],
    ['memphis-pop', { radius: '0.75rem', font: /Bricolage Grotesque/, buttonRadius: '9.6px' }],
    ['hyperpop', { radius: '1.05rem', font: /Nunito/, buttonRadius: '9999px' }],
    ['arcade-neon', { radius: '0.5rem', font: /Chakra Petch/, buttonRadius: '6.4px' }],
    ['acid-berry', { radius: '0.95rem', font: /Bricolage Grotesque/, buttonRadius: '12px' }],
    ['gelato-club', { radius: '1.15rem', font: /Nunito/, buttonRadius: '12px' }],
    ['lemon-riviera', { radius: '0.65rem', font: /Geist/, buttonRadius: '8.32px' }],
    ['velvet-disco', { radius: '0.8rem', font: /Bricolage Grotesque/, buttonRadius: '10.24px' }],
    ['electric-reef', { radius: '0.5rem', font: /Inter/, buttonRadius: '6.4px' }],
  ] as const) {
    await page.getByTestId('theme-picker').click()
    await page.getByTestId(`theme-option-${id}`).click()
    await expect(page.getByTestId('theme-picker-menu')).toBeHidden()
    const state = await look()
    expect(state.radius).toBe(expected.radius)
    expect(state.font).toMatch(expected.font)
    expect(state.buttonRadius).toBe(expected.buttonRadius)
    expect(await fixedOverlays(page), `${id} overlays content`).toEqual([])
  }

  // No remaining styled theme may lay a full-screen overlay over content: it would tint generated images.
  for (const id of ['hacker-blue', 'hacker-white', 'aurora', 'synthwave', 'nebula', 'sherbet', 'lagoon', 'crimson', 'abyss', 'prism']) {
    await page.getByTestId('theme-picker').click()
    await page.getByTestId(`theme-option-${id}`).click()
    await expect(page.getByTestId('theme-picker-menu')).toBeHidden()
    expect(await fixedOverlays(page), `${id} overlays content`).toEqual([])
  }

  // Back to a plain palette theme: the styled overrides are gone.
  await page.getByTestId('theme-picker').click()
  await page.getByTestId('theme-option-light').click()
  await expect(page.getByTestId('theme-picker-menu')).toBeHidden()
  expect(await look()).toEqual(base)
})

for (const [status, phase] of [['running', 'determinate'], ['pending', 'indeterminate']] as const) {
  test(`dopamine themes customize ${phase} job progress bars and honor reduced motion`, async ({ page }) => {
    const clock = new Date()
    await page.clock.setFixedTime(clock)
    const now = new Date(clock.getTime() - 4_000).toISOString()
    const png = Buffer.from(
      'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==',
      'base64',
    )
    let started = false
    const job = () => ({
      job_id: 'job-1',
      status,
      capability: 'onnx.bgremove.birefnet-general',
      model: 'birefnet-general',
      input_image_id: '100',
      output_image_id: null,
      input_image: {
        image_id: '100', filename: 'hero.png', content_type: 'image/png', width: 64, height: 64,
        size_bytes: 68, rescaled: false, reencoded: false, direction: 'input',
      },
      output_image: null,
      options: {
        format: 'png', background: 'transparent', crop: false, padding: 0,
        refine_foreground: true, alpha_threshold: null, quality: null,
      },
      foreground_ratio: null,
      stage: status === 'running' ? 'Processing' : null,
      error: null,
      offload_cap: 'onnx.bgremove.birefnet-general',
      offload_task_id: 't-1',
      started_at: status === 'running' ? now : null,
      typical_runtime_seconds: 10,
      created_at: now,
      updated_at: now,
    })

    await page.addInitScript(() => {
      localStorage.setItem('oai_token', 'test-token')
      localStorage.setItem('oai_theme', 'candy-pop')
    })
    await page.route('**/api/**', async route => {
      const { pathname } = new URL(route.request().url())
      if (!pathname.startsWith('/api/')) return route.continue()
      const method = route.request().method()
      const json = (body: unknown, statusCode = 200) => route.fulfill({ status: statusCode, json: body })
      if (pathname === '/api/admin/am_i_admin') return json({ is_admin: false })
      if (pathname === '/api/me') {
        return json({ id: 1, login: 'tester', google_id: null, created_at: now, used_storage_bytes: 0 })
      }
      if (pathname === '/api/progress/running') return json({ jobs: [] })
      if (pathname === '/api/bg-remover/capabilities') {
        return json({
          capabilities: [{ base: 'onnx.bgremove.birefnet-general', model: 'birefnet-general', raw: 'onnx.bgremove.birefnet-general' }],
          default_model: 'birefnet-general',
        })
      }
      if (pathname === '/api/images/upload' && method === 'POST') {
        return json({ image_id: '100', filename: 'hero.png', content_type: 'image/png', width: 64, height: 64, size_bytes: 68, rescaled: false, reencoded: false })
      }
      if (pathname === '/api/bg-remover/jobs' && method === 'POST') {
        started = true
        return json({ job_id: 'job-1', status: 'submitted' }, 201)
      }
      if (pathname === '/api/bg-remover/jobs' && method === 'GET') {
        return json(started ? [job()] : [])
      }
      if (/^\/api\/bg-remover\/jobs\/job-1(\/poll)?$/.test(pathname)) {
        return json(job())
      }
      if (pathname.startsWith('/api/images/files/')) {
        return route.fulfill({ status: 200, contentType: 'image/png', body: png })
      }
      return json({})
    })

    await page.goto('/app/bg-remover')
    await page.getByTestId('bgremover-input-file-input').setInputFiles([{ name: 'hero.png', mimeType: 'image/png', buffer: png }])
    await page.getByTestId('bgremover-submit').click()

    const bar = page.getByTestId('imggen-progress-bar')
    await expect(bar).toHaveAttribute('data-progress-phase', phase)

    for (const [id, expectedHeight, expectedAnim] of [
      ['candy-pop', '16px', 'dp-candy-barber'],
      ['citrus-zing', '16px', 'dp-citrus-fizz'],
      ['memphis-pop', '18px', 'dp-memphis-march'],
      ['hyperpop', '16px', 'dp-hyper-beam'],
      ['arcade-neon', '18px', 'dp-arcade-glint'],
      ['acid-berry', '16px', 'dp-berry-flow'],
      ['gelato-club', '12px', 'dopamine-brights-shimmer'],
      ['lemon-riviera', '12px', 'dopamine-brights-shimmer'],
      ['velvet-disco', '12px', 'dopamine-brights-shimmer'],
      ['electric-reef', '12px', 'dopamine-brights-shimmer'],
    ] as const) {
      await page.getByTestId('theme-picker').click()
      await page.getByTestId(`theme-option-${id}`).click()
      await expect(page.getByTestId('theme-picker-menu')).toBeHidden()

      const look = await bar.evaluate(el => {
        const track = el.querySelector<HTMLElement>('[data-slot="job-progress-track"]')!
        const inner = el.querySelector<HTMLElement>('[data-slot="job-progress-fill"], [data-slot="job-progress-sweep"]')!
        return {
          height: getComputedStyle(track).height,
          anim: getComputedStyle(inner).animationName,
          bg: getComputedStyle(inner).backgroundImage,
        }
      })
      expect(look.height, `${id} track height`).toBe(expectedHeight)
      expect(look.anim, `${id} animation`).toBe(expectedAnim)
      expect(look.bg, `${id} gradient`).toContain('gradient')
    }

    await page.emulateMedia({ reducedMotion: 'reduce' })
    const reducedAnim = await bar.evaluate(el =>
      getComputedStyle(el.querySelector<HTMLElement>('[data-slot="job-progress-fill"], [data-slot="job-progress-sweep"]')!).animationName,
    )
    expect(reducedAnim).toBe('none')
  })
}

test('theme list stays on screen and scrolls on a short viewport', async ({ page, request }) => {
  const account = await register(request)
  await signIn(page, account.token)
  await page.setViewportSize({ width: 390, height: 500 })
  await page.goto('/app/dashboard')

  await page.getByTestId('theme-picker').click()
  const menu = page.getByTestId('theme-picker-menu')
  await expect(menu).toBeVisible()
  const box = await menu.evaluate(el => {
    const r = el.getBoundingClientRect()
    return { top: r.top, bottom: r.bottom, left: r.left, right: r.right, scrolls: el.scrollHeight > el.clientHeight }
  })
  expect(box.top).toBeGreaterThanOrEqual(0)
  expect(box.left).toBeGreaterThanOrEqual(0)
  expect(box.bottom).toBeLessThanOrEqual(500)
  expect(box.right).toBeLessThanOrEqual(390)
  expect(box.scrolls).toBe(true)

  // The last theme is reachable by scrolling the menu.
  const last = menu.locator('[data-testid^="theme-option-"]').last()
  const lastId = (await last.getAttribute('data-testid'))!.replace('theme-option-', '')
  await last.scrollIntoViewIfNeeded()
  await last.click()
  await expect(menu).toBeHidden()
  expect((await html(page)).theme).toBe(lastId)
})

test('unknown stored theme falls back to a valid one', async ({ page, request }) => {
  const account = await register(request)
  await signIn(page, account.token)
  await page.evaluate(() => localStorage.setItem('oai_theme', 'no-such-theme'))
  await page.goto('/app/dashboard')
  expect(['light', 'dark']).toContain((await html(page)).theme)
})
