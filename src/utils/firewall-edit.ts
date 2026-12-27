/** Editing the request of an approval: whatever the user leaves alone stays exactly as it was. */

type JsonObject = Record<string, unknown>

export function isJsonObject(value: unknown): value is JsonObject {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

/** JSON text normalised for comparison; the text itself when it is not JSON. */
export function normalizeJson(text: string | null): string | null {
  if (text === null) return null
  try {
    return JSON.stringify(JSON.parse(text))
  } catch {
    return text
  }
}

function display(value: unknown): string {
  return typeof value === "string" ? value : JSON.stringify(value)
}

// --- Arguments of a tool ---------------------------------------------------

export interface ArgumentField {
  key: string
  /** The text in the editor. */
  value: string
  original: unknown
}

/** The arguments as fields, or null if they are no object. */
export function argumentFields(args: unknown): ArgumentField[] | null {
  if (!isJsonObject(args)) return null
  return Object.entries(args).map(([key, original]) => ({ key, value: display(original), original }))
}

export function fieldsToArguments(fields: ArgumentField[]): JsonObject {
  return Object.fromEntries(fields.map(({ key, value, original }) => {
    if (value === display(original)) return [key, original]
    if (typeof original === "string") return [key, value]
    try {
      return [key, JSON.parse(value)]
    } catch {
      return [key, value]
    }
  }))
}

// --- Requests to a model ---------------------------------------------------

export interface MessageField {
  role: string
  /** The text in the editor. */
  content: string
  /** The message it was, or null if it was added here. */
  original: JsonObject | null
}

const messageRole = (message: JsonObject) => (typeof message.role === "string" ? message.role : "user")
const messageText = (message: JsonObject) =>
  message.content === undefined || message.content === null ? "" : display(message.content)

export function messageFields(request: JsonObject): MessageField[] {
  if (!Array.isArray(request.messages)) return []
  return request.messages.filter(isJsonObject).map((original) => ({
    role: messageRole(original),
    content: messageText(original),
    original,
  }))
}

function editedMessage({ role, content, original }: MessageField): JsonObject {
  if (!original) return { role, content }
  const message = { ...original }
  if (role !== messageRole(original)) message.role = role
  if (content !== messageText(original)) {
    message.content = content
    // Content in parts is edited as JSON.
    if (typeof original.content === "object" && original.content !== null) {
      try {
        const parts: unknown = JSON.parse(content)
        if (typeof parts === "object" && parts !== null) message.content = parts
      } catch { /* It is plain text now. */ }
    }
  }
  return message
}

/** The number parameters of the editor. An empty text stands for "not set". */
export const NUMBER_PARAMS = [
  "temperature", "max_tokens", "max_completion_tokens", "top_p", "frequency_penalty", "presence_penalty", "seed",
] as const

const paramText = (value: unknown) => (value === undefined || value === null ? "" : String(value))

export function requestParams(request: JsonObject): Record<string, string> {
  return Object.fromEntries(["model", ...NUMBER_PARAMS].map((key) => [key, paramText(request[key])]))
}

/** `request` with what was edited in the fields. A parameter that was cleared is null. */
export function editedRequest(
  request: JsonObject,
  params: Record<string, string>,
  messages: MessageField[],
): JsonObject {
  const edited = { ...request }
  if (params.model && params.model !== paramText(request.model)) edited.model = params.model
  for (const key of NUMBER_PARAMS) {
    const text = params[key] ?? ""
    if (text === paramText(request[key])) continue
    const number = Number(text)
    edited[key] = text.trim() === "" || Number.isNaN(number) ? null : number
  }
  if (Array.isArray(request.messages) || messages.length > 0) {
    edited.messages = messages.map(editedMessage)
  }
  return edited
}

/** What to send for an edited request, or null if nothing changed. The gateway
 *  takes over the parameters that are there, so one that was removed is sent
 *  as null. */
export function requestEdits(original: JsonObject, edited: JsonObject): JsonObject | null {
  const edits = { ...edited }
  for (const key of NUMBER_PARAMS) {
    if (paramText(original[key]) !== "" && !(key in edits)) edits[key] = null
  }
  return JSON.stringify(edits) === JSON.stringify(original) ? null : edits
}
