/**
 * Stands in for the desktop app under `@tauri-apps/api`, so the same frontend
 * runs in a browser: commands go to the control API, its events arrive as
 * Tauri events, and what only a desktop app can do is answered here.
 */

import type { ConnectionStatus, ServerEntry, UpdateConfig } from '../types/tauri-commands'
import { approvalLabel, ApprovalFrames, type ApprovalClosed, type ApprovalRequest } from './approvals'
import { follow, GATEWAY_PATH, TOKEN_HEADER, type ControlClient, type ControlError, type ServerInfo } from './control-client'
import { browserSession } from './environment'

type Args = Record<string, unknown>
type Callback = (event: { event: string; id: number; payload: unknown }) => void

/** Events that make every view load its data again. Same as in src-tauri/src/backend/mod.rs. */
const RELOAD_EVENTS = [
  'clients-changed',
  'strategies-changed',
  'providers-changed',
  'models-changed',
  'mcp-servers-changed',
  'skills-changed',
  'coding-agents-changed',
  'routing-profiles-changed',
  'secret-store-changed',
  'usage-limits-changed',
  'health-status-changed',
  'server-status-changed',
  'metrics-updated',
  'local-models-library-changed',
  'control-settings-changed',
]

/** Everything of the page that approval frames share. */
export interface Bridge {
  invoke(command: string, args: Args): Promise<unknown>
  listen(event: string, callback: Callback): () => void
  emit(event: string, payload: unknown): void
  frames: ApprovalFrames
}

declare global {
  interface Window {
    __LOCALROUTER_BRIDGE__?: Bridge
  }
}

const ENTRY_ID = 'here'

export function connectionStatus(info: ServerInfo, error: ControlError | null): ConnectionStatus {
  const state = {
    unauthorized: 'unauthorized',
    incompatible: 'incompatible',
    unreachable: 'disconnected',
    refused: 'disconnected',
  } as const
  return {
    server_id: ENTRY_ID,
    server_name: info.name,
    kind: 'remote',
    state: error ? state[error.kind] : 'connected',
    error: error?.message ?? null,
    version: info.version,
    os: info.os,
    // The browser opens no files or folders, wherever it runs.
    same_machine: false,
    grants: info.grants.length >= 7 ? null : info.grants,
  }
}

export function createBridge(client: ControlClient, first: ServerInfo): Bridge {
  const listeners = new Map<string, Set<Callback>>()
  const frames = new ApprovalFrames()
  let info = first
  let status = connectionStatus(info, null)
  let connectedBefore = false

  const emit = (event: string, payload: unknown) => {
    for (const callback of [...(listeners.get(event) ?? [])]) {
      try {
        callback({ event, id: 0, payload })
      } catch (error) {
        console.error(`A listener of ${event} failed:`, error)
      }
    }
  }
  const setStatus = (error: ControlError | null) => {
    status = connectionStatus(info, error)
    emit('connection-status-changed', status)
  }
  const showPendingApprovals = () => {
    client
      .invoke('list_pending_approvals', {})
      .then((pending) => (pending as ApprovalRequest[]).forEach((request) => frames.open(request)))
      // Also when the token does not include approvals.
      .catch((error) => console.info('Pending approvals are not shown:', error))
  }
  const resync = () => {
    RELOAD_EVENTS.forEach((event) => emit(event, null))
    showPendingApprovals()
  }

  const connection = follow(client, {
    onConnected(now) {
      // This page belongs to the version that served it.
      if (now.version !== first.version) return location.reload()
      info = now
      setStatus(null)
      if (connectedBefore) resync()
      else showPendingApprovals()
      connectedBefore = true
    },
    onLost(error) {
      if (error.kind === 'unauthorized') browserSession.signOut()
      else setStatus(error)
    },
    onEvent({ event, payload }) {
      if (event === 'control:heartbeat') return
      if (event === 'control:resync') return resync()
      if (event === 'approval-requested') return frames.open(payload as ApprovalRequest)
      if (event === 'approval-closed') {
        const closed = payload as ApprovalClosed
        return frames.close(approvalLabel(closed.kind, closed.request_id))
      }
      emit(event, payload)
    },
  })

  const unavailable = () => {
    throw 'This is only possible in the LocalRouter app'
  }
  const entry = (): ServerEntry => ({
    id: ENTRY_ID,
    name: info.name,
    kind: 'remote',
    url: location.origin,
    fingerprint: null,
    active: true,
  })
  /** Commands the desktop app answers itself (src-tauri/src/ui/commands.rs). */
  const host: Record<string, (args: Args) => unknown> = {
    list_servers: () => [entry()],
    get_connection_status: () => status,
    detect_local_server: () => null,
    // Trying again to connect.
    switch_server: () => connection.retry(),
    test_server: unavailable,
    add_server: unavailable,
    update_server: unavailable,
    remove_server: unavailable,
    add_local_server: unavailable,
    get_gateway_base_url: () => location.origin + GATEWAY_PATH,
    await_oauth_sign_in: () => false,
    get_start_on_boot: () => false,
    set_start_on_boot: unavailable,
    open_path: unavailable,
    reveal_path: unavailable,
    open_logs_folder: unavailable,
    open_memory_folder: unavailable,
    open_client_memory_folder: unavailable,
    copy_text_to_clipboard: ({ text }) => navigator.clipboard.writeText(String(text)),
    copy_image_to_clipboard: async ({ imageBase64 }) => {
      // The page's policy forbids fetching a data: address.
      const encoded = String(imageBase64).replace(/^data:image\/png;base64,/, '')
      const bytes = Uint8Array.from(atob(encoded), (char) => char.charCodeAt(0))
      await navigator.clipboard.write([new ClipboardItem({ 'image/png': new Blob([bytes], { type: 'image/png' }) })])
    },
    get_update_config: (): UpdateConfig => ({ mode: 'manual', check_interval_days: 7, auto_install: false }),
    update_update_config: unavailable,
    get_install_source: () => ({ source: 'unknown', label: '', self_updatable: false, upgrade_command: null }),
    mark_update_check_performed: () => null,
    skip_update_version: () => null,
    set_update_notification: () => null,
    'plugin:updater|check': () => null,
    'plugin:process|restart': () => location.reload(),
    'plugin:dialog|open': unavailable,
    'plugin:shell|open': ({ path }) => {
      const opened = window.open(String(path), '_blank')
      if (!opened) throw 'The browser blocked a new tab. Allow pop-ups for this page.'
      opened.opener = null
    },
  }

  return {
    frames,
    emit,
    listen(event, callback) {
      const callbacks = listeners.get(event) ?? new Set()
      listeners.set(event, callbacks.add(callback))
      return () => void callbacks.delete(callback)
    },
    async invoke(command, args) {
      const own = host[command]
      if (own) return own(args)
      if (command.startsWith('plugin:')) return unavailable()
      return client.invoke(command, args)
    },
  }
}

