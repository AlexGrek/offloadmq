import { expect, test, type Page } from '@playwright/test'

/**
 * Prompt Studio (`/app/prompt-studio`): Enter adds a newline, Ctrl/⌘+Enter sends,
 * the example prompt is rendered through the message template into a preview,
 * the first send creates a `kind: prompt_studio` chat, replies offer "Use as prompt"
 * and the "another one" quick reply, and Image Generation / Describe Image open the
 * studio with their prompt. Fully mocked — no backend needed.
 */

const now = '2026-11-13T12:00:00Z'
const TEMPLATE = 'Here is the prompt example, generate something similar: {prompt}'
const REPLY_PROMPT = 'A neon fox in a rainy alley, cinematic rim light'

type Captured = {
  createdChats: Record<string, unknown>[]
  wsChats: { content: string; chat_id: string; max_wait_secs?: number; timeout_secs?: number; runtime_secs?: number }[]
  recentPrompts: { bucket: string; content: string }[]
  imageJobs: Record<string, unknown>[]
  /** What `GET /api/chats/{id}/messages` returns. */
  restMessages: Record<string, unknown>[]
  /** When true the socket reports queued + "starting" progress but never the result. */
  holdResults: boolean
  /** When set, every turn fails with this error (`task:failed`). */
  failWith: string | null
  /** Tasks requested through `POST /api/debug/offload_poll`. */
  debugPolls: { cap: string; id: string }[]
}

const defaultReply = (n: number) => '```\n' + REPLY_PROMPT + (n > 1 ? ` #${n}` : '') + '\n```'

async function mockApi(page: Page, reply: (n: number) => string = defaultReply): Promise<Captured> {
  const captured: Captured = {
    createdChats: [],
    wsChats: [],
    recentPrompts: [],
    imageJobs: [],
    restMessages: [],
    holdResults: false,
    failWith: null,
    debugPolls: [],
  }

  await page.addInitScript(() => localStorage.setItem('oai_token', 'test-token'))
  await page.routeWebSocket(/\/api\/ws\/chat/, ws => {
    ws.send(JSON.stringify({ type: 'hello', user_id: '1' }))
    ws.onMessage(raw => {
      const msg = JSON.parse(String(raw))
      if (msg.type === 'list_capabilities') {
        ws.send(JSON.stringify({
          type: 'capabilities',
          req_id: msg.req_id,
          capabilities: [
            { base: 'llm.artist', tags: ['vision'], raw: 'llm.artist[vision]', online: true, last_available_at: now, usage_count: 1 },
          ],
        }))
      }
      if (msg.type === 'chat') {
        captured.wsChats.push(msg)
        const n = captured.wsChats.length
        ws.send(JSON.stringify({ type: 'task:queued', req_id: msg.req_id, cap: 'llm.artist', id: `t${n}` }))
        if (captured.holdResults) {
          ws.send(JSON.stringify({
            type: 'task:progress', req_id: msg.req_id, cap: 'llm.artist', id: `t${n}`, status: 'running', stage: 'starting',
          }))
          return
        }
        if (captured.failWith) {
          ws.send(JSON.stringify({
            type: 'task:failed', req_id: msg.req_id, cap: 'llm.artist', id: `t${n}`, error: captured.failWith,
          }))
          return
        }
        ws.send(JSON.stringify({ type: 'task:result', req_id: msg.req_id, text: reply(n) }))
      }
    })
  })

  await page.route('**/api/**', async route => {
    const { pathname, searchParams } = new URL(route.request().url())
    if (!pathname.startsWith('/api/')) return route.continue()
    const method = route.request().method()
    const json = (body: unknown, status = 200) => route.fulfill({ status, json: body })

    if (pathname === '/api/me') {
      return json({ id: 1, login: 'tester', google_id: null, created_at: now, used_storage_bytes: 0 })
    }
    if (pathname === '/api/admin/am_i_admin') return json({ is_admin: false })
    if (pathname === '/api/chats' && method === 'GET') {
      expect(searchParams.get('kind')).toBe('prompt_studio')
      return json(captured.createdChats.map((body, i) => ({
        id: `studio-${i + 1}`, title: 'Lighthouse', system_prompt: 'x', last_model: 'llm.artist',
        kind: body.kind, created_at: now, updated_at: now,
      })))
    }
    if (pathname === '/api/chats' && method === 'POST') {
      const body = route.request().postDataJSON() as Record<string, unknown>
      captured.createdChats.push(body)
      return json({
        id: 'studio-1',
        title: '',
        system_prompt: body.system_prompt ?? 'default',
        last_model: body.last_model ?? null,
        kind: body.kind,
        created_at: now,
        updated_at: now,
      }, 201)
    }
    if (/^\/api\/chats\/[^/]+\/messages$/.test(pathname)) return json(captured.restMessages)
    const recent = /^\/api\/prompts\/([^/]+)\/recent$/.exec(pathname)
    if (recent && method === 'POST') {
      const { content } = route.request().postDataJSON() as { content: string }
      captured.recentPrompts.push({ bucket: recent[1], content })
      return json({ id: 'p1', content })
    }
    if (pathname.startsWith('/api/prompts/')) return json({ items: [], next_cursor: null })

    // Image Generation (target of "Use as prompt", source of the studio button).
    if (pathname === '/api/images/external-resize') return json({ available: false, threshold_bytes: 0 })
    if (pathname === '/api/images/capabilities') {
      return json([
        { base: 'imggen.flux', tags: ['txt2img'], raw: 'imggen.flux[txt2img]', online: true, last_available_at: now, usage_count: 0 },
      ])
    }
    if (pathname === '/api/images/jobs' && method === 'GET') return json([])
    if (pathname === '/api/images/jobs' && method === 'POST') {
      captured.imageJobs.push(route.request().postDataJSON() as Record<string, unknown>)
      return json({ job_id: `image-${captured.imageJobs.length}`, status: 'submitted' })
    }
    if (pathname === '/api/images/stash') return json([])
    if (pathname === '/api/prompt-placeholders') return json([])
    if (pathname === '/api/progress/running') return json({ jobs: [] })
    if (pathname === '/api/debug/offload_poll' && method === 'POST') {
      const task = route.request().postDataJSON() as { cap: string; id: string }
      captured.debugPolls.push(task)
      return json({ id: task, status: 'failed', output: null, log: null })
    }
    return json({ error: 'Not mocked' }, 404)
  })
  return captured
}

