import { codexRequest, codexStream, codexTruncated } from './codex-fixture'
import { test, expect, type Page } from '@playwright/test'

async function orderBy(page: Page, order: 'timestamp' | 'conversation') {
  await page.getByRole('button', { name: /^Order: By / }).click()
  await page.getByRole('radio', { name: `By ${order}`, exact: true }).click()
  await expect(page.getByRole('button', { name: `Order: By ${order}`, exact: true })).toBeVisible()
}

/** LLM calls show the request first; the response has its own tab. */
async function showResponse(page: Page) {
  await page.getByRole('tab', { name: 'Response', exact: true }).click()
}

test.beforeEach(async ({ page }) => {
  await page.addInitScript(() => {
    localStorage.setItem('monitor.filter', JSON.stringify({ event_types: ['llm_call'] }))
    localStorage.setItem('theme', 'light')
    localStorage.setItem('localrouter.dashboard.usage-limits.collapsed', '1')
  })
  await page.goto('/demo')
  await expect(page.getByRole('region', { name: 'Request monitor' })).toBeVisible()
  await expect(page.getByTestId('monitor-event-list').locator('tbody tr').first()).toBeVisible()
})

test('content previews truncate, single-type filter hides Type, and both payloads are visible', async ({ page }) => {
  await expect(page.getByRole('columnheader', { name: 'Question', exact: true })).toBeVisible()
  await expect(page.getByRole('columnheader', { name: 'Answer', exact: true })).toBeVisible()
  await expect(page.getByRole('columnheader', { name: 'Type', exact: true })).toHaveCount(0)
  const row = page.getByRole('row').filter({ hasText: 'How should I retry failed API requests?' })
  const question = row.locator('td').nth(4)
  expect(await question.evaluate(el => ({
    overflow: el.scrollWidth > el.clientWidth,
    ellipsis: getComputedStyle(el).textOverflow,
    whitespace: getComputedStyle(el).whiteSpace,
    text: el.textContent,
  }))).toMatchObject({ overflow: true, ellipsis: 'ellipsis', whitespace: 'nowrap' })
  await row.click()
  await expect(page.getByRole('tab', { name: /^Request/ })).toHaveAttribute('aria-selected', 'true')
  const request = page.getByRole('region', { name: 'Request', exact: true })
  await expect(request).toContainText('How should I retry failed API requests?')
  await expect(page.getByRole('button', { name: 'Copy request', exact: true })).toBeVisible()
  await expect(page.getByText('mon-001', { exact: true })).toBeVisible()
  await page.screenshot({ path: 'test-results/monitor/monitor-llm.png' })
  await showResponse(page)
  await expect(page.getByRole('region', { name: 'Response', exact: true })).toContainText('Return validation and authentication errors immediately.')
  await expect(page.getByRole('button', { name: 'Copy response', exact: true })).toBeVisible()
  await expect(page.getByRole('region', { name: 'Usage', exact: true })).toContainText('800 (67%)')
  await page.screenshot({ path: 'test-results/monitor/monitor-llm-response.png' })
  // The chosen tab carries over to the next event that has it.
  await page.getByRole('row').filter({ hasText: 'Summarize the open pull requests.' }).click()
  await expect(page.getByRole('tab', { name: 'Response', exact: true })).toHaveAttribute('aria-selected', 'true')
  await page.getByRole('tab', { name: /^Request/ }).click()
})

test('multiple types restore Type and errors are shown within Response', async ({ page }) => {
  await page.getByRole('button', { name: 'LLM', exact: true }).click()
  await page.getByLabel('MCP', { exact: true }).click()
  await page.keyboard.press('Escape')
  await expect(page.getByRole('columnheader', { name: 'Type', exact: true })).toBeVisible()
  await page.getByRole('row').filter({ hasText: 'GPT4All' }).click()
  await showResponse(page)
  const response = page.getByRole('region', { name: 'Response', exact: true })
  await expect(response).toContainText('Connection refused')
  await expect(response).toContainText('Request failed')
  await page.screenshot({ path: 'test-results/monitor/monitor-error.png' })
})

