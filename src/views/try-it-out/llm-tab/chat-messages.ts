import type OpenAI from "openai"

export interface MessageMetadata {
  model?: string
  promptTokens?: number
  completionTokens?: number
  reasoningTokens?: number
  totalTokens?: number
  latencyMs?: number
  /** Why the answer was cut off. */
  stopNote?: string
}

export interface ImageAttachment {
  id: string
  dataUrl: string
  name: string
}

export interface Message {
  id: string
  role: "user" | "assistant"
  content: string
  images?: ImageAttachment[]
  timestamp: Date
  metadata?: MessageMetadata
  /** `content` is an error, not something the model said */
  isError?: boolean
  /** The user stopped the answer; `content` is what had arrived */
  stopped?: boolean
}

function userContent({ content, images }: Message): string | OpenAI.ChatCompletionContentPart[] {
  if (!images?.length) return content
  const parts: OpenAI.ChatCompletionContentPart[] = images.map(image => ({
    type: "image_url",
    image_url: { url: image.dataUrl },
  }))
  return content ? [...parts, { type: "text", text: content }] : parts
}

/**
 * The conversation as the model is sent it. A question that got no answer is
 * left out together with the error: some providers insist on alternating roles.
 */
export function toApiMessages(messages: Message[]): OpenAI.ChatCompletionMessageParam[] {
  const sent: OpenAI.ChatCompletionMessageParam[] = []
  for (const message of messages) {
    if (message.role === "user") sent.push({ role: "user", content: userContent(message) })
    else if (message.isError || !message.content) sent.pop()
    else sent.push({ role: "assistant", content: message.content })
  }
  return sent
}

/** The answer after its request ended by an error or by the user stopping it. */
export function endedAnswer(message: Message, error: unknown, stopped: boolean): Message {
  if (stopped) return { ...message, stopped: true }
  return { ...message, content: error instanceof Error ? error.message : "Failed to get response", isError: true }
}
