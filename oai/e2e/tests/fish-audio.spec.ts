import { expect, test } from '@playwright/test'

test('Fish Audio submits a reference clip and restores it for editing', async ({ page }) => {
  const now = '2026-12-17T12:00:00Z'
  const options = { max_tokens: 96, temperature: 0, top_p: 0.75, trim_silence: true }
  const job = {
    job_id: '101', status: 'canceled', text: '[whisper] Can you hear me?',
    capability: 'tts.fishaudios2', voice: 'default', model: 'fishaudios2',
    fishaudios2: options, reference_text: 'Hello there.',
    audio_content_type: null, audio_size_bytes: null, stage: null, error: null,
    offload_cap: 'tts.fishaudios2', offload_task_id: 'task-101',
    created_at: now, updated_at: now,
  }
  await page.addInitScript(() => localStorage.setItem('oai_token', 'test-token'))
  await page.route('**/api/**', route => {
    const path = new URL(route.request().url()).pathname
    if (!path.startsWith('/api/')) return route.continue()
    const method = route.request().method()
    if (path === '/api/me') {
      return route.fulfill({ json: { id: '1', login: 'tester', created_at: now } })
    }
    if (path === '/api/progress/running') return route.fulfill({ json: { jobs: [] } })
    if (path === '/api/tts/capabilities') {
      return route.fulfill({ json: { capabilities: [
        { base: 'tts.kokoro', voices: ['af_heart'], raw: 'tts.kokoro[af_heart]', online: true, last_available_at: now },
        { base: 'tts.fishaudios2', voices: ['default', 'narrator'], raw: 'tts.fishaudios2[default;narrator]', online: true, last_available_at: now },
      ] } })
    }
    if (path === '/api/tts/jobs' && method === 'GET') return route.fulfill({ json: [] })
    if (path === '/api/tts/jobs' && method === 'POST') {
      return route.fulfill({ status: 201, json: { job_id: job.job_id, status: 'submitted' } })
    }
    if (path === '/api/tts/jobs/101') return route.fulfill({ json: job })
    return route.fulfill({ json: {} })
  })
  await page.goto('/app/tts')
  const model = page.getByTestId('tts-model-picker-trigger')
  await expect(model).toHaveText('kokoro')
  await expect(page.getByTestId('tts-fish-options')).toHaveCount(0)
  await model.click()
  await page.getByTestId('tts-model-picker-option-tts.fishaudios2').click()
  await page.getByText('Clone from a reference clip', { exact: true }).click()
  await page.getByLabel('Reference audio').setInputFiles({
    name: 'speaker.wav', mimeType: 'audio/wav', buffer: Buffer.from('RIFFwav WAVE'),
  })
  await page.getByLabel('Reference transcript').fill(job.reference_text)
  await expect(page.getByLabel('Voice', { exact: true })).toHaveValue('default')
  await page.getByTestId('tts-text-input').fill(job.text)

  await page.getByText('Fish Audio generation settings', { exact: true }).click()
  await page.getByLabel('Maximum tokens').fill('96')
  await page.getByLabel('Temperature').fill('0')
  await page.getByLabel('Top-p').fill('0.75')
  await page.getByLabel('Trim trailing silence').check()
  await expect(page.getByLabel('Decode incrementally to WAV')).toBeDisabled()

  const upload = page.waitForRequest(req => req.url().endsWith('/api/tts/jobs') && req.method() === 'POST')
  await page.getByTestId('tts-submit').click()
  const request = await upload
  expect(request.headers()['content-type']).toContain('multipart/form-data')
  expect(request.postData()).toContain('name="reference_audio"; filename="speaker.wav"')
  expect(request.postData()).toContain(JSON.stringify({
    capability: job.capability, voice: 'default', text: job.text, fishaudios2: options,
    reference_text: job.reference_text,
  }))

  await page.getByTestId('tts-edit').click()
  await expect(page.getByText('Clip from the original job')).toBeVisible()
  await expect(page.getByLabel('Reference transcript')).toHaveValue(job.reference_text)
  await expect(page.getByLabel('Temperature')).toHaveValue('0')

  const resubmit = page.waitForRequest(req => req.url().endsWith('/api/tts/jobs') && req.method() === 'POST')
  await page.getByTestId('tts-submit').click()
  expect((await resubmit).postDataJSON()).toMatchObject({
    capability: job.capability, reference_job_id: job.job_id,
    reference_text: job.reference_text, fishaudios2: options,
  })
})