test('narrow detail panes show the request and response without horizontal overflow', async ({ page }) => {
  await page.setViewportSize({ width: 850, height: 950 })
  await page.getByTestId('monitor-event-list').locator('tbody tr').first().click()
  await expect(page.getByRole('region', { name: 'Request', exact: true })).toBeVisible()
  expect(await page.getByTestId('event-detail-scroll').evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true)
  await showResponse(page)
  await expect(page.getByRole('region', { name: 'Response', exact: true })).toBeVisible()
  expect(await page.getByTestId('event-detail-scroll').evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true)
  await page.screenshot({ path: 'test-results/monitor/monitor-narrow.png' })
})

test('a pending selection updates to its response without switching a tab', async ({ page }) => {
  await page.evaluate(async () => {
    const target = window as unknown as { __TAURI_IPC_HANDLER__: (cmd: string, args: unknown) => unknown }
    const original = target.__TAURI_IPC_HANDLER__
    target.__TAURI_IPC_HANDLER__ = (cmd, args) => {
      const result = original(cmd, args)
      if (cmd === 'get_monitor_event_detail') {
        const event = result as { status: string; data: Record<string, unknown> }
        return { ...event, status: 'pending', data: { ...event.data, provider: undefined, response_body: undefined, content_preview: undefined, status_code: undefined } }
      }
      return result
    }
  })
  await page.getByRole('row').filter({ hasText: 'How should I retry failed API requests?' }).click()
  await showResponse(page)
  await expect(page.getByRole('region', { name: 'Response', exact: true })).toContainText('Waiting for response')
  await page.evaluate(async () => {
    // Import the same event bus used by the demo and publish a completed event.
    const eventModule: string = '/src/stubs/tauri-api-event.ts'
    const { emit } = await import(/* @vite-ignore */ eventModule)
    const mockModule: string = '/src/components/demo/mockData.ts'
    const { mockData } = await import(/* @vite-ignore */ mockModule)
    const target = window as unknown as { __TAURI_IPC_HANDLER__: (cmd: string, args: unknown) => unknown }
    const previous = target.__TAURI_IPC_HANDLER__
    const complete = mockData.monitorEvents.find((event: { id: string }) => event.id === 'mon-001')
    target.__TAURI_IPC_HANDLER__ = (cmd, args) => cmd === 'get_monitor_event_detail' ? complete : previous(cmd, args)
    await emit('monitor-event-updated', JSON.stringify(complete))
  })
  await expect(page.getByRole('region', { name: 'Response', exact: true })).toContainText('Retry only transient failures')
  await expect(page.getByText('Waiting for response…')).toHaveCount(0)
})

