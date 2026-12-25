/**
 * Which server this app controls, whether it is reachable, and switching to
 * another one.
 *
 * Kept free of React and Tauri imports so it can be unit tested;
 * `useServerConnection` wires it to the desktop app.
 */

import { phoneApp, thisDevice } from './host'
import type { BackgroundService, ConnectionStatus, ControlGrant, DetectedServer, ServerEntry } from '../types/tauri-commands'

export interface ServerBackend {
  getStatus(): Promise<ConnectionStatus>
  listServers(): Promise<ServerEntry[]>
  detectLocal(): Promise<DetectedServer | null>
  addLocal(): Promise<ServerEntry>
  /** Rejects when the server cannot be reached; the current one stays active. */
  switchTo(id: string): Promise<void>
  /** Runs or connects to a server, or no longer. Only on Android. */
  setEnabled(id: string, enabled: boolean): Promise<void>
  /** Null where there is none, as in a browser. */
  getService(): Promise<BackgroundService | null>
  /** Both also switch to the server that takes over. */
  installService(): Promise<void>
  removeService(): Promise<void>
  restartService(): Promise<void>
}

export type ServiceDialog = 'install' | 'remove'
export type ServiceTask = ServiceDialog | 'restart'

const SERVICE_FAILED: Record<ServiceTask, string> = {
  install: 'The background service was not installed',
  remove: 'The background service was not removed',
  restart: 'The background service did not start',
}

export type ServerFormTarget = { mode: 'add' } | { mode: 'edit'; server: ServerEntry }

export interface ServerConnectionState {
  /** Null until the first answer, or when the desktop app cannot say. */
  status: ConnectionStatus | null
  servers: ServerEntry[]
  /** A server process running on this machine, if one was found. */
  detected: DetectedServer | null
  /** Id of the server being switched to. */
  switchingTo: string | null
  /** Id of the server being turned on or off. */
  turning: string | null
  /** Pairing with the detected server is in progress. */
  addingLocal: boolean
  /** The add/edit dialog, when open. */
  form: ServerFormTarget | null
  /** Null until the first answer, or where there is none. */
  service: BackgroundService | null
  /** Waiting for the user to accept this change of the service. */
  serviceDialog: ServiceDialog | null
  /** What is happening to the service. */
  serviceTask: ServiceTask | null
  /**
   * Increases when a server that was not reachable at startup connects, so
   * views that loaded nothing can load again.
   */
  epoch: number
}

export interface ServerConnectionCallbacks {
  onError(title: string, error: unknown): void
}

export class ServerConnectionStore {
  private state: ServerConnectionState = {
    status: null,
    servers: [],
    detected: null,
    switchingTo: null,
    turning: null,
    addingLocal: false,
    form: null,
    service: null,
    serviceDialog: null,
    serviceTask: null,
    epoch: 0,
  }
  private listeners = new Set<() => void>()
  private statusRevision = 0
  private serversRequest = 0
  private serviceRequest = 0
  private everConnected = false
  private startedUnconnected = false
  private loading: Promise<void> | null = null

  constructor(
    private readonly backend: ServerBackend,
    private readonly callbacks: ServerConnectionCallbacks,
  ) {}