test('Enter adds a newline; Ctrl+Enter sends and creates a prompt_studio session', async ({ page }) => {
  const captured = await mockApi(page)
  await page.goto('/app/prompt-studio')
  await expect(page.getByTestId('prompt-studio-setup')).toBeVisible()

  const input = page.getByTestId('chat-input')
  await expect(input).toBeEnabled()
  await input.fill('first line')
  await expect(page.getByTestId('send-btn')).toBeEnabled()
  await input.press('Enter')
  await input.pressSequentially('second line')
  await expect(input).toHaveValue('first line\nsecond line')
  expect(captured.wsChats).toHaveLength(0)

  await input.press('Control+Enter')
  await expect.poll(() => captured.wsChats.length).toBe(1)
  expect(captured.wsChats[0]).toMatchObject({ content: 'first line\nsecond line', chat_id: 'studio-1' })
  expect(captured.wsChats[0]).not.toHaveProperty('max_wait_secs')
  expect(captured.wsChats[0]).not.toHaveProperty('timeout_secs')
  expect(captured.createdChats[0]).toMatchObject({ kind: 'prompt_studio', last_model: 'llm.artist' })
  expect(String(captured.createdChats[0].system_prompt)).toContain('prompt engineer')
  await expect(input).toHaveValue('')
  // No example: the session is named after the message template.
  expect(captured.createdChats[0].title).toBe(TEMPLATE)
  // Freeform first message — no template was used, so none is recorded.
  expect(captured.recentPrompts.filter(p => p.bucket === 'prompt-studio-user')).toHaveLength(0)
})

