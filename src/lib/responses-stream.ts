import { readSseData } from "@/lib/sse"

export interface ResponsesStreamResult {
  /** The finished response, which the next request can continue. */
  responseId?: string
  promptTokens: number
  completionTokens: number
  reasoningTokens?: number
  /** Why the answer was cut off, in words for the user. */
  stopNote?: string
}

interface ResponsesUsage {
  input_tokens?: number
  output_tokens?: number
  output_tokens_details?: { reasoning_tokens?: number }
}

interface ResponsesEvent {
  type?: string
  delta?: string
  response?: {
    id?: string
    model?: string
    usage?: ResponsesUsage
    incomplete_details?: { reason?: string } | null
    error?: { message?: string } | null
  }
}

function stopNote(reason: string | undefined): string {
  switch (reason) {
    case "max_output_tokens":
      return "Stopped at the token limit"
    case "content_filter":
      return "Stopped by the content filter"
    default:
      return "Stopped early"
  }
}

/**
 * Read a streamed answer of `POST /v1/responses`. An answer that was cut off
 * is an answer; only `response.failed` throws.
 */
export async function readResponsesStream(
  body: ReadableStream<Uint8Array>,
  handlers: {
    onCreated: (response: { model?: string }) => void
    onText: (delta: string) => void
    signal?: AbortSignal
  }
): Promise<ResponsesStreamResult> {
  const result: ResponsesStreamResult = { promptTokens: 0, completionTokens: 0 }
  for await (const data of readSseData(body)) {
    if (handlers.signal?.aborted) break
    let event: ResponsesEvent
    try {
      event = JSON.parse(data)
    } catch {
      continue
    }
    switch (event.type) {
      case "response.created":
        handlers.onCreated(event.response ?? {})
        break
      case "response.output_text.delta":
        if (event.delta) handlers.onText(event.delta)
        break
      case "response.completed":
      case "response.incomplete": {
        result.responseId = event.response?.id
        const usage = event.response?.usage
        if (usage) {
          result.promptTokens = usage.input_tokens ?? 0
          result.completionTokens = usage.output_tokens ?? 0
          result.reasoningTokens = usage.output_tokens_details?.reasoning_tokens
        }
        if (event.type === "response.incomplete") {
          result.stopNote = stopNote(event.response?.incomplete_details?.reason)
        }
        break
      }
      case "response.failed":
        throw new Error(event.response?.error?.message ?? "Responses API stream failed")
    }
  }
  return result
}
