/** Make a configuration fit for a public bug report. */

const REDACTED = '[REDACTED]'

/** Redacted whatever the value is. */
const SENSITIVE_KEY =
  /api_key|^secret$|client_secret|^token$|^password$|^key$|auth_header|credential|private_key/i

/** Redacted if the value is a string: `max_tokens` and `secret_scanning` are settings. */
const SENSITIVE_TEXT_KEY = /token|secret|passw|authorization|cookie|_key$|_salt$/i

/** Free names with values that are often secret. The names stay. */
const VALUE_MAP_KEY = /^(env|headers|.*_headers)$/i

/** The path of these addresses can be the secret, as in the webhooks of Slack. */
const ORIGIN_ONLY_KEY = /^push_webhook_urls$/i

const URL_IN_TEXT = /[a-z][a-z0-9+.-]*:\/\/[^\s"'<>]+/gi

function sanitizeUrl(text: string, originOnly: boolean): string {
  let url: URL
  try {
    url = new URL(text)
  } catch {
    return REDACTED
  }
  const hidesPath = originOnly && url.pathname.length > 1
  if (!url.username && !url.password && !url.search && !url.hash && !hidesPath) return text
  const origin = `${url.protocol}//${url.host}`
  if (originOnly) return `${origin}/${REDACTED}`
  return `${origin}${url.pathname}${url.search ? `?${REDACTED}` : ''}`
}

function sanitizeValueMap(value: unknown): unknown {
  if (value === null || value === undefined) return value
  if (Array.isArray(value)) {
    // Pairs of a name and a value
    return value.map((entry) => (Array.isArray(entry) ? [entry[0], REDACTED] : REDACTED))
  }
  if (typeof value !== 'object') return REDACTED
  return Object.fromEntries(Object.keys(value).map((name) => [name, REDACTED]))
}

/** Only the program: tokens and connection strings are passed as arguments. */
function sanitizeCommand(command: string): string {
  const [program, ...rest] = command.trim().split(/\s+/)
  if (program.includes('=')) return REDACTED
  return rest.length > 0 ? `${program} ${REDACTED}` : program
}

function sanitizeValue(value: unknown, originOnly: boolean): unknown {
  if (typeof value === 'string') {
    return value.replace(URL_IN_TEXT, (url) => sanitizeUrl(url, originOnly))
  }
  if (Array.isArray(value)) return value.map((item) => sanitizeValue(item, originOnly))
  if (typeof value === 'object' && value !== null) {
    return Object.fromEntries(
      Object.entries(value).map(([key, item]) => [key, sanitizeEntry(key, item, originOnly)]),
    )
  }
  return value
}

function sanitizeEntry(key: string, value: unknown, originOnly: boolean): unknown {
  if (VALUE_MAP_KEY.test(key)) return sanitizeValueMap(value)
  if (SENSITIVE_KEY.test(key)) return REDACTED
  if (typeof value === 'string' && SENSITIVE_TEXT_KEY.test(key)) return REDACTED
  if (key === 'command' && typeof value === 'string') return sanitizeCommand(value)
  if (key === 'args' && Array.isArray(value)) return value.map(() => REDACTED)
  return sanitizeValue(value, originOnly || key === 'transport_config' || ORIGIN_ONLY_KEY.test(key))
}

export function sanitizeConfig(config: unknown): unknown {
  return sanitizeValue(config, false)
}
