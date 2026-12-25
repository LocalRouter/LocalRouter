import { test, expect } from '@playwright/test'
import type { BackgroundService, ConnectionState, ConnectionStatus, ServerEntry } from '../../../src/types/tauri-commands'
import {
  ALL_GRANTS,
  connectionProblem,
  grantsLabel,
  isLoopbackHost,
  isSameMachine,
  ServerConnectionStore,
  statusTone,
  type ServerBackend,
} from '../../../src/lib/server-connection'
import {
  controlDraft,
  draftDiffers,
  encryptionRequired,
  presetGrants, reachesOnlyItself,
  resolveControlDraft,
  selectHost,
} from '../../../src/lib/control-settings'

const builtin: ServerEntry = { id: 'builtin', name: 'Built-in server', kind: 'builtin', url: null, fingerprint: null, active: true, enabled: true }
const home: ServerEntry = { id: 'home', name: 'Home server', kind: 'remote', url: 'https://10.0.0.2:3627', fingerprint: 'AB:CD', active: false, enabled: true }

const status = (patch: Partial<ConnectionStatus> = {}): ConnectionStatus => ({
  server_id: 'builtin', server_name: 'Built-in server', kind: 'builtin', state: 'connected', error: null,
  version: '1.0.0', os: 'macos', same_machine: true, grants: null, ...patch,
})
const homeStatus = (patch: Partial<ConnectionStatus> = {}) =>
  status({ server_id: 'home', server_name: 'Home server', kind: 'remote', same_machine: false, ...patch })

function setup(patch: Partial<ServerBackend> = {}) {
  const switched: string[] = []
  const errors: [string, unknown][] = []
  const store = new ServerConnectionStore(
    {
      getStatus: async () => status(),
      listServers: async () => [builtin, home],
      detectLocal: async () => null,
      addLocal: async () => { throw 'no server found' },
      switchTo: async (id) => { switched.push(id) },
      setEnabled: async () => {},
      getService: async () => null,
      installService: async () => {},
      removeService: async () => {},
      restartService: async () => {},
      ...patch,
    },
    { onError: (title, error) => errors.push([title, error]) },
  )
  return { store, switched, errors }
}

function silenceErrors(run: () => Promise<void>) {
  const original = console.error
  console.error = () => {}
  return run().finally(() => { console.error = original })
}

test('switching happens at once, because the built-in server keeps running', async () => {
  const fromBuiltin = setup()
  await fromBuiltin.store.ready()
  await fromBuiltin.store.requestSwitch(home)
  expect(fromBuiltin.switched).toEqual(['home'])

  const fromRemote = setup({ getStatus: async () => homeStatus() })
  await fromRemote.store.ready()
  await fromRemote.store.requestSwitch(builtin)
  expect(fromRemote.switched).toEqual(['builtin'])

  // The current server is reconnected to.
  const retry = setup()
  await retry.store.ready()
  await retry.store.requestSwitch({ id: 'builtin' })
  expect(retry.switched).toEqual(['builtin'])
})

test('a switch reports progress, runs once at a time and surfaces the rejection', async () => {
  let reject = (_: unknown) => {}
  let calls = 0
  const { store, errors } = setup({
    getStatus: async () => homeStatus(),
    switchTo: () => { calls++; return new Promise((_, no) => { reject = no }) },
  })
  await store.ready()
  const switching = store.requestSwitch(builtin)
  expect(store.getSnapshot().switchingTo).toBe('builtin')
  await store.requestSwitch(home)
  expect(calls).toBe(1)
  reject('connection refused')
  await switching
  expect(store.getSnapshot().switchingTo).toBeNull()
  expect(store.getSnapshot().status?.server_id).toBe('home')
  expect(errors).toEqual([['Could not connect to Built-in server', 'connection refused']])
})

test('a server is turned off and on once at a time', async () => {
  const asked: [string, boolean][] = []
  let finish = () => {}
  const { store, switched, errors } = setup({
    setEnabled: (id, enabled) => {
      asked.push([id, enabled])
      return new Promise((resolve, reject) => { finish = enabled ? () => reject('no reason') : resolve })
    },
  })
  await store.ready()
  const turning = store.setEnabled(home, false)
  expect(store.getSnapshot().turning).toBe('home')
  await store.setEnabled(builtin, false)
  finish()
  await turning
  expect([store.getSnapshot().turning, errors, switched]).toEqual([null, [], []])

  const failing = store.setEnabled(home, true)
  finish()
  await failing
  expect(store.getSnapshot().turning).toBeNull()
  expect(errors).toEqual([['Home server was not turned on', 'no reason']])
  expect(asked).toEqual([['home', false], ['home', true]])
})