for (const status of ['complete', 'error'] as const) {
  test(`duration increments in the list and detail until the request is ${status}`, async ({ page }) => {
    const start = new Date('2026-10-03T12:00:00Z')
    await page.clock.install({ time: start })
    // pauseAt must be in the future even if the runner is briefly CPU-bound.
    await page.clock.pauseAt(new Date(start.getTime() + 60_000))
    await page.evaluate(async () => {
      const eventModule: string = '/src/stubs/tauri-api-event.ts'
      const { emit } = await import(/* @vite-ignore */ eventModule)
      const mockModule: string = '/src/components/demo/mockData.ts'
      const { mockData } = await import(/* @vite-ignore */ mockModule)
      const pending = { ...mockData.monitorEvents.find((event: { id: string }) => event.id === 'mon-001'),
        timestamp: new Date().toISOString(), status: 'pending', duration_ms: null }
      const target = window as unknown as { __TAURI_IPC_HANDLER__: (cmd: string, args: unknown) => unknown }
      const original = target.__TAURI_IPC_HANDLER__
      target.__TAURI_IPC_HANDLER__ = (cmd, args) => cmd === 'get_monitor_event_detail' ? pending : original(cmd, args)
      await emit('monitor-event-updated', JSON.stringify(pending))
    })
    await page.clock.runFor(0)
    const row = page.getByRole('row').filter({ hasText: 'How should I retry failed API requests?' })
    const duration = row.locator('td').last()
    await expect(duration).toHaveText('0ms')
    await row.click()
    const detailDuration = page.getByTestId('event-detail-duration')
    await expect(detailDuration).toHaveText('0ms')
    await page.clock.runFor(1000)
    await expect(duration).toHaveText('1000ms')
    await expect(detailDuration).toHaveText('1000ms')
    await page.clock.runFor(1000)
    await expect(duration).toHaveText('2000ms')
    await expect(detailDuration).toHaveText('2000ms')
    await page.evaluate(async status => {
      const eventModule: string = '/src/stubs/tauri-api-event.ts'
      const { emit } = await import(/* @vite-ignore */ eventModule)
      const target = window as unknown as { __TAURI_IPC_HANDLER__: (cmd: string, args: unknown) => unknown }
      const terminal = { ...(target.__TAURI_IPC_HANDLER__('get_monitor_event_detail', {}) as object), status, duration_ms: 1987 }
      const original = target.__TAURI_IPC_HANDLER__
      target.__TAURI_IPC_HANDLER__ = (cmd, args) => cmd === 'get_monitor_event_detail' ? terminal : original(cmd, args)
      await emit('monitor-event-updated', JSON.stringify(terminal))
    }, status)
    await page.clock.runFor(0)
    await expect(duration).toHaveText('1987ms')
    await expect(detailDuration).toHaveText('1987ms')
    await page.clock.runFor(2000)
    await expect(duration).toHaveText('1987ms')
    await expect(detailDuration).toHaveText('1987ms')
  })
}


test('Codex request and streamed answer display from truncated legacy captures', async ({ page }) => {
  await page.evaluate(({ request, stream, truncated }) => {
    const target = window as unknown as { __TAURI_IPC_HANDLER__: (cmd: string, args: unknown) => unknown }
    const original = target.__TAURI_IPC_HANDLER__
    target.__TAURI_IPC_HANDLER__ = (cmd, args) => {
      const result = original(cmd, args)
      if (cmd !== 'get_monitor_event_detail') return result
      const event = result as { data: Record<string, unknown> }
      return { ...event, status: 'complete', client_name: 'Codex', data: { ...event.data, model: 'codex-auto-review', provider: 'chatgpt.com', status_code: 200, input_tokens: 100, output_tokens: 20, finish_reason: 'completed', streamed: true, endpoint: '/backend-api/codex/responses', request_body: truncated,
        raw_request: JSON.stringify(request), response_body: truncated, raw_response: stream, content_preview: null, error: null } }
    }
  }, { request: codexRequest, stream: codexStream, truncated: codexTruncated })
  await page.getByTestId('monitor-event-list').locator('tbody tr').first().click()
  await expect(page.getByRole('region', { name: 'Request', exact: true })).toContainText('Assess this synthetic request.')
  await showResponse(page)
  const response = page.getByRole('region', { name: 'Response', exact: true })
  await expect(response).toContainText('Synthetic assessment')
  await expect(response).not.toContainText('synthetic-ciphertext')
  await expect(response).not.toContainText('_truncated')
  await page.screenshot({ path: 'test-results/monitor/monitor-codex-lite.png' })
})

