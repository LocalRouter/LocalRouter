/**
 * Normalize captured LLM requests and responses into one display shape.
 *
 * Clients speak Chat Completions, Responses, Anthropic Messages, Gemini,
 * Ollama and Cohere; each nests text, images, tool calls, tool results and
 * reasoning differently. The monitor shows every message of every API the
 * same way, so this module maps each wire shape onto ordered message cards.
 * It only reads the payload; the original stays available verbatim.
 */
import { capturedRequestBody, capturedResponseMessages, requestMessages } from './message-content'

export type MessageBlock =
  | { kind: 'text'; text: string }
  | { kind: 'refusal'; text: string }
  | { kind: 'reasoning'; text: string; redacted?: boolean }
  | { kind: 'image'; source: string }
  | { kind: 'file'; label: string }
  | { kind: 'tool_call'; name: string; id?: string; args: unknown }
  | { kind: 'tool_result'; id?: string; name?: string; content: MessageBlock[]; isError?: boolean }
  | { kind: 'data'; label: string; value: unknown }

export interface DisplayMessage {
  role: string
  /** Sender name, or a label for a non-message item such as `web_search_call`. */
  name?: string
  /** The tool call this message answers. */
  toolCallId?: string
  blocks: MessageBlock[]
}

type Json = Record<string, unknown>

function isRecord(value: unknown): value is Json {
  return value != null && typeof value === 'object' && !Array.isArray(value)
}

const str = (value: unknown): string | undefined => (typeof value === 'string' ? value : undefined)

/** Shorten inline base64 so an image reference stays readable. */
function imageSource(value: unknown): string {
  if (typeof value === 'string') {
    if (value.startsWith('data:')) {
      const comma = value.indexOf(',')
      return `${value.slice(0, comma > 0 ? comma : 32)} (${(value.length - comma - 1).toLocaleString()} base64 chars)`
    }
    return value.length > 200 && !/^https?:/.test(value) ? `inline image (${value.length.toLocaleString()} base64 chars)` : value
  }
  if (isRecord(value)) {
    if (typeof value.url === 'string') return imageSource(value.url)
    if (typeof value.image_url === 'string') return imageSource(value.image_url)
    if (isRecord(value.image_url)) return imageSource(value.image_url)
    const media = str(value.media_type) ?? str(value.mimeType) ?? str(value.mime_type) ?? 'image'
    const data = str(value.data)
    if (data != null) return `${media} (${data.length.toLocaleString()} base64 chars)`
    if (typeof value.file_id === 'string') return `file ${value.file_id}`
    if (isRecord(value.source)) return imageSource(value.source)
  }
  return 'image'
}

function fileLabel(part: Json): string {
  const type = str(part.type) ?? 'file'
  const file = isRecord(part.file) ? part.file : part
  const name = str(file.filename) ?? str(file.file_id) ?? str(file.title) ?? str(file.file_url)
  const source = isRecord(part.source) ? part.source : undefined
  const media = str(source?.media_type) ?? str(part.media_type)
  return [type.replace(/_/g, ' '), name, media].filter(Boolean).join(' · ')
}

function parseArgs(args: unknown): unknown {
  if (typeof args !== 'string') return args ?? {}
  try { return JSON.parse(args) } catch { return args }
}

function reasoningText(value: unknown): string {
  if (typeof value === 'string') return value
  if (Array.isArray(value)) return value.map(reasoningText).filter(Boolean).join('\n\n')
  if (isRecord(value)) return str(value.text) ?? str(value.summary_text) ?? str(value.content) ?? reasoningText(value.summary)
  return ''
}

/** Content of one message or tool result: a string, a part array or a single part. */
export function contentBlocks(content: unknown): MessageBlock[] {
  if (content == null || content === '') return []
  if (typeof content === 'string') return [{ kind: 'text', text: content }]
  if (Array.isArray(content)) return content.flatMap(partBlocks)
  if (isRecord(content)) return partBlocks(content)
  return [{ kind: 'text', text: String(content) }]
}

