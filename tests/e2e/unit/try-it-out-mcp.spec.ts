import { expect, test } from '@playwright/test'
import { LOCALROUTER_MCP_ID } from '../../../src/constants/localrouter-mcp'
import type { CreateMessageResult, ReadResourceResult, Tool } from '../../../src/lib/mcp-client'
import { requestedClient, requestedTarget } from '../../../src/views/try-it-out/initial-selection'
import type { PendingSamplingRequest } from '../../../src/views/try-it-out/mcp-tab'
import { NO_RESOURCE, NO_TOOL, autoApprove, finishRun, withResourceUpdate } from '../../../src/views/try-it-out/mcp-tab/panel-state'
import { initialFormValues } from '../../../src/views/try-it-out/mcp-tab/tool-form'
import { componentRenderer } from './render-component'

test('a tab opened for a disabled client or target takes no other', () => {
  const enabled = [{ id: 'b', client_id: 'client-b' }]
  expect(requestedClient(enabled, 'client-a')).toBe('')
  expect(requestedClient(enabled, 'client-b')).toBe('b')
  expect(requestedClient(enabled, undefined)).toBeNull()

  const servers = [{ id: 's1' }]
  const skills = [{ name: 'pdf' }]
  expect(requestedTarget(servers, skills, 'server:s2')).toBe('')
  expect(requestedTarget(servers, skills, 'skill:s1')).toBe('')
  expect(requestedTarget(servers, skills, 'server:s1')).toBe('server:s1')
  expect(requestedTarget(servers, skills, 'skill:pdf')).toBe('skill:pdf')
  expect(requestedTarget([], [], `server:${LOCALROUTER_MCP_ID}`)).toBe(`server:${LOCALROUTER_MCP_ID}`)
  expect(requestedTarget([], [], 'coding_agent:claude_code')).toBe('coding_agent:claude_code')
  expect(requestedTarget(servers, skills, undefined)).toBeNull()
})

const content = (text: string) => ({ contents: [{ uri: 'x', text }] }) as ReadResourceResult
const resource = (uri: string) => ({ uri, name: uri })

test('a late result is dropped once something else was chosen', () => {
  const readA = {}
  const readB = {}
  const showingB = { ...NO_RESOURCE, selectedResource: resource('b'), run: readB }
  expect(finishRun(showingB, readA, { content: content('A') })).toBe(showingB)
  expect(finishRun(showingB, readB, { content: content('B') })).toEqual({ ...showingB, run: null, content: content('B') })
  // The tab was reset for another server while a tool ran.
  expect(finishRun(NO_TOOL, {}, { error: 'Connection closed' })).toBe(NO_TOOL)
})

test('an update of a subscribed resource is shown only while it is selected', () => {
  const showingB = { ...NO_RESOURCE, selectedResource: resource('b'), content: content('B') }
  expect(withResourceUpdate(showingB, 'a', content('A2'))).toBe(showingB)
  expect(withResourceUpdate(showingB, 'b', content('B2')).content).toEqual(content('B2'))
})

test('auto-approve answers every pending request once', () => {
  const answers: [string, CreateMessageResult][] = []
  const pending = ['1', '2'].map(id => ({ id, params: { messages: [], maxTokens: 1 }, timestamp: new Date() }) as unknown as PendingSamplingRequest)
  const answered = new Set<string>()
  const approve = () => autoApprove(pending, answered, (id, result) => answers.push([id, result]))
  expect(approve().map(r => [r.id, r.status])).toEqual([['1', 'completed'], ['2', 'completed']])
  expect(approve()).toEqual([])
  expect(answers.map(([id]) => id)).toEqual(['1', '2'])
  expect(answers[0][1].model).toBe('mock-model')
})

const inputSchema = {
  type: 'object',
  properties: {
    limit: { type: 'integer', default: 10 },
    recursive: { type: 'boolean' },
    verbose: { type: 'boolean' },
    path: { type: 'string' },
    level: { type: 'integer', enum: [1, 2] },
  },
  required: ['limit', 'recursive', 'path'],
} as Tool['inputSchema']

test('an untouched tool form sends what it shows', () => {
  expect(initialFormValues(inputSchema)).toEqual({ limit: 10, recursive: false })
  expect(initialFormValues(undefined)).toEqual({})
  // The list of choices cannot show a default that is none of them.
  expect(initialFormValues({ type: 'object', properties: {
    known: { type: 'integer', enum: [1, 2], default: 2 },
    unknown: { type: 'integer', enum: [1, 2], default: 3 },
  } })).toEqual({ known: 2 })
})

test('the tool form shows its values, not the defaults of the schema', async () => {
  const render = await componentRenderer('src/views/try-it-out/mcp-tab/tools-panel', 'ToolsPanel')
  const html = (formValues: object) => render({
    mcpClient: null, isConnected: true, onToolStateChange() {},
    toolState: { ...NO_TOOL, selectedTool: { name: 'list', inputSchema }, formValues },
  })
  expect(html({ limit: 10 })).toMatch(/type="number"[^>]*value="10"/)
  expect(html({ limit: undefined })).toMatch(/type="number"[^>]*value=""/)
  // The options stand for the values of the schema, which need not be text.
  expect(html({ level: 2 })).toMatch(/<option value="1" selected="">2<\/option>/)
})