test('no first-message preview; session is titled by the example; replies offer another-one and Use as prompt', async ({ page }) => {
  const captured = await mockApi(page)
  await page.goto('/app/prompt-studio')

  // During setup the message box lives inside the form — no separate chat bar.
  await expect(page.getByTestId('chat-input')).toHaveCount(1)
  await expect(page.getByTestId('prompt-studio-setup').getByTestId('chat-input')).toBeVisible()
  await expect(page.getByText('First message', { exact: true })).toHaveCount(0)

  await page.getByTestId('prompt-studio-example').fill('a red fox at dawn')
  const input = page.getByTestId('chat-input')
  // Typing the example does not mirror into the message box.
  await expect(input).toHaveValue('')

  await page.getByTestId('prompt-studio-template').fill('Riff on: {prompt}')

  // Extra text in the message box is appended to the rendered message.
  await input.fill('Make it moodier.')
  await page.getByTestId('send-btn').click()
  await expect.poll(() => captured.wsChats.length).toBe(1)
  expect(captured.wsChats[0].content).toBe('Riff on: a red fox at dawn\n\nMake it moodier.')
  // The session is named after the example prompt, not the (near-identical) first message.
  expect(captured.createdChats[0].title).toBe('a red fox at dawn')
  // After the first message the composer moves to the chat bar and setup disappears.
  await expect(page.getByTestId('prompt-studio-setup')).toHaveCount(0)
  await expect(input).toHaveValue('')
  await expect
    .poll(() => captured.recentPrompts)
    .toContainEqual({ bucket: 'prompt-studio-user', content: 'Riff on: {prompt}' })

  await expect(page.getByTestId('prompt-studio-use-as-prompt')).toHaveCount(1)
  await page.getByTestId('prompt-studio-another').click()
  await expect.poll(() => captured.wsChats.length).toBe(2)
  expect(captured.wsChats[1]).toMatchObject({ content: 'Good, now create another one', chat_id: 'studio-1' })
  await expect(page.getByTestId('prompt-studio-use-as-prompt')).toHaveCount(2)

  await page.getByTestId('prompt-studio-use-as-prompt').last().click()
  await expect(page).toHaveURL(/\/app\/images$/)
  await expect(page.getByTestId('imggen-prompt')).toHaveValue(`${REPLY_PROMPT} #2`)
})

test('Image Generation opens Prompt Studio with its prompt as the example', async ({ page }) => {
  await mockApi(page)
  await page.goto('/app/images')
  await page.getByTestId('imggen-prompt').fill('a castle made of glass')
  await page.getByTestId('imggen-prompt-studio-open').click()

  await expect(page).toHaveURL(/\/app\/prompt-studio$/)
  await expect(page.getByTestId('prompt-studio-example')).toHaveValue('a castle made of glass')
})

test('Describe Image opens Prompt Studio with the description as the example', async ({ page }) => {
  await mockApi(page)
  const description = 'A lighthouse on a cliff during a violet storm.'
  const job = {
    job_id: 'describe-1',
    status: 'completed',
    prompt: 'Describe this image',
    capability: 'llm.vision',
    input_image_id: null,
    result: description,
    stage: null,
    error: null,
    offload_cap: null,
    offload_task_id: null,
    created_at: now,
    updated_at: now,
  }
  await page.route('**/api/describe/**', route => {
    const { pathname } = new URL(route.request().url())
    if (pathname === '/api/describe/jobs') return route.fulfill({ json: [job] })
    if (pathname === '/api/describe/jobs/describe-1') return route.fulfill({ json: job })
    if (pathname === '/api/describe/capabilities') return route.fulfill({ json: { capabilities: [] } })
    return route.fulfill({ status: 404, json: { error: 'Not mocked' } })
  })

  await page.goto('/app/describe')
  await page.getByTestId('describe-item-describe-1').click()
  await page.getByTestId('describe-prompt-studio-open').click()

  await expect(page).toHaveURL(/\/app\/prompt-studio$/)
  await expect(page.getByTestId('prompt-studio-example')).toHaveValue(description)
})

async function startSession(page: Page, captured: Captured) {
  await page.goto('/app/prompt-studio')
  await page.getByTestId('chat-input').fill('Give me a prompt')
  await page.getByTestId('send-btn').click()
  await expect.poll(() => captured.wsChats.length).toBe(1)
}