test('the selected event shows below the list and ignores late details', async ({ page }) => {
  await page.getByTestId('monitor-event-list').locator('tbody tr').first().click()
  await showResponse(page)
  await expect(page.getByRole('region', { name: 'Response', exact: true })).toBeVisible()
  await expect(page.getByRole('separator')).toHaveCount(1)
  const list = (await page.getByTestId('monitor-event-list').boundingBox())!
  const detail = page.getByTestId('monitor-event-detail')
  expect((await detail.boundingBox())!.y).toBeGreaterThanOrEqual(list.y + list.height - 1)
  await page.evaluate(() => {
    type Pending = { resolve: (value: unknown) => void; result: { data: Record<string, unknown> } }
    const target = window as unknown as { __TAURI_IPC_HANDLER__: (cmd: string, args: unknown) => unknown; monitorPending: Pending[] }
    const original = target.__TAURI_IPC_HANDLER__
    target.monitorPending = []
    target.__TAURI_IPC_HANDLER__ = (cmd, args) => {
      const result = original(cmd, args)
      return cmd === 'get_monitor_event_detail' ? new Promise(resolve => target.monitorPending.push({ resolve, result: result as Pending['result'] })) : result
    }
  })
  await page.getByTestId('monitor-event-list').locator('tbody tr').nth(1).click()
  await expect(page.getByRole('status').filter({ hasText: 'Loading event details' })).toBeVisible()
  await page.getByTestId('monitor-event-list').locator('tbody tr').nth(2).click()
  await page.evaluate(() => {
    const target = window as unknown as { monitorPending: { resolve: (value: unknown) => void; result: { data: Record<string, unknown> } }[] }
    const latest = target.monitorPending[1]
    latest.resolve({ ...latest.result, data: { ...latest.result.data, request_body: { input: 'Latest selection' }, response_body: { output_text: 'Latest answer' } } })
  })
  await expect(page.getByRole('region', { name: 'Response', exact: true })).toContainText('Latest answer')
  await page.evaluate(() => {
    const target = window as unknown as { monitorPending: { resolve: (value: unknown) => void; result: { data: Record<string, unknown> } }[] }
    const old = target.monitorPending[0]
    old.resolve({ ...old.result, data: { ...old.result.data, response_body: { output_text: 'Stale answer' } } })
  })
  await expect(page.getByRole('region', { name: 'Response', exact: true })).toContainText('Latest answer')
  await expect(page.getByText('Stale answer')).toHaveCount(0)
})

test('failed and missing detail loads keep the pane available for retry', async ({ page }) => {
  await page.evaluate(() => {
    const target = window as unknown as { __TAURI_IPC_HANDLER__: (cmd: string, args: unknown) => unknown }
    const original = target.__TAURI_IPC_HANDLER__
    let calls = 0
    target.__TAURI_IPC_HANDLER__ = (cmd, args) => {
      if (cmd === 'get_monitor_event_detail') {
        if (++calls === 1) return Promise.reject(new Error('Synthetic failure'))
        if (calls === 2) return null
      }
      return original(cmd, args)
    }
  })
  await page.getByTestId('monitor-event-list').locator('tbody tr').first().click()
  await expect(page.getByRole('status')).toContainText('Unable to load event details.')
  await expect(page.getByTestId('monitor-event-detail')).toBeVisible()
  await page.getByRole('button', { name: 'Retry', exact: true }).click()
  await expect(page.getByRole('status')).toContainText('This event is no longer available.')
  await page.getByRole('button', { name: 'Retry', exact: true }).click()
  await expect(page.getByRole('region', { name: 'Request', exact: true })).toBeVisible()
})


test('large captured bodies show labeled question and answer excerpts when raw content is unavailable', async ({ page }) => {
  await page.evaluate(() => {
    const target = window as unknown as { __TAURI_IPC_HANDLER__: (cmd: string, args: unknown) => unknown }
    const original = target.__TAURI_IPC_HANDLER__
    target.__TAURI_IPC_HANDLER__ = (cmd, args) => {
      const result = original(cmd, args)
      if (cmd !== 'get_monitor_event_detail') return result
      const event = result as { data: Record<string, unknown> }
      const marker = { _truncated: true, _original_size: 100_000, _preview: '{partial',
        _monitor_preview: { question: 'Question excerpt', answer: 'Answer excerpt' } }
      return { ...event, data: { ...event.data, request_body: marker, response_body: marker, raw_request: undefined, raw_response: undefined, content_preview: null } }
    }
  })
  await page.getByTestId('monitor-event-list').locator('tbody tr').first().click()
  await expect(page.getByRole('region', { name: 'Request', exact: true })).toContainText('Question excerpt')
  await expect(page.getByRole('region', { name: 'Request', exact: true })).toContainText('too large to keep whole')
  await expect(page.getByText('Captured excerpt', { exact: true })).toHaveCount(1)
  await showResponse(page)
  await expect(page.getByRole('region', { name: 'Response', exact: true })).toContainText('Answer excerpt')
  await expect(page.getByText('Captured excerpt', { exact: true })).toHaveCount(1)
})