function partBlocks(part: unknown): MessageBlock[] {
  if (typeof part === 'string') return part ? [{ kind: 'text', text: part }] : []
  if (!isRecord(part)) return part == null ? [] : [{ kind: 'data', label: 'value', value: part }]
  const type = str(part.type)
  switch (type) {
    case 'text': case 'input_text': case 'output_text': case 'summary_text':
      return part.thought === true ? [{ kind: 'reasoning', text: String(part.text ?? '') }] : textOf(part.text)
    case 'refusal':
      return [{ kind: 'refusal', text: String(part.refusal ?? part.text ?? '') }]
    case 'image_url': case 'input_image': case 'image':
      return [{ kind: 'image', source: imageSource(part.image_url ?? part.source ?? part.url ?? part.file_id ?? part) }]
    case 'input_audio': case 'input_file': case 'file': case 'document': case 'audio':
      return [{ kind: 'file', label: fileLabel(part) }]
    case 'tool_use': case 'server_tool_use': case 'mcp_tool_use':
      return [{ kind: 'tool_call', name: String(part.name ?? 'tool'), id: str(part.id), args: parseArgs(part.input) }]
    case 'tool_result': case 'mcp_tool_result': case 'web_search_tool_result': case 'web_fetch_tool_result': case 'code_execution_tool_result':
      return [{ kind: 'tool_result', id: str(part.tool_use_id), content: contentBlocks(part.content), isError: part.is_error === true || undefined }]
    case 'thinking':
      return [{ kind: 'reasoning', text: String(part.thinking ?? part.text ?? '') }]
    case 'redacted_thinking':
      return [{ kind: 'reasoning', text: '', redacted: true }]
    case 'tool_call':
      return [toolCall(part)]
  }
  // Gemini parts carry no type; one key names the kind.
  if (isRecord(part.functionCall)) return [{ kind: 'tool_call', name: String(part.functionCall.name ?? 'tool'), id: str(part.functionCall.id), args: part.functionCall.args ?? {} }]
  if (isRecord(part.functionResponse)) {
    const response = part.functionResponse
    return [{ kind: 'tool_result', name: str(response.name), id: str(response.id), content: [{ kind: 'data', label: 'response', value: response.response }] }]
  }
  if (isRecord(part.inlineData) || isRecord(part.fileData)) {
    const data = (part.inlineData ?? part.fileData) as Json
    const mime = str(data.mimeType) ?? ''
    return mime.startsWith('image/') ? [{ kind: 'image', source: imageSource(data) }] : [{ kind: 'file', label: [mime || 'file', str(data.fileUri)].filter(Boolean).join(' · ') }]
  }
  if (typeof part.text === 'string') return part.thought === true ? [{ kind: 'reasoning', text: part.text }] : textOf(part.text)
  return [{ kind: 'data', label: type ?? 'content', value: part }]
}

function textOf(text: unknown): MessageBlock[] {
  return typeof text === 'string' && text !== '' ? [{ kind: 'text', text }] : []
}

/** OpenAI / Ollama / Cohere `tool_calls` entries. */
function toolCall(call: Json): MessageBlock {
  const fn = isRecord(call.function) ? call.function : call
  return { kind: 'tool_call', name: String(fn.name ?? call.name ?? call.type ?? 'tool'), id: str(call.id) ?? str(call.call_id), args: parseArgs(fn.arguments ?? fn.input ?? fn.parameters) }
}

const ROLE_ALIASES: Record<string, string> = { model: 'assistant', chatbot: 'assistant', USER: 'user', CHATBOT: 'assistant', SYSTEM: 'system' }

/**
 * One captured message or Responses item. Message fields that sit beside
 * `content` (tool calls, reasoning, Ollama images) become extra blocks.
 */
