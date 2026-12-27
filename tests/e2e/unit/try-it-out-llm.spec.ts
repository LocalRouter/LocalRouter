import { expect, test } from '@playwright/test'
import { endedAnswer, toApiMessages, type Message } from '../../../src/views/try-it-out/llm-tab/chat-messages'
import { getSizesForModel, imageResponseFormat, transcriptionResponseFormat } from '../../../src/views/try-it-out/llm-tab/model-formats'

let ids = 0
const message = (role: Message['role'], content: string): Message => ({ id: String(++ids), role, content, timestamp: new Date() })
const ask = (content: string) => message('user', content)
const answer = (content: string) => message('assistant', content)

test('errors and answers that never came are not sent to the model', () => {
  const failed = endedAnswer(answer(''), new Error('429 rate limited'), false)
  expect(failed).toMatchObject({ content: '429 rate limited', isError: true })
  const stopped = endedAnswer(answer(''), new Error('Request was aborted.'), true)
  expect(stopped).toMatchObject({ content: '', stopped: true })
  expect(stopped.isError).toBeUndefined()

  expect(toApiMessages([
    ask('one'), answer('1'), ask('two'), failed, ask('three'), stopped, ask('four'), answer(''), ask('five'),
  ])).toEqual([
    { role: 'user', content: 'one' }, { role: 'assistant', content: '1' }, { role: 'user', content: 'five' },
  ])
})

test('the part of an answer that arrived before Stop stays in the conversation', () => {
  const partial = endedAnswer(answer('Once upon'), new Error('aborted'), true)
  expect(partial).toMatchObject({ content: 'Once upon', stopped: true })
  expect(toApiMessages([ask('a story'), partial, ask('go on')])).toEqual([
    { role: 'user', content: 'a story' }, { role: 'assistant', content: 'Once upon' }, { role: 'user', content: 'go on' },
  ])
})

test('images are sent before the text of their message', () => {
  const picture = { ...ask('what is this?'), images: [{ id: 'i', name: 'i.png', dataUrl: 'data:image/png;base64,AA==' }] }
  const image = { type: 'image_url', image_url: { url: 'data:image/png;base64,AA==' } }
  expect(toApiMessages([picture])).toEqual([{ role: 'user', content: [image, { type: 'text', text: 'what is this?' }] }])
  expect(toApiMessages([{ ...picture, content: '' }])).toEqual([{ role: 'user', content: [image] }])
})

test('each model is asked for a format it supports', () => {
  for (const id of ['gpt-image-1', 'OpenAI/gpt-image-1.5', 'chatgpt-image-latest', 'gpt-image-2.6-flare']) {
    expect(imageResponseFormat(id), id).toBeUndefined()
    expect(getSizesForModel(id), id).toEqual(['1024x1024', '1536x1024', '1024x1536', 'auto'])
  }
  for (const id of ['dall-e-3', 'black-forest-labs/FLUX.1-schnell']) expect(imageResponseFormat(id), id).toBe('b64_json')
  for (const id of ['gpt-4o-transcribe', 'OpenAI/gpt-4o-mini-transcribe', 'gpt-transcribe']) expect(transcriptionResponseFormat(id), id).toBe('json')
  for (const id of ['whisper-1', 'Groq/whisper-large-v3']) expect(transcriptionResponseFormat(id), id).toBe('verbose_json')
})
