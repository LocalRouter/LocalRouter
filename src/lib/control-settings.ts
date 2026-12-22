/** Editing where the control API listens. Pure, so it can be unit tested. */

import type { ControlGrant, ControlSettings, ControlTlsMode, UpdateControlSettingsParams } from '../types/tauri-commands'
import { ALL_GRANTS, isLoopbackHost, READ_ONLY_GRANTS } from './server-connection'

export type ListenChoice = 'loopback' | 'all' | 'custom'

export interface ControlDraft {
  listen: ListenChoice
  customHost: string
  port: string
  tls: ControlTlsMode
}

export function controlDraft(settings: Pick<ControlSettings, 'host' | 'port' | 'tls'>): ControlDraft {
  const listen = settings.host === '127.0.0.1' ? 'loopback' : settings.host === '0.0.0.0' ? 'all' : 'custom'
  return {
    listen,
    customHost: listen === 'custom' ? settings.host : '',
    port: String(settings.port),
    tls: settings.tls,
  }
}

export function draftHost(draft: ControlDraft): string {
  if (draft.listen === 'loopback') return '127.0.0.1'
  if (draft.listen === 'all') return '0.0.0.0'
  return draft.customHost.trim()
}

/** Only connections that stay on the machine may go unencrypted. */
export function encryptionRequired(draft: ControlDraft): boolean {
  return !isLoopbackHost(draftHost(draft))
}

export type ControlDraftResult = { params: UpdateControlSettingsParams } | { error: string }

export function resolveControlDraft(draft: ControlDraft, enabled: boolean): ControlDraftResult {
  const host = draftHost(draft)
  if (!host) return { error: 'Enter the IP address to listen on.' }
  const port = Number(draft.port)
  if (!/^\d+$/.test(draft.port.trim()) || port < 1 || port > 65535) {
    return { error: 'The port must be between 1 and 65535.' }
  }
  return { params: { enabled, host, port, tls: encryptionRequired(draft) ? 'self_signed' : draft.tls } }
}

export function draftDiffers(draft: ControlDraft, settings: ControlSettings): boolean {
  const saved = controlDraft(settings)
  return (
    draftHost(draft) !== settings.host ||
    draft.port.trim() !== saved.port ||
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
