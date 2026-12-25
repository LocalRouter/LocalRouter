import { useMemo, useSyncExternalStore } from 'react'
import { invoke } from '@tauri-apps/api/core'
import { toast } from 'sonner'
import { listenSafe } from '@/hooks/useTauriListener'
import { isPhoneSystem, phoneApp } from '@/lib/host'
import { isSameMachine, ServerConnectionStore } from '@/lib/server-connection'
import type { BackgroundService, ConnectionStatus, DetectedServer, ServerEntry, SetServerEnabledParams, SwitchServerParams } from '@/types/tauri-commands'
import { errorMessage } from '@/utils/errors'

/** The app's one view of the servers it can control and the one it does. */
export const serverConnection = new ServerConnectionStore(
  {
    getStatus: () => invoke<ConnectionStatus>('get_connection_status'),
    listServers: () => invoke<ServerEntry[]>('list_servers'),
    detectLocal: () => invoke<DetectedServer | null>('detect_local_server'),
    addLocal: () => invoke<ServerEntry>('add_local_server'),
    switchTo: (id) => invoke<void>('switch_server', { id } satisfies SwitchServerParams),
    setEnabled: (id, enabled) => invoke<void>('set_server_enabled', { id, enabled } satisfies SetServerEnabledParams),
    getService: () => invoke<BackgroundService | null>('get_background_service'),
    installService: () => invoke<void>('install_background_service'),
    removeService: () => invoke<void>('remove_background_service'),
    restartService: () => invoke<void>('restart_background_service'),
  },
  {
    onError: (title, error) => {
      toast.error(title, { description: errorMessage(error), duration: 10_000, closeButton: true })
    },
  },
)

let started = false

/** Listens before loading, so a change during the first load is not missed. */
function start() {
  if (started) return
  started = true
  const listeners = [
    listenSafe<ConnectionStatus>('connection-status-changed', (event) => {
      if (event.payload) serverConnection.applyStatus(event.payload)
      void serverConnection.refreshService()
    }),
    listenSafe('servers-changed', () => {
      void serverConnection.refreshServers()
      void serverConnection.refreshService()
    }),
  ]
  void Promise.all(listeners.map((listener) => listener.promise)).then(() => serverConnection.ready())
}

function subscribe(listener: () => void) {
  start()
  return serverConnection.subscribe(listener)
}

/**
 * The connection to the active server and the list of servers. Works when the
 * commands fail: the status is then null and the server is taken to be on this
 * machine.
 */
export function useServerConnection() {
  const state = useSyncExternalStore(subscribe, serverConnection.getSnapshot, serverConnection.getSnapshot)
  return useMemo(() => {
    const { status, servers } = state
    const currentId = status?.server_id ?? servers.find((server) => server.active)?.id ?? null
    const current = servers.find((server) => server.id === currentId) ?? null
    return {
      ...state,
      currentId,
      /** The active server's entry, when it is in the list. */
      current,
      kind: status?.kind ?? current?.kind ?? 'builtin',
      serverName: status?.server_name || current?.name || 'Built-in server',
      /** The server runs on the machine this window is on. */
      sameMachine: isSameMachine(status),
      /** Folders of the server can be shown on this screen. */
      canOpenFolders: isSameMachine(status) && phoneApp() === null,
      /** The server runs on a phone, which lets it start no other programs. */
      serverOnPhone: isPhoneSystem(status?.os),
    }
  }, [state])
}