  getSnapshot = (): ServerConnectionState => this.state

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener)
    return () => {
      this.listeners.delete(listener)
    }
  }

  /** Loads the status and the server list once. Never rejects. */
  ready(): Promise<void> {
    if (!this.loading) this.loading = this.refresh()
    return this.loading
  }

  /** Reloads both. Never rejects: a failure keeps what is already known. */
  async refresh(): Promise<void> {
    await Promise.all([this.refreshStatus(), this.refreshServers(), this.refreshService()])
  }

  /** Takes a status pushed by the desktop app. */
  applyStatus(status: ConnectionStatus) {
    this.statusRevision++
    let { epoch } = this.state
    if (status.state === 'connected') {
      if (!this.everConnected && this.startedUnconnected) epoch++
      this.everConnected = true
    } else if (!this.everConnected && status.state !== 'connecting') {
      // While connecting, commands wait instead of failing.
      this.startedUnconnected = true
    }
    this.update({ status, epoch })
  }

  async refreshServers(): Promise<void> {
    const request = ++this.serversRequest
    try {
      const servers = await this.backend.listServers()
      if (request === this.serversRequest && Array.isArray(servers)) this.update({ servers })
    } catch (error) {
      console.error('Failed to list servers:', error)
    }
  }

  async refreshService(): Promise<void> {
    const request = ++this.serviceRequest
    try {
      const service = (await this.backend.getService()) ?? null
      if (request === this.serviceRequest) this.update({ service })
    } catch (error) {
      console.error('Failed to look for the background service:', error)
    }
  }

  /** Looks for a server process on this machine. Never rejects. */
  async detectLocal(): Promise<void> {
    try {
      this.update({ detected: (await this.backend.detectLocal()) ?? null })
    } catch (error) {
      console.error('Failed to look for a local server:', error)
      this.update({ detected: null })
    }
  }

  /** Id of the server this app controls now. */
  currentId(): string | null {
    return this.state.status?.server_id ?? this.state.servers.find((server) => server.active)?.id ?? null
  }

  /**
   * Switches to `target`, asking first when that removes the background
   * service, which cannot run next to the built-in server.
   * Requesting the current server reconnects to it.
   */
  async requestSwitch(target: Pick<ServerEntry, 'id'> & Partial<ServerEntry>): Promise<void> {
    if (this.state.switchingTo || this.state.serviceTask) return
    if (this.isBuiltin(target.id) && this.state.service?.installed) {
      this.openServiceDialog('remove')
      return
    }
    await this.performSwitch(target.id)
  }

  /** Turns a server on or off, whether this app shows it or not. */
  async setEnabled(server: Pick<ServerEntry, 'id' | 'name'>, enabled: boolean): Promise<void> {
    if (this.state.turning || this.state.switchingTo) return
    this.update({ turning: server.id })
    try {
      await this.backend.setEnabled(server.id, enabled)
    } catch (error) {
      this.callbacks.onError(`${server.name} was not turned ${enabled ? 'on' : 'off'}`, error)
    } finally {
      this.update({ turning: null })
    }
    await this.refresh()
  }

  /** Pairs with the detected server and switches to it. */
  async connectToDetected(): Promise<void> {
    if (this.state.addingLocal || this.state.switchingTo || this.state.serviceTask) return
    this.update({ addingLocal: true })
    let entry: ServerEntry
    try {
      entry = await this.backend.addLocal()
    } catch (error) {
      this.callbacks.onError(`Could not connect to the server on this ${thisDevice()}`, error)
      return
    } finally {
      this.update({ addingLocal: false })
    }
    await Promise.all([this.refreshServers(), this.detectLocal()])
    await this.requestSwitch(entry)
  }

  openForm(form: ServerFormTarget) {
    this.update({ form })
  }

  closeForm() {
    this.update({ form: null })
  }

  openServiceDialog(serviceDialog: ServiceDialog) {
    this.update({ serviceDialog })
  }

  closeServiceDialog() {
    this.update({ serviceDialog: null })
  }

  async confirmServiceDialog(): Promise<void> {
    const task = this.state.serviceDialog
    if (!task) return
    this.update({ serviceDialog: null })
    await this.changeService(task, () =>
      task === 'install' ? this.backend.installService() : this.backend.removeService(),
    )
  }

  restartService(): Promise<void> {
    return this.changeService('restart', () => this.backend.restartService())
  }

  private async changeService(task: ServiceTask, change: () => Promise<void>): Promise<void> {
    if (this.state.serviceTask || this.state.switchingTo) return
    this.update({ serviceTask: task })
    try {
      // The desktop app reloads this page once another server took over.
      await change()
    } catch (error) {
      this.callbacks.onError(SERVICE_FAILED[task], error)
    } finally {
      this.update({ serviceTask: null })
    }
    await Promise.all([this.refresh(), this.detectLocal()])
  }

  private isBuiltin(id: string): boolean {
    return this.state.servers.some((server) => server.id === id && server.kind === 'builtin')
  }

  private async performSwitch(id: string): Promise<void> {
    const name = this.state.servers.find((server) => server.id === id)?.name
    this.update({ switchingTo: id })
    try {
      // The desktop app reloads this page once the switch is done.
      await this.backend.switchTo(id)
    } catch (error) {
      this.callbacks.onError(name ? `Could not connect to ${name}` : 'Could not switch servers', error)
    } finally {
      this.update({ switchingTo: null })
    }
    await this.refresh()
  }

  private async refreshStatus(): Promise<void> {
    const revision = this.statusRevision
    try {
      const status = await this.backend.getStatus()
      // A status pushed while the request was in flight is newer.
      if (status && revision === this.statusRevision) this.applyStatus(status)
    } catch (error) {
      console.error('Failed to load the connection status:', error)
    }
  }

  private update(patch: Partial<ServerConnectionState>) {
    this.state = { ...this.state, ...patch }
    this.listeners.forEach((listener) => listener())
  }
}

/** Assumes this machine until the desktop app says otherwise. */
export function isSameMachine(status: ConnectionStatus | null): boolean {
  return status?.same_machine ?? true
}

export type StatusTone = 'ok' | 'pending' | 'error' | 'unknown'

export function statusTone(status: ConnectionStatus | null): StatusTone {
  switch (status?.state) {
    case 'connected':
      return 'ok'
    case 'connecting':
    case 'disconnected':
      return 'pending'
    case 'unauthorized':
    case 'incompatible':
    case 'failed':
      return 'error'
    default:
      return 'unknown'
  }
}

export function statusLabel(status: ConnectionStatus | null): string {
  switch (status?.state) {
    case 'connected':
      return 'Connected'
    case 'connecting':
      return 'Connecting…'
    case 'disconnected':
      return 'Reconnecting…'
    case 'unauthorized':
      return 'Access token rejected'
    case 'incompatible':
      return 'Incompatible version'
    case 'failed':
      return 'Not running'
    case 'off':
      return 'Turned off'
    default:
      return 'Status unknown'
  }
}