test('the detected local server is paired and then switched to', async () => {
  const local: ServerEntry = { id: 'local', name: 'Service', kind: 'local', url: 'http://127.0.0.1:3627', fingerprint: null, active: false, enabled: true }
  let servers = [builtin]
  const { store, switched } = setup({
    listServers: async () => servers,
    detectLocal: async () => ({ url: local.url!, version: '1.0.0', pid: 7, added_id: servers.includes(local) ? 'local' : null }),
    addLocal: async () => { servers = [builtin, local]; return local },
  })
  await store.ready()
  await store.detectLocal()
  expect(store.getSnapshot().detected?.added_id).toBeNull()
  await store.connectToDetected()
  expect(store.getSnapshot().detected?.added_id).toBe('local')
  expect(switched).toEqual(['local'])

  const failing = setup()
  await failing.store.ready()
  await failing.store.connectToDetected()
  expect(failing.store.getSnapshot().addingLocal).toBe(false)
  expect(failing.errors).toEqual([['Could not connect to the server on this computer', 'no server found']])
})

test('the built-in server is only reached by removing the background service', async () => {
  let installed = true
  const { store, switched } = setup({
    getStatus: async () => homeStatus(),
    getService: async (): Promise<BackgroundService> => ({ unavailable: null, installed, running: installed, version: '1.0.0' }),
    removeService: async () => { installed = false },
  })
  await store.ready()
  await store.requestSwitch(builtin)
  expect(store.getSnapshot().serviceDialog).toBe('remove')
  store.closeServiceDialog()
  expect([switched, installed]).toEqual([[], true])

  await store.requestSwitch(builtin)
  const removing = store.confirmServiceDialog()
  expect(store.getSnapshot()).toMatchObject({ serviceDialog: null, serviceTask: 'remove' })
  // Nothing else changes the server meanwhile.
  await store.requestSwitch(home)
  await removing
  expect(store.getSnapshot()).toMatchObject({ serviceTask: null, service: { installed: false } })
  await store.requestSwitch(builtin)
  expect(switched).toEqual(['builtin'])
})

test('a service that cannot be installed says why', async () => {
  const { store, errors } = setup({ installService: async () => { throw 'port 3627 is in use' } })
  await store.ready()
  store.openServiceDialog('install')
  await store.confirmServiceDialog()
  expect(store.getSnapshot().serviceTask).toBeNull()
  expect(errors).toEqual([['The background service was not installed', 'port 3627 is in use']])
})

test('failing commands leave usable defaults', () => silenceErrors(async () => {
  const fail = async () => { throw 'unreachable' }
  const { store } = setup({ getStatus: fail, listServers: fail, detectLocal: fail })
  await store.ready()
  await store.detectLocal()
  const state = store.getSnapshot()
  expect(state.status).toBeNull()
  expect(state.servers).toEqual([])
  expect(isSameMachine(state.status)).toBe(true)
  expect(connectionProblem(state.status)).toBeNull()
  expect(statusTone(state.status)).toBe('unknown')
}))

test('a pushed status wins over an older answer still in flight', async () => {
  let answer = (_: ConnectionStatus) => {}
  const { store } = setup({ getStatus: () => new Promise((resolve) => { answer = resolve }) })
  const ready = store.ready()
  store.applyStatus(homeStatus({ state: 'disconnected' }))
  answer(status())
  await ready
  expect(store.getSnapshot().status?.state).toBe('disconnected')
})

test('views load again only when a server unreachable at startup connects', () => {
  const late = setup().store
  late.applyStatus(homeStatus({ state: 'connecting' }))
  late.applyStatus(homeStatus({ state: 'disconnected' }))
  expect(late.getSnapshot().epoch).toBe(0)
  late.applyStatus(homeStatus())
  expect(late.getSnapshot().epoch).toBe(1)
  // A later drop must not discard what the user is editing.
  late.applyStatus(homeStatus({ state: 'disconnected' }))
  late.applyStatus(homeStatus())
  expect(late.getSnapshot().epoch).toBe(1)

  // Commands wait while connecting, so nothing has to load again.
  const prompt = setup().store
  prompt.applyStatus(homeStatus({ state: 'connecting' }))
  prompt.applyStatus(status())
  prompt.applyStatus(status())
  expect(prompt.getSnapshot().epoch).toBe(0)
})