test('a long-context request kept as raw text shows every message of its context', async ({ page }) => {
  await page.evaluate(() => {
    const target = window as unknown as { __TAURI_IPC_HANDLER__: (cmd: string, args: unknown) => unknown }
    const original = target.__TAURI_IPC_HANDLER__
    target.__TAURI_IPC_HANDLER__ = (cmd, args) => {
      const result = original(cmd, args)
      if (cmd !== 'get_monitor_event_detail') return result
      const event = result as { data: Record<string, unknown> }
      const full = { model: 'qwen', messages: [
        { role: 'system', content: '# Agent rules\n\n- Use **tools** carefully\n' + 'Context line.\n'.repeat(400) },
        { role: 'assistant', content: null, tool_calls: [{ id: 'call_1', type: 'function', function: { name: 'read_file', arguments: '{"path":"notes.md"}' } }] },
        { role: 'tool', tool_call_id: 'call_1', content: '{"lines": 12}' },
        { role: 'user', content: 'hi' },
      ] }
      const marker = { _truncated: true, _original_size: 140_000, _preview: '{"model"', _monitor_preview: { question: 'hi', answer: '' } }
      return { ...event, data: { ...event.data, request_body: marker, raw_request: JSON.stringify(full) } }
    }
  })
  await page.getByTestId('monitor-event-list').locator('tbody tr').first().click()
  const request = page.getByRole('region', { name: 'Request', exact: true })
  await expect(request.getByTestId('message-card')).toHaveCount(4)
  await expect(request).not.toContainText('Captured excerpt')
  await expect(request.getByTestId('tool-call')).toContainText('read_file')
  await expect(request.getByTestId('tool-result')).toContainText('lines')
  // The long system prompt starts collapsed and renders as Markdown when opened.
  await request.getByRole('button', { name: /system/ }).click()
  await expect(request.getByRole('heading', { name: 'Agent rules' })).toBeVisible()
  await page.screenshot({ path: 'test-results/monitor/monitor-long-context.png' })
})

test('a translated call shows its client and upstream APIs in the list and detail tabs', async ({ page }) => {
  const row = page.getByRole('row').filter({ hasText: 'Summarize the open pull requests.' })
  await expect(row).toContainText('Responses')
  await expect(row).toContainText('→ Messages')
  await row.click()
  await expect(page.getByTestId('api-flow')).toContainText('Responses')
  await expect(page.getByTestId('api-flow')).toContainText('Anthropic Messages')
  await expect(page.getByTestId('api-flow')).toContainText('translated')
  await expect(page.getByTestId('api-path')).toContainText('Codex')
  await expect(page.getByText('LocalRouter translated this request from Responses to Anthropic Messages', { exact: false })).toBeVisible()
  await expect(page.getByText('list_pull_requests')).toBeVisible()
  await page.screenshot({ path: 'test-results/monitor/monitor-details.png' })
  await showResponse(page)
  await expect(page.getByRole('region', { name: 'Model' })).toContainText('localrouter/auto')
  await page.getByRole('tab', { name: /Routing/ }).click()
  await expect(page.getByRole('region', { name: 'Decision' })).toContainText('Multi-step repository task')
  await page.getByRole('tab', { name: /Transformations/ }).click()
  await expect(page.getByRole('region', { name: 'Sent upstream' })).toBeVisible()
  // Keyboard navigation moves between tabs.
  await page.getByRole('tab', { name: /Transformations/ }).press('ArrowRight')
  await expect(page.getByRole('tab', { name: 'Raw' })).toHaveAttribute('aria-selected', 'true')
  await expect(page.getByRole('region', { name: 'Full event' })).toBeVisible()
  await page.screenshot({ path: 'test-results/monitor/monitor-translated.png' })
})

