import { emit } from '@tauri-apps/api/event'
import type {
  AddServerParams,
  BackgroundService,
  ConnectionStatus,
  ControlGrant,
  ControlSettings,
  CreateControlTokenParams,
  CreatedControlToken,
  DetectedServer,
  DirEntry,
  DirListing,
  ListDirParams,
  OAuthCallbackAnswer,
  RemoveServerParams,
  RevokeControlTokenParams,
  ServerEntry,
  ServerProbe,
  SetServerEnabledParams,
  SwitchServerParams,
  TestServerParams,
  UpdateControlSettingsParams,
  UpdateServerParams,
} from '@app/types/tauri-commands'

const VERSION = '0.1.0-demo'
const ALL_GRANTS: ControlGrant[] = ['read', 'monitor', 'configuration', 'providers', 'intercept', 'manage', 'secrets']
const DEMO_FINGERPRINT =
  '3F:9A:C2:17:5E:88:0B:D4:61:2C:FE:73:90:A5:1D:4B:E6:38:07:BC:52:F1:8E:24:9D:60:C7:1A:B3:45:DA:6F'
const HOME_SERVER_FINGERPRINT =
  'A1:4C:77:E0:92:3B:5D:18:CF:06:84:B9:2E:F3:61:AA:57:0D:C8:94:1B:E2:70:3D:86:5F:19:B4:C0:2A:7E:D5'
const LOCAL_SERVER_URL = 'http://127.0.0.1:3625'

const wait = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms))
const newId = () => crypto.randomUUID()
const minutesAgo = (minutes: number) => new Date(Date.now() - minutes * 60_000).toISOString()

let servers: Omit<ServerEntry, 'active'>[] = [
  { id: 'builtin', name: 'Built-in server', kind: 'builtin', url: null, fingerprint: null, enabled: true },
  {
    id: '5b0f8f3e-6f0c-4c1e-9d0a-2f6a7f1f6c11',
    name: 'Home server',
    kind: 'remote',
    url: 'https://192.168.1.20:3625',
    fingerprint: HOME_SERVER_FINGERPRINT,
    enabled: true,
  },
]
let activeId = 'builtin'
let serviceInstalled = false

const entry = (server: Omit<ServerEntry, 'active'>): ServerEntry => ({ ...server, active: server.id === activeId })

function status(): ConnectionStatus {
  const server = servers.find((candidate) => candidate.id === activeId) ?? servers[0]
  return {
    server_id: server.id,
    server_name: server.name,
    kind: server.kind,
    state: server.enabled ? 'connected' : 'off',
    error: null,
    version: VERSION,
    os: server.kind === 'remote' ? 'linux' : 'macos',
    same_machine: server.kind !== 'remote',
    grants: server.kind === 'builtin' ? null : ALL_GRANTS,
  }
}

const serversChanged = () => void emit('servers-changed')

let control: ControlSettings = {
  enabled: false,
  required: false,
  separate: false,
  hosts: ['127.0.0.1'],
  port: 3627,
  tls: 'self_signed',
  urls: [],
  waiting: [],
  error: null,
  fingerprint: null,
  tokens: [
    { id: 'token-laptop', name: 'Laptop', grants: ALL_GRANTS, created_at: minutesAgo(60 * 24 * 12), last_used_at: minutesAgo(35) },
    { id: 'token-dashboard', name: 'Office dashboard', grants: ['read', 'monitor'], created_at: minutesAgo(60 * 24 * 3), last_used_at: null },
  ],
}

const controlChanged = () => void emit('control-settings-changed')

/** The files of the pretend server, for the path picker. */
const HOME = '/home/demo'
const demoFiles: Record<string, (string | [name: string, size: number])[]> = {
  '/': ['etc/', 'home/', 'srv/'],
  '/etc': ['localrouter/'],
  '/etc/localrouter': [['server.crt', 1874], ['server.key', 1704]],
  '/home': ['demo/'],
  [HOME]: ['models/', 'projects/', 'skills/', ['notes.txt', 2210]],
  [`${HOME}/models`]: [['README.md', 812], ['qwen3-8b-q4_k_m.gguf', 5_027_783_488]],
  [`${HOME}/projects`]: ['webapp/'],
  [`${HOME}/projects/webapp`]: [],
  [`${HOME}/skills`]: ['release-notes/', ['review.skill', 48_210]],
  [`${HOME}/skills/release-notes`]: [['SKILL.md', 3120]],
  '/srv': [],
}

function listDir(path: string | null): DirListing {
  const folder = path ? path.replace(/(.)\/+$/, '$1') : HOME
  const children = demoFiles[folder]
  if (!children) throw `Cannot open ${folder}: no such folder`
  const prefix = folder === '/' ? '/' : `${folder}/`
  return {
    path: folder,
    parent: folder === '/' ? null : folder.slice(0, folder.lastIndexOf('/')) || '/',
    entries: children.map((child): DirEntry => {
      if (typeof child !== 'string') return { name: child[0], path: prefix + child[0], is_dir: false, size: child[1] }
      const name = child.slice(0, -1)
      return { name, path: prefix + name, is_dir: true, size: null }
    }),
  }
}