test('every state but connected is explained, with its error', () => {
  expect(connectionProblem(homeStatus())).toBeNull()
  const states: ConnectionState[] = ['connecting', 'disconnected', 'unauthorized', 'incompatible', 'failed']
  for (const state of states) {
    const problem = connectionProblem(homeStatus({ state, error: 'the reason', version: '9.9.9' }))
    expect(problem?.title, state).toBeTruthy()
    expect(problem?.detail, state).toBe('the reason')
    expect(problem?.tone, state).toBe(state === 'connecting' || state === 'disconnected' ? 'progress' : 'error')
  }
  expect(connectionProblem(homeStatus({ state: 'disconnected' }))?.title).toContain('Reconnecting')
  expect(connectionProblem(homeStatus({ state: 'incompatible', version: '9.9.9' }))?.description).toContain('9.9.9')
  expect(connectionProblem(homeStatus({ state: 'unauthorized' }))?.canEditToken).toBe(true)
  const off = connectionProblem(homeStatus({ state: 'off' }))
  expect([off?.tone, off?.title, off?.retryLabel]).toEqual(['off', 'Home server is turned off', 'Turn on'])
  expect(connectionProblem(status({ state: 'off' }))?.description).toContain('Apps on this phone cannot use it')
  // The token of a local server is read from its file, never typed.
  expect(connectionProblem(homeStatus({ state: 'unauthorized', kind: 'local' }))?.canEditToken).toBe(false)
})

test('access is summarized', () => {
  expect(grantsLabel(null)).toBe('Full control')
  expect(grantsLabel([...ALL_GRANTS].reverse())).toBe('Full control')
  expect(grantsLabel(['monitor', 'read'])).toBe('Read-only')
  expect(grantsLabel(['read', 'providers', 'later'])).toBe('Read, Providers, later')
  expect(grantsLabel([])).toBe('No access')
  expect(presetGrants('full', [])).toEqual(ALL_GRANTS)
  expect(presetGrants('read-only', ['secrets'])).toEqual(['read', 'monitor'])
  expect(presetGrants('custom', ['manage'])).toEqual(['read', 'manage'])
})

test('remote control is always encrypted off the machine', () => {
  for (const host of ['127.0.0.1', '127.1.2.3', '::1', '[::1]', 'localhost']) expect(isLoopbackHost(host), host).toBe(true)
  for (const host of ['0.0.0.0', '::', '192.168.1.2', '127.0.0.1.example.com', '']) expect(isLoopbackHost(host), host).toBe(false)

  const saved = { separate: true, hosts: ['127.0.0.1'], port: 3627, tls: 'off' as const }
  const settings = { ...saved, enabled: true, required: false, urls: [], waiting: [], error: null, fingerprint: null, tokens: [] }
  const draft = controlDraft(saved)
  expect(draftDiffers(draft, settings)).toBe(false)
  expect(resolveControlDraft(draft, settings)).toEqual({ params: { enabled: true, ...saved } })

  const tailscale = selectHost(draft.hosts, '100.64.0.10', true)
  expect(tailscale).toEqual(['127.0.0.1', '100.64.0.10'])
  expect(selectHost(tailscale, '0.0.0.0', true)).toEqual(['0.0.0.0'])
  expect(selectHost(['0.0.0.0'], '100.64.0.10', true)).toEqual(['100.64.0.10'])
  expect(draftDiffers({ ...draft, tls: 'self_signed', hosts: [...tailscale].reverse() }, { ...settings, tls: 'self_signed', hosts: tailscale })).toBe(false)

  const open = { ...draft, hosts: tailscale }
  expect(encryptionRequired(open)).toBe(true)
  expect(draftDiffers(open, settings)).toBe(true)
  expect(resolveControlDraft(open, settings)).toEqual({ params: { enabled: true, separate: true, hosts: tailscale, port: 3627, tls: 'self_signed' } })

  expect(resolveControlDraft({ ...draft, hosts: [] }, settings)).toHaveProperty('error')
  for (const port of ['', '0', '70000', '3627x', '1e3']) {
    expect(resolveControlDraft({ ...draft, port }, settings), port).toHaveProperty('error')
  }

  // On the server's port the address is not remote control's to choose.
  const shared = { ...draft, separate: false, hosts: [], port: 'x' }
  expect(draftDiffers(shared, settings)).toBe(true)
  expect(draftDiffers(shared, { ...settings, separate: false })).toBe(false)
  expect(resolveControlDraft(shared, settings)).toEqual({ params: { enabled: true, ...saved, separate: false } })

  expect(reachesOnlyItself(['https://127.0.0.1:3625'])).toBe(true)
  expect(reachesOnlyItself(['https://127.0.0.1:3625', 'https://100.64.0.10:3625'])).toBe(false)
  expect(reachesOnlyItself([])).toBe(false)
})