test('the detail docks on the right by toggle or by dragging, and back below', async ({ page }) => {
  await page.getByTestId('monitor-event-list').locator('tbody tr').first().click()
  const list = page.getByTestId('monitor-event-list')
  const detail = page.getByTestId('monitor-event-detail')
  await page.getByRole('button', { name: 'Dock details on the right' }).click()
  let l = (await list.boundingBox())!
  let d = (await detail.boundingBox())!
  expect(d.x).toBeGreaterThanOrEqual(l.x + l.width - 1)
  expect(await page.evaluate(() => localStorage.getItem('monitor.detailDock'))).toBe('"right"')
  await page.screenshot({ path: 'test-results/monitor/monitor-docked-right.png' })

  // Drag the grip towards the bottom edge to dock below again.
  const grip = page.getByRole('button', { name: 'Drag to move details' })
  const box = (await grip.boundingBox())!
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2)
  await page.mouse.down()
  const body = (await page.getByRole('region', { name: 'Request monitor' }).boundingBox())!
  await page.mouse.move(body.x + body.width / 2, body.y + body.height - 10, { steps: 8 })
  await expect(page.getByText('Dock below')).toBeVisible()
  await page.mouse.up()
  l = (await list.boundingBox())!
  d = (await detail.boundingBox())!
  expect(d.y).toBeGreaterThanOrEqual(l.y + l.height - 1)

  await page.getByRole('button', { name: 'Close details' }).click()
  await expect(detail).toHaveCount(0)
})


test('selected events have one connector, a dismissible filter, and clean conversation groups', async ({ page }) => {
  await page.getByRole('button', { name: 'LLM', exact: true }).click()
  await page.getByLabel('All Events', { exact: true }).click()
  await page.keyboard.press('Escape')
  const list = page.getByTestId('monitor-event-list')
  const scan = list.locator('[data-event-id="mon-secret-scan"]')
  const request = list.locator('[data-event-id="mon-001"]')
  await expect(list.getByText('Related to selected event', { exact: true })).toHaveCount(0)
  await scan.click()
  await expect(request.getByTestId('event-links')).toHaveAttribute('data-related', 'true')
  await expect(list.getByText('Related to selected event', { exact: true })).toHaveCount(5)
  const dot = request.getByRole('button', { name: /^Toggle conversation filter:/ })
  await dot.click()
  await expect(list.locator('[data-event-id]')).toHaveCount(5)
  await expect(dot).toHaveAttribute('aria-pressed', 'true')
  await expect(scan).toHaveAttribute('aria-selected', 'true')
  await expect(request).toHaveAttribute('aria-selected', 'false')
  await dot.press('Space')
  await expect(list.locator('[data-event-id="mon-live-3"]')).toBeVisible()
  await expect(dot).toHaveAttribute('aria-pressed', 'false')
  await expect(scan).toHaveAttribute('aria-selected', 'true')
  await page.getByRole('button', { name: 'Filter to this conversation', exact: true }).click()
  await expect(list.locator('[data-event-id]')).toHaveCount(5)
  await page.evaluate(async () => {
    const module: string = '/src/stubs/tauri-api-event.ts'
    const { emit } = await import(/* @vite-ignore */ module)
    await emit('monitor-event-created', JSON.stringify({ id: 'next-conversation-turn', sequence: 50, timestamp: new Date().toISOString(),
      event_type: 'llm_call', client_id: 'client-1', client_name: 'Claude Code', session_id: 'another-request',
      conversation: { id: 'conv-demo-retry', title: 'How should I retry failed API requests?', source: 'explicit' },
      status: 'complete', question: 'Follow-up from the same conversation', answer: '', summary: '', duration_ms: 1 }))
  })
  await expect(list.locator('[data-event-id]')).toHaveCount(6)
  await page.getByRole('button', { name: /Dismiss conversation filter/ }).click()
  await expect(list.locator('[data-event-id="mon-live-3"]')).toBeVisible()
  await page.getByRole('button', { name: 'Filter to this conversation', exact: true }).click()
  await orderBy(page, 'conversation')
  await expect(list.getByTestId('event-links')).toHaveCount(0)
  await expect(page.getByRole('button', { name: /Filter to this conversation|Dismiss conversation filter/ })).toHaveCount(0)
  await expect(list.getByTestId('conversation-header').first()).toContainText('How should I retry failed API requests?')
  await expect(list.locator('[data-event-id="mon-live-3"]')).toBeVisible()
  // A new event moves its whole group above the previously newest conversation.
  await page.evaluate(async () => {
    const module: string = '/src/stubs/tauri-api-event.ts'
    const { emit } = await import(/* @vite-ignore */ module)
    await emit('monitor-event-created', JSON.stringify({ id: 'new-cursor-event', sequence: 100, timestamp: new Date().toISOString(),
      event_type: 'mcp_tool_call', client_id: 'client-2', client_name: 'Cursor', session_id: 'sess-002',
      status: 'complete', question: 'New Cursor tool event', answer: '', summary: '', duration_ms: 1 }))
  })
  await expect(list.locator('[data-event-id]').first()).toHaveAttribute('data-event-id', 'new-cursor-event')
  await orderBy(page, 'timestamp')
  await expect(page.getByRole('button', { name: /Dismiss conversation filter/ })).toHaveCount(0)
  await expect(list.locator('[data-event-id="mon-001"]')).toBeVisible()
})