/** Demo answers for the server switcher, Settings > Servers and the path picker. */
export const mockServers = {
  'list_servers': (): ServerEntry[] => servers.map(entry),
  'get_connection_status': (): ConnectionStatus => status(),
  'test_server': async (args: TestServerParams): Promise<ServerProbe> => {
    await wait(500)
    const url = new URL(args.url)
    const saved = servers.find((server) => server.id === args.id)
    const presented = url.protocol === 'https:' ? saved?.fingerprint ?? DEMO_FINGERPRINT : null
    if (presented !== null && args.fingerprint !== presented) {
      return { name: '', version: '', os: '', compatible: true, grants: [], fingerprint: presented, certificate_trusted: false }
    }
    if (args.token !== null && args.token.length < 4) throw 'The server rejected the access token'
    return {
      name: url.hostname,
      version: VERSION,
      os: 'linux',
      compatible: true,
      grants: ALL_GRANTS,
      fingerprint: presented,
      certificate_trusted: true,
    }
  },
  'add_server': (args: AddServerParams): ServerEntry => {
    const server = { id: newId(), name: args.name, kind: 'remote' as const, url: args.url, fingerprint: args.fingerprint, enabled: true }
    servers = [...servers, server]
    serversChanged()
    return entry(server)
  },
  'update_server': (args: UpdateServerParams): null => {
    servers = servers.map((server) =>
      server.id === args.id ? { ...server, name: args.name, url: args.url, fingerprint: args.fingerprint } : server,
    )
    serversChanged()
    return null
  },
  'remove_server': (args: RemoveServerParams): null => {
    if (args.id === activeId) throw 'Switch to another server before removing this one'
    servers = servers.filter((server) => server.id !== args.id)
    serversChanged()
    return null
  },
  'detect_local_server': (): DetectedServer | null => ({
    url: LOCAL_SERVER_URL,
    version: VERSION,
    pid: 48213,
    added_id: servers.find((server) => server.kind === 'local')?.id ?? null,
  }),
  'add_local_server': (): ServerEntry => {
    const server = { id: newId(), name: 'Background service', kind: 'local' as const, url: LOCAL_SERVER_URL, fingerprint: null, enabled: true }
    servers = [...servers, server]
    serversChanged()
    return entry(server)
  },
  'switch_server': async (args: SwitchServerParams): Promise<null> => {
    await wait(600)
    if (!servers.some((server) => server.id === args.id)) throw 'This server no longer exists'
    activeId = args.id
    servers = servers.map((server) => (server.id === args.id ? { ...server, enabled: true } : server))
    // The app reloads its page here; the demo only announces the change.
    void emit('connection-status-changed', status())
    serversChanged()
    return null
  },
  'set_server_enabled': (args: SetServerEnabledParams): null => {
    servers = servers.map((server) => (server.id === args.id ? { ...server, enabled: args.enabled } : server))
    if (args.id === activeId) void emit('connection-status-changed', status())
    serversChanged()
    return null
  },
  'get_background_service': (): BackgroundService => ({
    unavailable: null,
    installed: serviceInstalled,
    running: serviceInstalled,
    version: serviceInstalled ? VERSION : null,
  }),
  'install_background_service': async (): Promise<null> => {
    await wait(900)
    serviceInstalled = true
    if (!servers.some((server) => server.kind === 'local')) {
      servers = [...servers, { id: newId(), name: 'Background service', kind: 'local', url: null, fingerprint: null, enabled: true }]
    }
    activeId = servers.find((server) => server.kind === 'local')!.id
    void emit('connection-status-changed', status())
    serversChanged()
    return null
  },
  'remove_background_service': async (): Promise<null> => {
    await wait(900)
    serviceInstalled = false
    activeId = 'builtin'
    servers = servers.filter((server) => server.kind !== 'local')
    void emit('connection-status-changed', status())
    serversChanged()
    return null
  },
  'restart_background_service': (): null => null,
  'prepare_update': (): null => null,
  'resume_after_failed_update': (): null => null,
  // The demo has no gateway of its own.
  'get_gateway_base_url': (): string | null => null,
  'await_oauth_sign_in': (): boolean => true,
  'oauth_relay_callback': (): OAuthCallbackAnswer => ({ status: 200, html: '' }),

  'get_control_settings': (): ControlSettings => control,
  'update_control_settings': (args: UpdateControlSettingsParams): ControlSettings => {
    // The demo's gateway listens on this machine only, on port 3625.
    const encrypted = !args.separate || args.tls === 'self_signed'
    const all = !args.separate ? ['127.0.0.1'] : args.hosts.includes('0.0.0.0') ? ['192.168.1.105', '100.64.0.10'] : args.hosts
    const outside = all.filter((host) => host !== '127.0.0.1')
    const hosts = outside.length ? outside : all
    control = {
      ...control,
      ...args,
      urls: args.enabled ? hosts.map((host) => `${encrypted ? 'https' : 'http'}://${host}:${args.separate ? args.port : 3625}`) : [],
      fingerprint: encrypted ? DEMO_FINGERPRINT : null,
    }
    controlChanged()
    return control
  },
  'create_control_token': (args: CreateControlTokenParams): CreatedControlToken => {
    const id = newId()
    control = {
      ...control,
      tokens: [...control.tokens, { id, name: args.name, grants: args.grants, created_at: new Date().toISOString(), last_used_at: null }],
    }
    controlChanged()
    return { id, token: `lrc_demo_${newId().replace(/-/g, '')}` }
  },
  'revoke_control_token': (args: RevokeControlTokenParams): null => {
    control = { ...control, tokens: control.tokens.filter((token) => token.id !== args.id) }
    controlChanged()
    return null
  },
  'list_dir': (args: ListDirParams): DirListing => listDir(args.path),
}