test('every reply has Generate / Edit / Mix / Use; Generate opens the quick dialog without focusing the prompt', async ({ page }) => {
  const captured = await mockApi(page)
  await startSession(page, captured)

  await expect(page.getByTestId('prompt-studio-generate')).toBeVisible()
  await expect(page.getByTestId('prompt-studio-edit')).toBeVisible()
  await expect(page.getByTestId('prompt-studio-mix')).toBeVisible()
  await expect(page.getByTestId('prompt-studio-use-as-prompt')).toBeVisible()
  // The user's own message gets the same actions.
  await expect(page.getByTestId('prompt-studio-user-generate')).toBeVisible()
  await expect(page.getByTestId('prompt-studio-user-mix')).toBeVisible()

  await page.getByTestId('prompt-studio-generate').click()
  await expect(page.getByTestId('prompt-studio-generate-dialog')).toBeVisible()
  const promptField = page.getByTestId('prompt-studio-generate-prompt')
  await expect(promptField).toHaveValue(REPLY_PROMPT)
  await expect(promptField).not.toBeFocused()
  await expect(page.getByTestId('prompt-studio-generate-model')).toHaveValue('imggen.flux')
  await page.getByTestId('prompt-studio-generate-size-1920x1080').click()
  await page.getByTestId('prompt-studio-generate-submit').click()

  await expect.poll(() => captured.imageJobs.length).toBe(1)
  expect(captured.imageJobs[0]).toMatchObject({
    capability: 'imggen.flux',
    prompt: REPLY_PROMPT,
    width: 1920,
    height: 1080,
    workflow: 'txt2img',
  })
  await expect(page.getByTestId('prompt-studio-generate-dialog')).toBeHidden()
  await expect(page).toHaveURL(/\/app\/prompt-studio$/)
})

test('prompt editor: highlight, delete and edit sentences, then generate at a picked size', async ({ page }) => {
  const reply = 'A lone lighthouse on a cliff. Violet storm clouds swirl above. Shot on 35mm film.'
  const captured = await mockApi(page, () => reply)
  await startSession(page, captured)

  await page.getByTestId('prompt-studio-edit').click()
  const editor = page.getByTestId('prompt-editor')
  await expect(editor).toBeVisible()
  await expect(editor.locator('[data-segment]')).toHaveCount(3)
  await expect(page.getByTestId('prompt-editor-segment-1')).toHaveText('Violet storm clouds swirl above.')

  // Click selects (toolbar appears), Delete removes the sentence.
  await page.getByTestId('prompt-editor-segment-1').click()
  await expect(page.getByTestId('prompt-editor-segment-1')).toHaveAttribute('aria-pressed', 'true')
  await page.getByTestId('prompt-editor-segment-delete').click()
  await expect(editor.locator('[data-segment]')).toHaveCount(2)
  await expect(page.getByTestId('prompt-editor-segment-1')).toHaveText('Shot on 35mm film.')
  // The next sentence is selected, so Delete can be pressed repeatedly.
  await expect(page.getByTestId('prompt-editor-segment-1')).toHaveAttribute('aria-pressed', 'true')

  // Undo brings it back; redo removes it again.
  await page.getByTestId('prompt-editor-undo').click()
  await expect(editor.locator('[data-segment]')).toHaveCount(3)
  await page.getByTestId('prompt-editor-redo').click()
  await expect(editor.locator('[data-segment]')).toHaveCount(2)

  // Edit in place: select, Edit, type, Enter.
  await page.getByTestId('prompt-editor-segment-0').click()
  await page.getByTestId('prompt-editor-segment-edit').click()
  const input = page.getByTestId('prompt-editor-segment-input')
  await expect(input).toBeVisible()
  await input.fill('A lone lighthouse on a basalt cliff at dusk.')
  await input.press('Enter')
  await expect(page.getByTestId('prompt-editor-segment-0')).toHaveText('A lone lighthouse on a basalt cliff at dusk.')

  // Add a sentence at the end.
  await page.getByTestId('prompt-editor-add').click()
  await page.getByTestId('prompt-editor-segment-input').fill('Heavy grain')
  await page.getByTestId('prompt-editor-segment-save').click()
  const edited = 'A lone lighthouse on a basalt cliff at dusk. Shot on 35mm film. Heavy grain'
  await expect(editor.locator('[data-segment]')).toHaveText([
    'A lone lighthouse on a basalt cliff at dusk.',
    'Shot on 35mm film.',
    'Heavy grain',
  ])

  // Phrase mode splits on commas too.
  await page.getByTestId('prompt-editor-mode-phrase').click()
  await expect(page.getByTestId('prompt-editor-stats')).toContainText('3 phrases')
  await page.getByTestId('prompt-editor-mode-sentence').click()

  // Pick a size and generate right away; the editor stays open.
  await page.getByTestId('prompt-editor-size-1024x1536').click()
  await expect(page.getByTestId('prompt-editor-model')).toHaveValue('imggen.flux')
  await page.getByTestId('prompt-editor-generate').click()
  await expect.poll(() => captured.imageJobs.length).toBe(1)
  expect(captured.imageJobs[0]).toMatchObject({ prompt: edited, width: 1024, height: 1536, workflow: 'txt2img' })
  await expect(page.getByTestId('prompt-editor-notice')).toContainText('Started 1 image')
  await expect(editor).toBeVisible()

  // Use hands the edited prompt to Image Generation.
  await page.getByTestId('prompt-editor-use').click()
  await expect(page).toHaveURL(/\/app\/images$/)
  await expect(page.getByTestId('imggen-prompt')).toHaveValue(edited)
  await expect(page.getByTestId('imggen-width')).toHaveValue('1024')
  await expect(page.getByTestId('imggen-height')).toHaveValue('1536')
})

