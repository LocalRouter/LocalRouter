/** What an approval is about and what it shows, without a UI. */

import type { McpItem, PasswordUnlockDetails, PasswordUseDetails, PasswordWriteDetails } from "@/types/tauri-commands"

export type RequestType = "marketplace" | "skill" | "model" | "tool" | McpItem["kind"] | "guardrail" | "free_tier_fallback" | "auto_router" | "secret_scan" | "push_event" | "password_unlock" | "password_use" | "password_write"

/** `server_name` of a tool that LocalRouter offers itself. That of an MCP
 *  server is its id, which it cannot choose, unlike the names of its tools.
 *  Rust: `VirtualMcpServer::id` */
export const MARKETPLACE_SERVER = "_marketplace"
export const SKILLS_SERVER = "_skills"
export const CODING_AGENTS_SERVER = "_coding_agents"

/** The same cases as `firewall` in `src-tauri/src/watch/cards.rs`. */
export function getRequestType(details: {
  server_name: string
  is_model_request?: boolean
  is_guardrail_request?: boolean
  is_free_tier_fallback?: boolean
  is_auto_router_request?: boolean
  is_secret_scan_request?: boolean
  is_push_event_request?: boolean
  mcp_item?: McpItem | null
  password_unlock?: PasswordUnlockDetails | null
  password_use?: PasswordUseDetails | null
  password_write?: PasswordWriteDetails | null
}): RequestType {
  if (details.password_unlock) return "password_unlock"
  if (details.password_use) return "password_use"
  if (details.password_write) return "password_write"
  if (details.is_push_event_request) return "push_event"
  if (details.is_secret_scan_request) return "secret_scan"
  if (details.is_auto_router_request) return "auto_router"
  if (details.is_free_tier_fallback) return "free_tier_fallback"
  if (details.is_guardrail_request) return "guardrail"
  if (details.mcp_item) return details.mcp_item.kind
  if (details.is_model_request) return "model"
  if (details.server_name === MARKETPLACE_SERVER) return "marketplace"
  if (details.server_name === SKILLS_SERVER) return "skill"
  return "tool"
}

/** Whether the arguments of a tool are what is decided about. */
export function isToolRequest(type: RequestType): boolean {
  return type === "tool" || type === "resource" || type === "prompt" || type === "skill" || type === "marketplace"
}

/** Parse JSON arguments into key-value pairs for display */
export function parseArguments(jsonStr: string): { key: string; value: string }[] {
  if (!jsonStr || jsonStr === "{}") return []
  try {
    const obj = JSON.parse(jsonStr)
    if (typeof obj !== "object" || obj === null || Array.isArray(obj)) return []
    return Object.entries(obj).map(([key, value]) => ({
      key,
      value: typeof value === "string" ? value : JSON.stringify(value),
    }))
  } catch {
    return []
  }
}

/** Arguments that are no key-value pairs: cut JSON, a list or a single value. */
export function rawArguments(jsonStr: string): { text: string; shortened: boolean } | null {
  const text = jsonStr.trim()
  if (!text || text === "null") return null
  try {
    const value = JSON.parse(text)
    const isObject = typeof value === "object" && value !== null && !Array.isArray(value)
    return isObject ? null : { text, shortened: false }
  } catch {
    return { text, shortened: text.endsWith("...") }
  }
}

/** A value that does not fit on one line of the approval. */
export function isLongValue(value: string): boolean {
  return value.length > 60 || value.includes("\n")
}

/** How much a tool approval has to show, for the size of its window. */
export function argumentsHeight(jsonStr: string): number {
  if (rawArguments(jsonStr)) return 100
  return parseArguments(jsonStr).reduce((sum, { value }) => {
    const lines = value.split("\n").reduce((n, line) => n + Math.max(1, Math.ceil(line.length / 60)), 0)
    return sum + (isLongValue(value) ? 24 + Math.min(lines, 6) * 16 : 22)
  }, 0)
}
