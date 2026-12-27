import { test, expect } from '@playwright/test'
import { readResponsesStream } from '../../../src/lib/responses-stream'

function streamOf(events: unknown[]) {
  return new ReadableStream<Uint8Array>({ start(controller) {
    for (const event of events) {
      controller.enqueue(new TextEncoder().encode(`data: ${JSON.stringify(event)}\n\n`))
    }
    controller.close()
  } })
}

async function read(end: unknown) {
  let text = ''
  let model: string | undefined
  const result = readResponsesStream(streamOf([
    { type: 'response.created', response: { id: 'resp_1', model: 'm' } },
    { type: 'response.output_text.delta', delta: 'Half an ' },
    { type: 'response.output_text.delta', delta: 'answer' },
    end,
  ]), {
    onCreated: (response) => { model = response.model },
    onText: (delta) => { text += delta },
  })
  return { result: await result, text, model }
}

test('an answer that reached the token limit is kept, with its usage and a note', async () => {
  const usage = {
    input_tokens: 7, output_tokens: 20, output_tokens_details: { reasoning_tokens: 5 },
  }
  for (const [reason, stopNote] of [
    ['max_output_tokens', 'Stopped at the token limit'],
    ['content_filter', 'Stopped by the content filter'],
  ]) {
    const { result, text, model } = await read({
      type: 'response.incomplete',
      response: { id: 'resp_1', incomplete_details: { reason }, usage },
    })
    expect(text).toBe('Half an answer')
    expect(model).toBe('m')
    expect(result).toEqual({
      responseId: 'resp_1', promptTokens: 7, completionTokens: 20, reasoningTokens: 5, stopNote,
    })
  }
  const { result } = await read({ type: 'response.completed', response: { usage } })
  expect(result.stopNote).toBeUndefined()
})

test('an answer whose connection broke cannot be continued', async () => {
  const { result } = await read({ type: 'response.output_text.delta', delta: '!' })
  expect(result.responseId).toBeUndefined()
})

test('a failed response is an error with the message of the server', async () => {
  await expect(read({ type: 'response.failed', response: { error: { message: 'No such model' } } }))
    .rejects.toThrow('No such model')
  await expect(read({ type: 'response.failed', response: {} }))
    .rejects.toThrow('Responses API stream failed')
})