test('fifteen interleaved conversations share one narrow connector and group without links', async ({ page }) => {
  await page.evaluate(async () => {
    const module: string = '/src/stubs/tauri-api-event.ts'
    const { emit } = await import(/* @vite-ignore */ module)
    for (let turn = 0; turn < 3; turn++) {
      for (let conversation = 0; conversation < 15; conversation++) {
        await emit('monitor-event-created', JSON.stringify({ id: `scale-${conversation}-${turn}`, sequence: 100 + turn * 15 + conversation,
          timestamp: new Date().toISOString(), event_type: 'llm_call', client_id: 'scale-client', client_name: 'Test client',
          session_id: `request-${conversation}-${turn}`, conversation: { id: `conversation-${conversation}`, title: `Captured user question ${conversation}`, source: 'explicit' },
          status: 'complete', question: `Turn ${turn} in conversation ${conversation}`, answer: 'Answer', summary: '', duration_ms: 1 }))
      }
    }
  })
  const list = page.getByTestId('monitor-event-list')
  const newest = list.locator('[data-event-id="scale-14-2"]')
  await newest.click()
  await expect(list.getByText('Related to selected event', { exact: true })).toHaveCount(3)
  const gutter = await newest.getByTestId('event-links').boundingBox()
  expect(gutter!.width).toBeLessThanOrEqual(25)
  await orderBy(page, 'conversation')
  await expect(list.getByTestId('event-links')).toHaveCount(0)
  await expect(list.getByTestId('conversation-header').first()).toHaveText('Captured user question 14')
  expect(await list.locator('[data-event-id]').evaluateAll(rows => rows.slice(0, 3).map(row => row.getAttribute('data-event-id')))).toEqual(['scale-14-2', 'scale-14-1', 'scale-14-0'])
})

