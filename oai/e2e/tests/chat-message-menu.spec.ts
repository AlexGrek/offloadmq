import { expect, test, type Page } from '@playwright/test'

const now = '2026-09-30T12:00:00Z'
const REPLY = 'A red fox in a snowy forest, golden hour'

async function mockChatApi(page: Page) {
  await page.addInitScript(() => localStorage.setItem('oai_token', 'test-token'))
  await page.routeWebSocket(/\/api\/ws\/chat/, ws => {
    ws.send(JSON.stringify({ type: 'hello', user_id: '1' }))
    ws.onMessage(raw => {
      const msg = JSON.parse(String(raw))
      if (msg.type === 'list_capabilities') {
        ws.send(JSON.stringify({ type: 'capabilities', req_id: msg.req_id, capabilities: [] }))
      }
    })
  })
  await page.route('**/api/**', async route => {
    const { pathname } = new URL(route.request().url())
    if (!pathname.startsWith('/api/')) return route.continue() // Vite serves src/api/*.ts too
    const json = (body: unknown) => route.fulfill({ json: body })
    if (pathname === '/api/me') {
      return json({ id: 1, login: 'tester', google_id: null, created_at: now, used_storage_bytes: 0 })
    }
    if (pathname === '/api/chats') {
      return json([
        { id: 'c1', title: 'Menu chat', system_prompt: 'Be helpful.', last_model: null, created_at: now, updated_at: now },
      ])
    }
    if (pathname === '/api/chats/c1/messages') {
      return json([
        { id: 'm1', role: 'user', content: 'Describe a fox', status: 'complete', model: null, created_at: now },
        { id: 'm2', role: 'assistant', content: REPLY, status: 'complete', model: null, created_at: now },
      ])
    }
    if (pathname === '/api/progress/running') return json({ jobs: [] })
    return route.fulfill({ status: 200, json: {} })
  })
}

test.beforeEach(async ({ page }) => {
  await mockChatApi(page)
  await page.goto('/app/chat')
  await page.getByTestId('chat-item-c1').click()
  await expect(page.getByTestId('message-m2')).toBeVisible()
})

test('message context menu: use as txt2img prompt', async ({ page }) => {
  await page.getByTestId('message-m2').getByText(REPLY).click({ button: 'right' })
  await page.getByTestId('message-menu-use-as-prompt').click()
  await expect(page).toHaveURL(/\/app\/images$/)
  await expect(page.getByTestId('imggen-prompt')).toHaveValue(REPLY)
})

test('message context menu: send to Prompt Studio', async ({ page }) => {
  await page.getByTestId('message-m2').getByText(REPLY).click({ button: 'right' })
  await page.getByTestId('message-menu-send-to-studio').click()
  await expect(page).toHaveURL(/\/app\/prompt-studio$/)
  await expect(page.getByTestId('prompt-studio-example')).toHaveValue(REPLY)
})

test('user messages get the menu too', async ({ page }) => {
  await page.getByTestId('message-m1').getByText('Describe a fox').click({ button: 'right' })
  await expect(page.getByTestId('message-context-menu')).toBeVisible()
})