test('example prompt can be edited in the prompt editor and applied back', async ({ page }) => {
  await mockApi(page)
  await page.goto('/app/prompt-studio')
  await expect(page.getByTestId('prompt-studio-example-edit')).toBeDisabled()
  await page.getByTestId('prompt-studio-example').fill('a red fox at dawn, golden light, oil painting')

  await page.getByTestId('prompt-studio-example-edit').click()
  await page.getByTestId('prompt-editor-mode-phrase').click()
  await page.getByTestId('prompt-editor-segment-2').click()
  // Keyboard: Delete removes the selected phrase.
  await page.keyboard.press('Delete')
  await page.getByTestId('prompt-editor-apply').click()
  await expect(page.getByTestId('prompt-editor')).toBeHidden()

  await expect(page.getByTestId('prompt-studio-example')).toHaveValue('a red fox at dawn, golden light')
})

test('replaces or adds matching sentence regions from starred and recent prompts', async ({ page }) => {
  const [a, b, c, d] = ['A teahouse, in fog.', 'A paper lantern glows.', 'The rain settles.', 'Shot at f/1.8.']
  const [v, w, x, y, z] = ['A lighthouse, at dusk.', 'Waves crash!', 'A storm rolls in.', 'A gull circles.', 'Long exposure']
  const original = [a, b, c, d]
  await mockApi(page)
  await page.route('**/api/prompts/imggen-prompt/entries?*', route => {
    const kind = new URL(route.request().url()).searchParams.get('kind')
    return route.fulfill({
      json: {
        items: [[v, w, x, y, z].join(' '), 'Soft light'].map((content, index) => ({
          id: `${kind}-${index}`, kind, content,
          created_at: now, last_used_at: now, updated_at: now, preview_version: null,
        })),
        next_cursor: null,
      },
    })
  })

  await page.goto('/app/prompt-studio')
  await page.getByTestId('prompt-studio-example').fill(original.join(' '))
  await page.getByTestId('prompt-studio-example-edit').click()
  const segments = page.getByTestId('prompt-editor').locator('[data-segment]')
  const drawer = page.getByTestId('prompt-library-drawer')
  const mixes = [
    { position: 'start', kind: 'starred', replace: [v, b, c, d], add: [a, v, b, c, d] },
    { position: 'middle', kind: 'recent', replace: [a, x, c, d], add: [a, b, x, c, d] },
    { position: 'end', kind: 'starred', replace: [a, b, c, z], add: [a, b, c, d, z] },
    { position: 'first-half', kind: 'recent', replace: [v, w, c, d], add: [a, v, b, w, x, c, d] },
    { position: 'second-half', kind: 'starred', replace: [a, b, y, z], add: [a, b, c, y, d, z] },
  ]

  async function pickMix(kind: string, position: string, source: RegExp) {
    await page.getByTestId('prompt-editor-mix-add').click()
    await drawer.getByTestId(`prompt-tab-${kind}`).click()
    await drawer.getByRole('button', { name: source }).click()
    await expect(drawer).toBeHidden()
    await page.getByTestId('prompt-editor-mix-position').selectOption(position)
  }

  for (const mix of mixes) {
    for (const mode of ['replace', 'add'] as const) {
      // Mixing uses sentences even when the display is in phrase mode.
      await page.getByTestId('prompt-editor-mode-phrase').click()
      await pickMix(mix.kind, mix.position, /A lighthouse/)
      await page.getByRole('button', { name: mode === 'replace' ? 'Replace sentences' : 'Add sentences', exact: true }).click()
      await page.getByTestId('prompt-editor-mode-sentence').click()
      await expect(segments).toHaveText(mix[mode])
      await page.getByTestId('prompt-editor-undo').click()
      await expect(segments).toHaveText(original)
    }
  }

  // A short source fills only the first slot and stays separate without punctuation.
  for (let i = 0; i < 2; i++) {
    await pickMix('starred', 'first-half', /Soft light/)
    await page.getByRole('button', { name: 'Replace sentences', exact: true }).click()
    await expect(segments).toHaveText(['Soft light', b, c, d])
  }
  await page.getByTestId('prompt-editor-apply').click()
  await expect(page.getByTestId('prompt-studio-example')).toHaveValue(`Soft light\n${[b, c, d].join(' ')}`)
})

