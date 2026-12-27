import type { McpServerTemplate } from '@/components/mcp/McpServerTemplates'
import { resolveMcpTemplateUrl } from './mcp-template-url'

/** One argument as it must stand in a command line, which the server splits like a POSIX shell. */
function quoteArg(arg: string): string {
  return /^[A-Za-z0-9_@%+=:,./-]+$/.test(arg) ? arg : `'${arg.replace(/'/g, `'\\''`)}'`
}

/** A program and its arguments as one command line that is split into the same words again. */
export function joinCommand(words: string[]): string {
  return words.map(quoteArg).join(' ')
}

/**
 * The command line of a template with the values of its fields. An argument
 * without a value is left out, or keeps its placeholder when it is only shown.
 */
export function resolveTemplateCommand(
  template: McpServerTemplate,
  values: Record<string, string>,
  { showPlaceholders = false } = {},
): string {
  const argFields = template.fields?.filter(field => field.type === 'arg') ?? []
  const words = [quoteArg(template.command ?? '')]
  for (const templateArg of template.args ?? []) {
    let arg = templateArg
    let unfilled = false
    for (const field of argFields) {
      const placeholder = `{{${field.id}}}`
      if (!arg.includes(placeholder)) continue
      const value = values[field.id] || ''
      if (!value) unfilled = true
      if (value || !showPlaceholders) arg = arg.replace(placeholder, () => value)
    }
    if (arg) words.push(unfilled && showPlaceholders ? arg : quoteArg(arg))
  }
  return words.join(' ')
}

export function resolveMcpCreateTransport(
  template: McpServerTemplate | null | undefined,
  templateFieldValues: Record<string, string>,
  transportType: 'Stdio' | 'Sse',
  command: string,
  envVars: Record<string, string>,
  cwd: string,
  url: string,
) {
  let transportConfig
  if (template?.fields?.length) {
    // Build transport config from template + field values
    if (template.transport === "Stdio") {
      const envVarsFromFields: Record<string, string> = {}
      template.fields.forEach(field => {
        const value = templateFieldValues[field.id]
        if (field.type === "env_var" && value) envVarsFromFields[field.id] = value
      })

      const fullCommand = resolveTemplateCommand(template, templateFieldValues)
      transportConfig = { type: "stdio" as const, command: fullCommand, env: envVarsFromFields, cwd: cwd.trim() || null }
    } else {
      transportConfig = { type: "http_sse" as const, url: resolveMcpTemplateUrl(template, templateFieldValues) || url, headers: {} }
    }
  } else if (transportType === "Stdio") {
    transportConfig = { type: "stdio" as const, command, env: envVars, cwd: cwd.trim() || null }
  } else {
    transportConfig = { type: "http_sse" as const, url, headers: {} }
  }
  return transportConfig
}