export function normalizeMessage(item: unknown, defaultRole = 'user'): DisplayMessage | null {
  if (typeof item === 'string') return { role: defaultRole, blocks: textOf(item) }
  if (!isRecord(item)) return null
  const type = str(item.type)
  switch (type) {
    case 'function_call': case 'custom_tool_call':
      return { role: 'assistant', blocks: [{ kind: 'tool_call', name: String(item.name ?? 'tool'), id: str(item.call_id) ?? str(item.id), args: parseArgs(item.arguments ?? item.input) }] }
    case 'function_call_output': case 'custom_tool_call_output':
      return { role: 'tool', toolCallId: str(item.call_id), blocks: [{ kind: 'tool_result', id: str(item.call_id), content: contentBlocks(item.output) }] }
    case 'reasoning': {
      const text = reasoningText(item.summary) || reasoningText(item.content)
      return { role: 'assistant', blocks: [{ kind: 'reasoning', text, redacted: !text && item.encrypted_content != null }] }
    }
  }
  if (type && type !== 'message' && item.role == null) {
    // Built-in tool items (web_search_call, local_shell_call, mcp_call, …).
    return { role: 'assistant', name: type, blocks: [{ kind: 'data', label: type, value: item }] }
  }
  const rawRole = str(item.role) ?? defaultRole
  const role = ROLE_ALIASES[rawRole] ?? rawRole
  const blocks: MessageBlock[] = []
  const reasoning = reasoningText(item.reasoning_content ?? item.thinking ?? (typeof item.reasoning === 'string' ? item.reasoning : undefined))
  if (reasoning) blocks.push({ kind: 'reasoning', text: reasoning })
  if (typeof item.tool_plan === 'string' && item.tool_plan) blocks.push({ kind: 'reasoning', text: item.tool_plan })
  const content = item.content ?? item.parts ?? item.message ?? item.text
  if (role === 'tool' && item.tool_call_id != null) {
    blocks.push({ kind: 'tool_result', id: str(item.tool_call_id), name: str(item.name), content: contentBlocks(content) })
  } else {
    blocks.push(...contentBlocks(content))
  }
  if (typeof item.refusal === 'string' && item.refusal) blocks.push({ kind: 'refusal', text: item.refusal })
  if (Array.isArray(item.images)) for (const image of item.images) blocks.push({ kind: 'image', source: imageSource(image) })
  if (Array.isArray(item.tool_calls)) {
    // Anthropic-derived summaries repeat tool_use blocks as tool_calls.
    const seen = new Set(blocks.flatMap(b => (b.kind === 'tool_call' && b.id ? [b.id] : [])))
    for (const call of item.tool_calls) if (isRecord(call) && !(call.id && seen.has(String(call.id)))) blocks.push(toolCall(call))
  }
  if (isRecord(item.function_call)) blocks.push(toolCall({ function: item.function_call }))
  return {
    role,
    name: role === 'tool' ? undefined : str(item.name),
    toolCallId: str(item.tool_call_id),
    blocks,
  }
}

function systemMessage(role: string, value: unknown, name?: string): DisplayMessage[] {
  if (value == null || value === '') return []
  const blocks = isRecord(value) && Array.isArray(value.parts) ? contentBlocks(value.parts) : contentBlocks(value)
  return blocks.length ? [{ role, name, blocks }] : []
}

/**
 * Every message a request carried, in the order the model reads it: system
 * prompts and instructions first, then the conversation.
 */
