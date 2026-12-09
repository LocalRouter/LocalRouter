import { test, expect } from '@playwright/test'
import { codexRequest, codexStream } from '../monitor/codex-fixture'
import { requestConversation, responseConversation, displayRequestBody, messageText } from '../../../src/views/monitor/llm-messages'

const roles = (messages: { role: string }[]) => messages.map(m => m.role)
const kinds = (messages: { blocks: { kind: string }[] }[]) => messages.map(m => m.blocks.map(b => b.kind).join('+'))

test('chat requests keep every message, tool call and tool result in order', () => {
  const messages = requestConversation({
    model: 'qwen',
    messages: [
      { role: 'system', content: '# Rules\n- be brief' },
      { role: 'user', content: [{ type: 'text', text: 'Look' }, { type: 'image_url', image_url: { url: 'data:image/png;base64,AAAA' } }] },
      { role: 'assistant', content: null, tool_calls: [{ id: 'c1', type: 'function', function: { name: 'read', arguments: '{"path":"a.md"}' } }] },
      { role: 'tool', tool_call_id: 'c1', content: '{"ok":true}' },
      { role: 'user', content: 'hi' },
    ],
  })
  expect(roles(messages)).toEqual(['system', 'user', 'assistant', 'tool', 'user'])
  expect(kinds(messages)).toEqual(['text', 'text+image', 'tool_call', 'tool_result', 'text'])
  const call = messages[2].blocks[0]
  expect(call).toEqual({ kind: 'tool_call', name: 'read', id: 'c1', args: { path: 'a.md' } })
  expect(messages[1].blocks[1]).toEqual({ kind: 'image', source: 'data:image/png;base64 (4 base64 chars)' })
})

test('Responses input items become messages, calls, outputs and reasoning', () => {
  const messages = requestConversation({
    instructions: 'You are Codex.',
    input: [
      { type: 'message', role: 'developer', content: [{ type: 'input_text', text: '<env>…</env>' }] },
      { type: 'message', role: 'user', content: [{ type: 'input_text', text: 'Fix the bug' }] },
      { type: 'reasoning', summary: [{ type: 'summary_text', text: 'Need to read the file' }], encrypted_content: 'x' },
      { type: 'function_call', name: 'shell', call_id: 'call_1', arguments: '{"cmd":["ls"]}' },
      { type: 'function_call_output', call_id: 'call_1', output: 'src\nREADME.md' },
      { type: 'web_search_call', id: 'ws', status: 'completed' },
    ],
  })
  expect(roles(messages)).toEqual(['system', 'developer', 'user', 'assistant', 'assistant', 'tool', 'assistant'])
  expect(messages[0].name).toBe('instructions')
  expect(kinds(messages)).toEqual(['text', 'text', 'text', 'reasoning', 'tool_call', 'tool_result', 'data'])
  expect(messages[6].name).toBe('web_search_call')
})

test('Anthropic system blocks, tool_use, tool_result and thinking are shown', () => {
  const messages = requestConversation({
    system: [{ type: 'text', text: 'System prompt' }],
    messages: [
      { role: 'user', content: 'Weather?' },
      { role: 'assistant', content: [{ type: 'thinking', thinking: 'call tool' }, { type: 'tool_use', id: 't1', name: 'weather', input: { city: 'Oslo' } }] },
      { role: 'user', content: [{ type: 'tool_result', tool_use_id: 't1', content: [{ type: 'text', text: '3°C' }], is_error: false }] },
    ],
  })
  expect(roles(messages)).toEqual(['system', 'user', 'assistant', 'user'])
  expect(kinds(messages)).toEqual(['text', 'text', 'reasoning+tool_call', 'tool_result'])
  expect(messageText(messages[3])).toBe('3°C')
})

test('Gemini contents and Ollama generate prompts are read', () => {
  const gemini = requestConversation({
    systemInstruction: { parts: [{ text: 'Be terse' }] },
    contents: [
      { role: 'user', parts: [{ text: 'Hi' }] },
      { role: 'model', parts: [{ functionCall: { name: 'f', args: { a: 1 } } }] },
      { role: 'user', parts: [{ functionResponse: { name: 'f', response: { b: 2 } } }] },
    ],
  })
  expect(roles(gemini)).toEqual(['system', 'user', 'assistant', 'user'])
  expect(kinds(gemini)).toEqual(['text', 'text', 'tool_call', 'tool_result'])

  const ollama = requestConversation({ model: 'llava', system: 'Describe', prompt: 'What is this?', images: ['iVBORw0KGgo'] })
  expect(roles(ollama)).toEqual(['system', 'user'])
  expect(kinds(ollama)).toEqual(['text', 'text+image'])
})

test('a capped request tree is read from its raw capture so the whole context shows', () => {
  const full = { model: 'qwen', messages: [{ role: 'system', content: 's'.repeat(100) }, { role: 'user', content: 'hi' }] }
  const marker = { _truncated: true, _original_size: 140_000, _preview: '{"model"', _monitor_preview: { question: 'hi', answer: '' } }
  const body = displayRequestBody(marker, JSON.stringify(full))
  expect(roles(requestConversation(body))).toEqual(['system', 'user'])
  // Without a usable raw capture the marker carries no messages.
  expect(requestConversation(displayRequestBody(marker, '{"model":"q", "messa\n… [truncated 9 bytes]'))).toEqual([])
})

test('responses from each API normalize to assistant output', () => {
  expect(kinds(responseConversation({ choices: [{ message: { role: 'assistant', content: 'Hi!', reasoning_content: 'greet' } }] }))).toEqual(['reasoning+text'])
  expect(kinds(responseConversation({ output: [
    { type: 'reasoning', summary: [], encrypted_content: 'e' },
    { type: 'message', role: 'assistant', content: [{ type: 'output_text', text: '**Done**' }] },
    { type: 'function_call', name: 'apply_patch', call_id: 'c', arguments: '{}' },
  ] }))).toEqual(['reasoning', 'text', 'tool_call'])
  expect(kinds(responseConversation({ content: [{ type: 'text', text: 'a' }, { type: 'tool_use', id: 't', name: 'n', input: {} }] }))).toEqual(['text+tool_call'])
  expect(kinds(responseConversation({ candidates: [{ content: { role: 'model', parts: [{ text: 'g' }] } }] }))).toEqual(['text'])
  expect(kinds(responseConversation({ message: { role: 'assistant', content: 'o', thinking: 't' } }))).toEqual(['reasoning+text'])
  expect(kinds(responseConversation({ response: 'generated', thinking: 'hmm' }))).toEqual(['reasoning+text'])
})

test('a raw Responses stream is reconstructed when the parsed body has no output', () => {
  const messages = responseConversation({ id: 'resp', output: [] }, codexStream)
  expect(messages.length).toBeGreaterThan(0)
  expect(messages.every(m => m.role === 'assistant')).toBe(true)
})

test('the shared Codex fixture request lists its context', () => {
  const messages = requestConversation(codexRequest as Record<string, unknown>)
  expect(messages.length).toBeGreaterThan(0)
})