test('mixes directly from a reply without opening Edit, including Describe image prompts', async ({ page }) => {
  const reply = 'A teahouse in fog. A paper lantern glows. Shot at f/1.8.'
  const describeCompleted = 'A glass conservatory at dusk. Emerald ferns shimmer. Kodak Portra 400.'
  const captured = await mockApi(page, () => reply)
  await page.route('**/api/describe/jobs', route =>
    route.fulfill({
      json: [
        {
          job_id: 'desc-done',
          status: 'completed',
          prompt: 'Describe this image',
          capability: 'llm.vision',
          input_image_id: null,
          result: describeCompleted,
          stage: null,
          error: null,
          offload_cap: null,
          offload_task_id: null,
          created_at: now,
          updated_at: now,
        },
        {
          job_id: 'desc-pending',
          status: 'running',
          prompt: 'Describe this image',
          capability: 'llm.vision',
          input_image_id: null,
          result: null,
          stage: null,
          error: null,
          offload_cap: null,
          offload_task_id: null,
          created_at: now,
          updated_at: now,
        },
      ],
    }),
  )

  await startSession(page, captured)

  // Mix directly from the reply action row without opening the Prompt Editor.
  await page.getByTestId('prompt-studio-mix').click()
  const drawer = page.getByTestId('prompt-library-drawer')
  await expect(drawer).toBeVisible()
  await drawer.getByTestId('prompt-tab-describe').click()
  await expect(drawer.getByTestId('prompt-describe-desc-done')).toBeVisible()
  await expect(drawer.getByTestId('prompt-describe-desc-pending')).toHaveCount(0)
  await drawer.getByTestId('prompt-search').fill('conservatory')
  await drawer.getByTestId('prompt-describe-desc-done').getByRole('button', { name: /glass conservatory/ }).click()
  await expect(drawer).toBeHidden()
  await expect(page.getByTestId('prompt-editor')).toHaveCount(0)

  await page.getByTestId('prompt-studio-mix-position').selectOption('middle')
  await page.getByTestId('prompt-studio-mix-apply').click()

  const expectedFirst = 'A teahouse in fog. Emerald ferns shimmer. Shot at f/1.8.'
  await expect(page.getByTestId('prompt-studio-mixed-prompt')).toContainText(expectedFirst)

  // Mix a second time on top of the mixed prompt, then verify Undo and Reset.
  await page.getByTestId('prompt-studio-mix').click()
  await drawer.getByTestId('prompt-tab-describe').click()
  await drawer.getByTestId('prompt-describe-desc-done').getByRole('button', { name: /glass conservatory/ }).click()
  await page.getByTestId('prompt-studio-mix-position').selectOption('end')
  await page.getByTestId('prompt-studio-mix-insert').click()
  const expectedSecond = 'A teahouse in fog. Emerald ferns shimmer. Shot at f/1.8. Kodak Portra 400.'
  await expect(page.getByTestId('prompt-studio-mixed-prompt')).toContainText(expectedSecond)

  // Generate uses the mixed prompt directly without ever opening Edit.
  await page.getByTestId('prompt-studio-generate').click()
  await expect(page.getByTestId('prompt-studio-generate-prompt')).toHaveValue(expectedSecond)
  await page.getByTestId('prompt-studio-generate-submit').click()
  await expect.poll(() => captured.imageJobs.length).toBe(1)
  expect(captured.imageJobs[0]).toMatchObject({ prompt: expectedSecond })

  // Undo steps back to the first mix; Reset restores the unmixed reply.
  await page.getByTestId('prompt-studio-mix-undo').click()
  await expect(page.getByTestId('prompt-studio-mixed-prompt')).toContainText(expectedFirst)
  await page.getByTestId('prompt-studio-mix-undo').click()
  await expect(page.getByTestId('prompt-studio-mixed-prompt')).toHaveCount(0)
})