/** Lets requests to the gateway pass the control API. */
export function authorizeGateway(token: string, send: typeof fetch = window.fetch.bind(window)): typeof fetch {
  const gateway = `${location.origin}${GATEWAY_PATH}/`
  return (input, init) => {
    const url = new URL(input instanceof Request ? input.url : input, location.href)
    if (!url.href.startsWith(gateway)) return send(input, init)
    const request = new Request(input, init)
    request.headers.set(TOKEN_HEADER, token)
    return send(request)
  }
}

/** Puts `bridge` under `@tauri-apps/api` for the window called `label`. */
export function installBridge(bridge: Bridge, label: string) {
  const callbacks = new Map<number, (data: unknown) => void>()
  const unlisten = new Map<number, () => void>()
  let nextId = 1

  const unregisterCallback = (id: number) => void callbacks.delete(id)
  const stopListening = (id: number) => {
    unlisten.get(id)?.()
    unlisten.delete(id)
    unregisterCallback(id)
  }
  // An approval's frame goes away with its listeners still registered.
  window.addEventListener('pagehide', () => [...unlisten.keys()].forEach(stopListening))

  const own: Record<string, (args: Args) => unknown> = {
    'plugin:event|listen': ({ event, handler }) => {
      const id = handler as number
      unlisten.set(id, bridge.listen(event as string, (message) => callbacks.get(id)?.({ ...message, id })))
      return id
    },
    'plugin:event|unlisten': ({ eventId }) => stopListening(eventId as number),
    'plugin:event|emit': ({ event, payload }) => bridge.emit(event as string, payload),
    'plugin:window|set_size': ({ value }) => bridge.frames.resize(label, value),
    'plugin:window|center': () => null,
    'plugin:window|close': () => bridge.frames.close(label),
    show_approval_popup: () => bridge.frames.show(label),
  }

  const target = window as unknown as Record<string, unknown>
  target.__TAURI_INTERNALS__ = {
    metadata: { currentWindow: { label }, currentWebview: { windowLabel: label, label } },
    invoke: async (command: string, args: Args = {}) => (own[command] ? own[command](args) : bridge.invoke(command, args)),
    transformCallback(callback?: (data: unknown) => void, once = false) {
      const id = nextId++
      callbacks.set(id, (data) => {
        if (once) unregisterCallback(id)
        callback?.(data)
      })
      return id
    },
    unregisterCallback,
    runCallback: (id: number, data: unknown) => callbacks.get(id)?.(data),
    callbacks,
    convertFileSrc: (path: string) => path,
  }
  target.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener: (_event: string, id: number) => stopListening(id) }
}