export interface ConnectionProblem {
  /** `progress` resolves by itself; `error` needs the user; `off` is what the user wanted. */
  tone: 'progress' | 'error' | 'off'
  title: string
  description: string
  detail: string | null
  /** Entering a new token is the likely fix. */
  canEditToken: boolean
  /** What the button that may solve it says. */
  retryLabel: string
}

/** What to tell the user when the server is not connected; null when it is. */
export function connectionProblem(status: ConnectionStatus | null): ConnectionProblem | null {
  if (!status || status.state === 'connected') return null
  const name = status.server_name
  const base = {
    detail: status.error,
    canEditToken: false,
    retryLabel: status.kind === 'builtin' ? 'Start' : 'Retry',
  }
  if (status.kind === 'builtin' && status.state === 'disconnected') {
    // It runs in a process of its own on Android, which can end without the app.
    return {
      ...base,
      detail: null,
      tone: 'error',
      title: 'The server on this phone is stopped',
      description: 'Apps that use this phone’s gateway cannot reach it. Its settings are kept.',
    }
  }
  switch (status.state) {
    case 'connecting':
      return {
        ...base,
        tone: 'progress',
        title: status.kind === 'builtin' ? 'Starting the built-in server…' : `Connecting to ${name}…`,
        description: 'This page fills in once the server answers.',
      }
    case 'disconnected':
      return {
        ...base,
        tone: 'progress',
        title: `Lost the connection to ${name}. Reconnecting…`,
        description: 'What you see may be out of date, and changes cannot be saved until the connection is back.',
      }
    case 'unauthorized':
      return {
        ...base,
        tone: 'error',
        title: `${name} rejected the access token`,
        description:
          status.kind === 'local'
            ? 'Its token changed or was revoked. Retry to connect again.'
            : 'It may have been revoked. Create a new token on the server and enter it here.',
        canEditToken: status.kind === 'remote',
      }
    case 'incompatible':
      return {
        ...base,
        tone: 'error',
        title: `${name} runs a version this app cannot control`,
        description: `${status.version ? `The server runs LocalRouter ${status.version}. ` : ''}Install the same LocalRouter version on both sides.`,
      }
    case 'off':
      return {
        ...base,
        tone: 'off',
        title: `${name} is turned off`,
        description:
          status.kind === 'builtin'
            ? 'Apps on this phone cannot use it. Its settings are kept.'
            : 'This phone does not connect to it, and you get no notifications about it.',
        retryLabel: 'Turn on',
      }
    case 'failed':
      return {
        ...base,
        tone: 'error',
        title: 'The built-in server did not start',
        description: `Apps that use this ${thisDevice()}’s gateway cannot reach it.`,
      }
  }
}

export const CONTROL_GRANTS: { id: ControlGrant; label: string; description: string }[] = [
  { id: 'read', label: 'Read', description: 'See settings and status, without credentials or traffic' },
  { id: 'monitor', label: 'Monitor', description: 'See recorded traffic, logs, metrics and usage' },
  { id: 'configuration', label: 'Configuration', description: 'Change clients, routing, MCP servers, skills and settings' },
  { id: 'providers', label: 'Providers', description: 'Change providers, their credentials and models' },
  { id: 'intercept', label: 'Intercept', description: 'Answer approval requests' },
  { id: 'manage', label: 'Manage', description: 'Run programs on the server’s machine, change the machine, and manage remote control' },
  { id: 'secrets', label: 'Secrets', description: 'Reveal API keys and other credentials in plain text' },
]

export const ALL_GRANTS: ControlGrant[] = CONTROL_GRANTS.map((grant) => grant.id)
export const READ_ONLY_GRANTS: ControlGrant[] = ['read', 'monitor']

/** Where the server built into this app runs, and for how long. */
export function builtinSubtitle(): string {
  switch (phoneApp()) {
    case 'android':
      return 'Runs on this phone, also while the app is closed'
    case 'ios':
      return 'Runs on this phone while the app is open'
    case null:
      return 'Runs inside this app'
  }
}

/** Short summary of a token's access. Null means everything. */
export function grantsLabel(grants: readonly string[] | null): string {
  if (grants === null || ALL_GRANTS.every((grant) => grants.includes(grant))) return 'Full control'
  if (grants.length === READ_ONLY_GRANTS.length && READ_ONLY_GRANTS.every((grant) => grants.includes(grant))) {
    return 'Read-only'
  }
  const labels = grants.map((grant) => CONTROL_GRANTS.find((known) => known.id === grant)?.label ?? grant)
  return labels.length ? labels.join(', ') : 'No access'
}

/** Addresses only programs on the same machine can reach. */
export function isLoopbackHost(host: string): boolean {
  const bare = host.trim().toLowerCase().replace(/^\[|\]$/g, '')
  return bare === 'localhost' || bare === '::1' || /^127(\.\d{1,3}){3}$/.test(bare)
}
