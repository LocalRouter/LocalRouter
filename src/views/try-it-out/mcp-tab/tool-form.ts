import type { Tool } from "@/lib/mcp-client"

export interface SchemaProperty {
  type: string
  description?: string
  enum?: unknown[]
  default?: unknown
  items?: SchemaProperty
}

/**
 * The arguments an untouched form sends: the defaults it shows, and false for
 * a required checkbox. Other parameters are left out.
 */
export function initialFormValues(schema: Tool["inputSchema"] | undefined): Record<string, unknown> {
  const values: Record<string, unknown> = {}
  for (const [name, property] of Object.entries(schema?.properties ?? {}) as [string, SchemaProperty][]) {
    if (property.default !== undefined) values[name] = property.default
    else if (property.type === "boolean" && schema?.required?.includes(name)) values[name] = false
  }
  return values
}