test('setup example prompt can pick and mix Describe image prompts directly outside Edit', async ({ page }) => {
  await mockApi(page)
  const describeA = 'A lone sailboat on calm water. Golden sunrise reflects on waves.'
  const describeB = 'A misty pine forest. Soft amber lanterns line the trail.'
  await page.route('**/api/describe/jobs', route =>
    route.fulfill({
      json: [
        {
          job_id: 'desc-a',
          status: 'completed',
          prompt: 'Describe',
          capability: 'llm.vision',
          input_image_id: null,
          result: describeA,
          stage: null,
          error: null,
          offload_cap: null,
          offload_task_id: null,
          created_at: now,
          updated_at: now,
        },
        {
          job_id: 'desc-b',
          status: 'completed',
          prompt: 'Describe',
          capability: 'llm.vision',
          input_image_id: null,
          result: describeB,
          stage: null,
          error: null,
          offload_cap: null,
          offload_task_id: null,
          created_at: now,
          updated_at: now,
        },
      ],
    }),
  )

  await page.goto('/app/prompt-studio')
  await expect(page.getByTestId('prompt-studio-example-mix')).toBeDisabled()

  // Pick the initial example prompt from Describe image via the textarea library button.
  const exampleBox = page.getByTestId('prompt-studio-example').locator('..')
  await exampleBox.getByTestId('prompt-list-open').click()
  const drawer = page.getByTestId('prompt-library-drawer')
  await drawer.getByTestId('prompt-tab-describe').click()
  await drawer.getByTestId('prompt-describe-desc-a').getByRole('button', { name: /lone sailboat/ }).click()
  await expect(page.getByTestId('prompt-studio-example')).toHaveValue(describeA)

  // Mix another Describe image prompt straight into the example without opening Edit.
  await page.getByTestId('prompt-studio-example-mix').click()
  await drawer.getByTestId('prompt-tab-describe').click()
  await drawer.getByTestId('prompt-describe-desc-b').getByRole('button', { name: /misty pine forest/ }).click()
  await page.getByTestId('prompt-studio-example-mix-position').selectOption('end')
  await page.getByTestId('prompt-studio-example-mix-apply').click()

  await expect(page.getByTestId('prompt-studio-example')).toHaveValue(
    'A lone sailboat on calm water. Soft amber lanterns line the trail.',
  )
  await expect(page.getByTestId('prompt-editor')).toHaveCount(0)

  // Undo mix restores the previous example prompt.
  await page.getByTestId('prompt-studio-example-mix-undo').click()
  await expect(page.getByTestId('prompt-studio-example')).toHaveValue(describeA)
})

/** Leave Prompt Studio and come back without a page reload (app state survives). */
async function leaveAndReturn(page: Page, whileAway?: () => Promise<void>) {
  await page.evaluate(() => {
    window.history.pushState({}, '', '/app/images')
    window.dispatchEvent(new PopStateEvent('popstate'))
  })
  await expect(page.getByTestId('imggen-prompt')).toBeVisible()
  await whileAway?.()
  await page.goBack()
  await page.getByTestId('chat-item-studio-1').click()
}

/** The in-transcript "thinking" bubble (the Progress drawer may show the same label). */
const thinking = (page: Page) => page.getByTestId('messages-area').getByText('Starting…')

const userRow = { id: 'm1', role: 'user', content: 'Give me a prompt', status: 'complete', model: null, created_at: now }

