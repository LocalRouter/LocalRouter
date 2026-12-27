import { test, expect } from '@playwright/test'
import {
  argumentFields, editedRequest, fieldsToArguments, messageFields, requestEdits, requestParams,
} from '../../../src/utils/firewall-edit'

const request = {
  model: 'claude', stream: true, system: 'Be brief', max_tokens: 100, temperature: null,
  tool_choice: { type: 'auto' }, thinking: { type: 'enabled' },
  messages: [
    { role: 'user', content: 'Hi', name: 'ann' },
    { role: 'assistant', tool_calls: [{ id: 'c1', type: 'function', function: { name: 'f', arguments: '{}' } }] },
    { role: 'tool', tool_call_id: 'c1', content: '[1, 2]' },
    { role: 'user', content: [{ type: 'text', text: 'Look' }] },
  ],
}
const edit = (change: (params: Record<string, string>, messages: ReturnType<typeof messageFields>) => void) => {
  const params = requestParams(request)
  const messages = messageFields(request)
  change(params, messages)
  return requestEdits(request, editedRequest(request, params, messages))
}

test('a request that is allowed as it is has no edits', () => {
  expect(edit(() => {})).toBeNull()
})

test('a changed parameter is the only difference', () => {
  expect(edit((params) => { params.top_p = '0.5' })).toEqual({ ...request, top_p: 0.5 })
  expect(edit((params) => { params.max_tokens = '' })).toEqual({ ...request, max_tokens: null })
  expect(edit((params) => { params.model = 'other' })).toEqual({ ...request, model: 'other' })
})

test('messages keep everything but what was edited', () => {
  expect(messageFields(request).map((m) => m.content)).toEqual(['Hi', '', '[1, 2]', '[{"type":"text","text":"Look"}]'])
  const edits = edit((_, messages) => {
    messages[0].content = '[3]'
    messages[3].content = '[{"type":"text","text":"Listen"}]'
    messages.push({ role: 'user', content: 'More', original: null })
  })
  expect(edits).toEqual({
    ...request,
    messages: [
      { role: 'user', content: '[3]', name: 'ann' }, request.messages[1], request.messages[2],
      { role: 'user', content: [{ type: 'text', text: 'Listen' }] },
      { role: 'user', content: 'More' },
    ],
  })
})

test('removing a message keeps the others with their own data', () => {
  const edits = edit((_, messages) => { messages.splice(0, 1) })
  expect(edits?.messages).toEqual(request.messages.slice(1))
})

test('a request without messages does not get any', () => {
  const responses = { model: 'gpt', input: 'Hello', instructions: 'Be brief' }
  const params = { ...requestParams(responses), temperature: '1' }
  expect(requestEdits(responses, editedRequest(responses, params, messageFields(responses))))
    .toEqual({ ...responses, temperature: 1 })
})

test('a parameter removed in the JSON editor is sent as null', () => {
  const { max_tokens: _, ...edited } = request
  expect(requestEdits(request, edited)).toEqual({ ...request, max_tokens: null })
})

test('arguments keep their types', () => {
  const args = { id: '12345', note: 'x', n: 5, on: true, nothing: null, list: [1] }
  const fields = argumentFields(args)!
  expect(fieldsToArguments(fields)).toEqual(args)
  const edited = fields.map((field) => {
    if (field.key === 'note') return { ...field, value: 'true' }
    return field.key === 'n' ? { ...field, value: '6' } : field
  })
  expect(fieldsToArguments(edited)).toEqual({ ...args, note: 'true', n: 6 })
  expect(argumentFields([1])).toBeNull()
})