test('conversation updates keep the selected event anchored and respect manual scrolling', async ({ page }) => {
  await page.evaluate(async () => {
    const eventModule: string = '/src/stubs/tauri-api-event.ts'
    const { emit } = await import(/* @vite-ignore */ eventModule)
    const mockModule: string = '/src/components/demo/mockData.ts'
    const { mockData } = await import(/* @vite-ignore */ mockModule)
    const base = mockData.monitorEvents.find((e: { id: string }) => e.id === 'mon-001')
    const fixtures = new Map<string, object>()
    for (let c = 0; c < 15; c++) for (let turn = 0; turn < 3; turn++) {
      const event = { ...base, id: `anchor-${c}-${turn}`, sequence: 100 + c * 3 + turn,
        status: 'complete', session_id: `anchor-request-${c}-${turn}`,
        conversation: { id: `anchor-conversation-${c}`, title: `Anchor conversation ${c}`, source: 'explicit' },
        question: `Anchor conversation ${c}, turn ${turn}` }
      fixtures.set(event.id, event)
      await emit('monitor-event-created', JSON.stringify(event))
    }
    const target = window as unknown as { __TAURI_IPC_HANDLER__: (cmd: string, args: { eventId?: string }) => unknown }
    const original = target.__TAURI_IPC_HANDLER__
    target.__TAURI_IPC_HANDLER__ = (cmd, args) => cmd === 'get_monitor_event_detail' && fixtures.has(args.eventId ?? '')
      ? fixtures.get(args.eventId!) : original(cmd, args)
  })
  await orderBy(page, 'conversation')
  const list = page.getByTestId('monitor-event-list')
  const row = list.locator('[data-event-id="anchor-5-0"]')
  await row.click()
  await expect(page.getByTestId('monitor-event-detail')).toBeVisible()
  const scroller = list.locator('div.overflow-auto')
  await row.evaluate(el => {
    const container = el.closest('div.overflow-auto')!
    container.scrollTop += el.getBoundingClientRect().top - container.getBoundingClientRect().top - 70
  })
  await expect.poll(async () => Math.abs((await row.boundingBox())!.y - (await scroller.boundingBox())!.y - 70)).toBeLessThan(1)
  const before = (await row.boundingBox())!.y

  const emit = async (id: string, conversation: number, sequence: number) => page.evaluate(async ({ id, conversation, sequence }) => {
    const eventModule: string = '/src/stubs/tauri-api-event.ts'
    const { emit } = await import(/* @vite-ignore */ eventModule)
    await emit('monitor-event-created', JSON.stringify({ id, sequence, timestamp: new Date().toISOString(), event_type: 'llm_call',
      client_id: 'client-1', client_name: 'Claude Code', session_id: `request-${id}`, status: 'complete', duration_ms: 1,
      conversation: { id: `anchor-conversation-${conversation}`, title: `Anchor conversation ${conversation}`, source: 'explicit' },
      question: id, answer: '', summary: '' }))
  }, { id, conversation, sequence })

  await emit('other-group-new', 1, 1000)
  await expect(list.getByTestId('conversation-header').first()).toHaveText('Anchor conversation 1')
  await expect.poll(async () => Math.abs((await row.boundingBox())!.y - before)).toBeLessThan(2)
  await emit('selected-group-new', 5, 1001)
  await expect(list.getByTestId('conversation-header').first()).toHaveText('Anchor conversation 5')
  await expect.poll(async () => Math.abs((await row.boundingBox())!.y - before)).toBeLessThan(2)
  await expect(row).toHaveAttribute('aria-selected', 'true')

  // Once the reader scrolls away, arrivals must not pull them back to selection.
  await scroller.evaluate(el => { el.scrollTop = el.scrollHeight })
  await expect.poll(async () => (await row.boundingBox())!.y < (await scroller.boundingBox())!.y).toBe(true)
  const manualPosition = await scroller.evaluate(el => el.scrollTop)
  await emit('while-reading-away', 0, 1002)
  await expect(list.getByTestId('conversation-header').first()).toHaveText('Anchor conversation 0')
  expect(await scroller.evaluate(el => el.scrollTop)).toBe(manualPosition)
})