test('a reply that finished while the page was closed shows as finished, not "Starting…"', async ({ page }) => {
  const captured = await mockApi(page)
  captured.holdResults = true
  await startSession(page, captured)
  await expect(thinking(page)).toBeVisible()

  // The agent finishes while the user is on another page: the DB has the reply,
  // but the result event went to the socket that is gone.
  captured.restMessages = [
    userRow,
    { id: 'm2', role: 'assistant', content: REPLY_PROMPT, status: 'complete', model: 'llm.artist', created_at: now },
  ]
  // Record whether a thinking bubble shows up at any moment after returning — the
  // stall watchdog would clear it a few seconds later, so a plain assertion misses it.
  await leaveAndReturn(page, () =>
    page.evaluate(() => {
      const w = window as unknown as { sawThinking: boolean }
      w.sawThinking = false
      new MutationObserver(() => {
        const area = document.querySelector('[data-testid="messages-area"]')
        if (area?.textContent?.includes('Starting…')) w.sawThinking = true
      }).observe(document.body, { subtree: true, childList: true, characterData: true })
    }),
  )

  await expect(page.getByTestId('messages-area').getByText(REPLY_PROMPT)).toBeVisible()
  await page.waitForTimeout(500)
  expect(await page.evaluate(() => (window as unknown as { sawThinking: boolean }).sawThinking)).toBe(false)
  await expect(thinking(page)).toHaveCount(0)
  await expect(page.getByTestId('prompt-studio-another')).toBeVisible()
  await expect(page.getByTestId('prompt-studio-use-as-prompt')).toHaveCount(1)
})

test('a reply still running when the page reopens resolves once the DB finalizes it', async ({ page }) => {
  const captured = await mockApi(page)
  captured.holdResults = true
  await startSession(page, captured)

  captured.restMessages = [
    userRow,
    { id: 'm2', role: 'assistant', content: '', status: 'pending', model: 'llm.artist', created_at: now },
  ]
  await leaveAndReturn(page)
  await expect(thinking(page)).toBeVisible()

  // The background worker finalizes the row; the stall watchdog polls and picks it up.
  captured.restMessages = [
    userRow,
    { id: 'm2', role: 'assistant', content: REPLY_PROMPT, status: 'complete', model: 'llm.artist', created_at: now },
  ]
  await expect(page.getByTestId('messages-area').getByText(REPLY_PROMPT)).toBeVisible({ timeout: 10_000 })
  await expect(thinking(page)).toHaveCount(0)
})

test('a queued job can be stopped after a full reload', async ({ page }) => {
  const captured = await mockApi(page)
  captured.holdResults = true
  await startSession(page, captured)
  captured.restMessages = [
    userRow,
    { id: 'm2', role: 'assistant', content: '', status: 'pending', model: 'llm.artist', created_at: now,
      offload_cap: 'llm.artist', offload_task_id: 't1' },
  ]
  await page.route('**/api/tasks/cancel/llm.artist/t1', route => route.fulfill({
    json: { status: 'cancelRequested' },
  }))
  await page.reload()
  await page.getByTestId('chat-item-studio-1').click()

  const cancel = page.getByTestId('chat-cancel-btn')
  const request = page.waitForRequest('**/api/tasks/cancel/llm.artist/t1')
  await cancel.click()
  expect((await request).method()).toBe('POST')
  await expect(cancel).toBeVisible()
})

test('a failed reply shows its reason and a Debug button for that task', async ({ page }) => {
  const captured = await mockApi(page)
  captured.failWith = 'no agent for llm.artist picked it up within maxWaitSecs (300s)'
  await startSession(page, captured)

  await expect(page.getByText(`⚠ ${captured.failWith}`)).toBeVisible()
  await page.getByTestId('message-debug-btn').click()
  const modal = page.getByTestId('tool-debug-modal')
  await expect(modal).toBeVisible()
  await expect(modal).toContainText('llm.artist / t1')
  await page.getByTestId('tool-debug-fetch-poll').click()
  await expect.poll(() => captured.debugPolls).toEqual([{ cap: 'llm.artist', id: 't1' }])
  await expect(page.getByTestId('tool-debug-poll')).toContainText('"status": "failed"')
})
