/** Editing where the control API listens. Pure, so it can be unit tested. */

import type { ControlGrant, ControlSettings, ControlTlsMode, UpdateControlSettingsParams } from '../types/tauri-commands'
import { ALL_GRANTS, isLoopbackHost, READ_ONLY_GRANTS } from './server-connection'

export interface ControlDraft {
  hosts: string[]
  port: string
  tls: ControlTlsMode
}

export function controlDraft(settings: Pick<ControlSettings, 'hosts' | 'port' | 'tls'>): ControlDraft {
  return { hosts: settings.hosts, port: String(settings.port), tls: settings.tls }
}

const isEveryHost = (host: string) => host === '0.0.0.0' || host === '::'

/** Adds or removes an address. "All" excludes the others, and they exclude it. */
export function selectHost(hosts: readonly string[], host: string, selected: boolean): string[] {
  const others = hosts.filter((other) => other !== host)
  if (!selected) return others
  return isEveryHost(host) ? [host] : [...others.filter((other) => !isEveryHost(other)), host]
}

/** Only connections that stay on the machine may go unencrypted. */
export function encryptionRequired(draft: ControlDraft): boolean {
  return draft.hosts.some((host) => !isLoopbackHost(host))
}

export type ControlDraftResult = { params: UpdateControlSettingsParams } | { error: string }

export function resolveControlDraft(draft: ControlDraft, enabled: boolean): ControlDraftResult {
  if (draft.hosts.length === 0) return { error: 'Select at least one network interface.' }
  const port = Number(draft.port)
  if (!/^\d+$/.test(draft.port.trim()) || port < 1 || port > 65535) {
    return { error: 'The port must be between 1 and 65535.' }
  }
  return { params: { enabled, hosts: draft.hosts, port, tls: encryptionRequired(draft) ? 'self_signed' : draft.tls } }
}

export function draftDiffers(draft: ControlDraft, settings: ControlSettings): boolean {
  return (
    [...draft.hosts].sort().join() !== [...settings.hosts].sort().join() ||
    draft.port.trim() !== String(settings.port) ||
    (encryptionRequired(draft) ? 'self_signed' : draft.tls) !== settings.tls
  )
}

export type GrantPreset = 'full' | 'read-only' | 'custom'

/** Every token can read; the server adds it even when left out. */
export function presetGrants(preset: GrantPreset, custom: readonly ControlGrant[]): ControlGrant[] {
  if (preset === 'full') return [...ALL_GRANTS]
  if (preset === 'read-only') return [...READ_ONLY_GRANTS]
  return ALL_GRANTS.filter((grant) => grant === 'read' || custom.includes(grant))
}