export function requestConversation(body: Json | undefined): DisplayMessage[] {
  if (!body) return []
  const out: DisplayMessage[] = [
    ...systemMessage('system', body.system),
    ...systemMessage('system', body.instructions, 'instructions'),
    ...systemMessage('system', body.systemInstruction ?? body.system_instruction),
    ...systemMessage('system', body.preamble, 'preamble'),
  ]
  // Search requests describe their commands rather than a conversation.
  if (typeof body.model === 'string' && isRecord(body.commands)) {
    return [...out, ...requestMessages(body).flatMap(m => normalizeMessage(m) ?? [])]
  }
  const list = Array.isArray(body.messages) ? body.messages : Array.isArray(body.contents) ? body.contents : Array.isArray(body.input) ? body.input : null
  if (list) {
    // Embedding-style inputs are plain strings; each is one user input.
    out.push(...list.flatMap(item => normalizeMessage(item) ?? []))
  } else {
    const input = body.prompt ?? body.input ?? body.message
    if (Array.isArray(input)) out.push(...input.flatMap(item => normalizeMessage(item) ?? []))
    else if (input != null) {
      const message = normalizeMessage(typeof input === 'string' ? input : { role: 'user', content: input })
      if (message) out.push(message)
    }
  }
  if (Array.isArray(body.images)) {
    const last = [...out].reverse().find(m => m.role === 'user')
    for (const image of body.images) last?.blocks.push({ kind: 'image', source: imageSource(image) })
  }
  return out.filter(m => m.blocks.length > 0)
}

/** The request body to display: the parsed capture, or the full raw text when the tree was capped. */
export function displayRequestBody(body: Json | undefined, raw?: string): Json | undefined {
  return capturedRequestBody(body, raw)
}

function hasContent(messages: DisplayMessage[]): boolean {
  return messages.some(m => m.blocks.some(b => b.kind !== 'reasoning' || b.text || b.redacted))
}

/** Response messages from one parsed response body of any supported API. */
export function responseBodyConversation(body: Json | undefined): DisplayMessage[] {
  if (!body) return []
  if (Array.isArray(body.choices)) {
    return body.choices.filter(isRecord).flatMap(choice => {
      if (isRecord(choice.message)) return normalizeMessage(choice.message, 'assistant') ?? []
      if (isRecord(choice.delta)) return normalizeMessage(choice.delta, 'assistant') ?? []
      return typeof choice.text === 'string' ? [{ role: 'assistant', blocks: textOf(choice.text) }] : []
    })
  }
  if (Array.isArray(body.output)) return body.output.flatMap(item => normalizeMessage(item, 'assistant') ?? [])
  if (Array.isArray(body.candidates)) {
    return body.candidates.filter(isRecord).flatMap(candidate => normalizeMessage(candidate.content, 'assistant') ?? [])
  }
  if (Array.isArray(body.content)) return [{ role: 'assistant', blocks: contentBlocks(body.content) }]
  // Ollama /api/chat and Cohere v2 answer with one `message`.
  if (isRecord(body.message)) return [normalizeMessage(body.message, 'assistant')].flatMap(m => m ?? [])
  const text = body.output_text ?? body.response ?? body.text ?? body.output
  if (typeof text === 'string') {
    const blocks: MessageBlock[] = []
    if (typeof body.thinking === 'string' && body.thinking) blocks.push({ kind: 'reasoning', text: body.thinking })
    blocks.push(...textOf(text))
    return [{ role: 'assistant', blocks }]
  }
  return []
}

/**
 * Response messages, preferring the parsed body, then the raw capture as
 * JSON, then a reconstruction of a raw Responses event stream.
 */
export function responseConversation(body: Json | undefined, raw?: string): DisplayMessage[] {
  const direct = responseBodyConversation(capturedRequestBody(body, raw))
  if (hasContent(direct)) return direct
  const streamed = capturedResponseMessages(body, raw).flatMap(m => normalizeMessage(m, 'assistant') ?? [])
  return hasContent(streamed) ? streamed : direct
}

/** Plain text of a message, for copying and size hints. */
export function messageText(message: DisplayMessage): string {
  return message.blocks.map(blockText).filter(Boolean).join('\n\n')
}

function blockText(block: MessageBlock): string {
  switch (block.kind) {
    case 'text': case 'refusal': case 'reasoning': return block.text
    case 'image': return `[image: ${block.source}]`
    case 'file': return `[${block.label}]`
    case 'tool_call': return `${block.name}(${typeof block.args === 'string' ? block.args : JSON.stringify(block.args, null, 2)})`
    case 'tool_result': return block.content.map(blockText).join('\n')
    case 'data': return JSON.stringify(block.value, null, 2)
  }
}
