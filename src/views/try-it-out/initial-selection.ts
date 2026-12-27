import { LOCALROUTER_MCP_ID } from '@/constants/localrouter-mcp'

/**
 * The client a tab was opened for, among the enabled ones. Null when it was
 * opened for none, and "" when that client is disabled or gone: then no
 * other may take its place.
 */
export function requestedClient(clients: { id: string; client_id: string }[], clientId: string | undefined): string | null {
  if (!clientId) return null
  return clients.find(c => c.client_id === clientId)?.id ?? ''
}

/** The same for a direct target ("server:…", "skill:…" or "coding_agent:…"), among the enabled servers and skills. */
export function requestedTarget(servers: { id: string }[], skills: { name: string }[], target: string | undefined): string | null {
  if (!target) return null
  // Neither the built-in server nor a coding agent is in a list.
  const available = target.startsWith('coding_agent:')
    || target === `server:${LOCALROUTER_MCP_ID}`
    || servers.some(s => target === `server:${s.id}`)
    || skills.some(s => target === `skill:${s.name}`)
  return available ? target : ''
}
