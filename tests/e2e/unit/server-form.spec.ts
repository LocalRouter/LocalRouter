import { test, expect } from '@playwright/test'
import type {
  AddServerParams,
  ServerEntry,
  ServerProbe,
  TestServerParams,
  UpdateServerParams,
} from '../../../src/types/tauri-commands'
import { isUnencryptedRemote, normalizeServerUrl, sameFingerprint, ServerForm } from '../../../src/lib/server-form'

const FINGERPRINT = 'AB:CD:EF'
const answer = (patch: Partial<ServerProbe> = {}): ServerProbe => ({
  name: 'home-box', version: '1.0.0', os: 'linux', compatible: true, grants: ['read'], fingerprint: FINGERPRINT,
  certificate_trusted: true, ...patch,
})
const untrusted = (fingerprint: string | null = FINGERPRINT) =>
  answer({ name: '', version: '', os: '', grants: [], fingerprint, certificate_trusted: false })

/** A server with a self-signed certificate, unless `test` says otherwise. */
function setup(server: ServerEntry | null = null, respond?: (params: TestServerParams) => ServerProbe) {
  const tests: TestServerParams[] = []
  const added: AddServerParams[] = []
  const updated: UpdateServerParams[] = []
  const form = new ServerForm(
    {
      test: async (params) => {
        tests.push(params)
        return respond ? respond(params) : params.fingerprint === FINGERPRINT ? answer() : untrusted()
      },
      add: async (params) => {
        added.push(params)
        return { id: 'new', name: params.name, kind: 'remote', url: params.url, fingerprint: params.fingerprint, active: false, enabled: true }
      },
      update: async (params) => { updated.push(params) },
    },
    server,
  )
  return { form, tests, added, updated }
}
const saved: ServerEntry = { id: 's1', name: 'Home', kind: 'remote', url: 'https://10.0.0.2:3627', fingerprint: FINGERPRINT, active: false, enabled: true }

test('a self-signed server is added only after its fingerprint is confirmed', async () => {
  const { form, tests, added } = setup()
  expect(form.canTest).toBe(false)
  form.setValues({ url: '10.0.0.2:3627/', token: ' secret ' })
  expect(form.canTest).toBe(true)

  await form.test()
  expect(form.getSnapshot()).toMatchObject({ step: 'fingerprint', offeredFingerprint: FINGERPRINT, fingerprintChanged: false, probe: null })
  expect(form.canSave).toBe(false)
  expect(await form.save()).toBe(false)
  expect(added).toEqual([])

  await form.confirmFingerprint()
  expect(form.getSnapshot()).toMatchObject({ step: 'verified', error: null, values: { name: 'home-box' } })
  expect(tests).toEqual([
    { url: 'https://10.0.0.2:3627', token: 'secret', fingerprint: null, id: null },
    { url: 'https://10.0.0.2:3627', token: 'secret', fingerprint: FINGERPRINT, id: null },
  ])

  expect(await form.save()).toMatchObject({ id: 'new' })
  expect(added).toEqual([{ name: 'home-box', url: 'https://10.0.0.2:3627', token: 'secret', fingerprint: FINGERPRINT }])
})

test('refusing the fingerprint goes back without trusting it', async () => {
  const { form, tests } = setup()
  form.setValues({ url: 'https://10.0.0.2:3627', token: 'secret' })
  await form.test()
  form.back()
  expect(form.getSnapshot().step).toBe('edit')
  await form.test()
  expect(tests.at(-1)?.fingerprint).toBeNull()
  expect(form.getSnapshot().step).toBe('fingerprint')
})

test('a confirmation covers only the certificate that was shown', async () => {
  const { form } = setup(null, (params) => (params.fingerprint === null ? untrusted('11:11') : untrusted('22:22')))
  form.setValues({ url: 'https://10.0.0.2', token: 'secret' })
  await form.test()
  await form.confirmFingerprint()
  expect(form.getSnapshot()).toMatchObject({ step: 'fingerprint', offeredFingerprint: '22:22', fingerprintChanged: true })
})

test('a certificate from a trusted authority is not pinned', async () => {
  const { form, added } = setup(null, () => answer())
  form.setValues({ url: 'https://router.example.com', token: 'secret', name: 'Work' })
  await form.test()
  expect(form.getSnapshot().step).toBe('verified')
  await form.save()
  expect(added[0]).toMatchObject({ name: 'Work', fingerprint: null })
})

test('failures are shown and keep the confirmed certificate', async () => {
  let reject = true
  const { form, tests } = setup(null, (params) => {
    if (params.fingerprint !== FINGERPRINT) return untrusted()
    if (reject) throw 'token rejected'
    return answer()
  })
  form.setValues({ url: 'https://10.0.0.2:3627', token: 'wrong' })
  await form.test()
  await form.confirmFingerprint()
  expect(form.getSnapshot()).toMatchObject({ step: 'edit', error: 'token rejected', busy: null })
  reject = false
  form.setValues({ token: 'right' })
  expect(form.getSnapshot().error).toBeNull()
  await form.test()
  expect(form.getSnapshot().step).toBe('verified')

  // Another address is another server.
  form.setValues({ url: 'https://10.0.0.3:3627' })
  expect(form.getSnapshot().step).toBe('edit')
  await form.test()
  expect(tests.at(-1)?.fingerprint).toBeNull()
})

test('incompatible and unverifiable servers cannot be saved', async () => {
  const old = setup(null, () => answer({ compatible: false, version: '0.0.1' })).form
  old.setValues({ url: 'https://10.0.0.2', token: 'secret' })
  await old.test()
  expect(old.getSnapshot().step).toBe('edit')
  expect(old.getSnapshot().error).toContain('0.0.1')
  expect(old.canSave).toBe(false)

  const blank = setup(null, () => untrusted(null)).form
  blank.setValues({ url: 'https://10.0.0.2', token: 'secret' })
  await blank.test()
  expect(blank.getSnapshot()).toMatchObject({ step: 'edit', offeredFingerprint: null })
  expect(blank.getSnapshot().error).toBeTruthy()
})

test('renaming a server needs no connection', async () => {
  const { form, tests, updated } = setup(saved)
  expect(form.canSave).toBe(false)
  form.setValues({ name: 'Basement' })
  expect(form.canSave).toBe(true)
  expect(await form.save()).toBe(true)
  expect(tests).toEqual([])
  expect(updated).toEqual([{ id: 's1', name: 'Basement', url: saved.url, token: null, fingerprint: FINGERPRINT }])
})

test('editing reuses the stored token and warns when the certificate changed', async () => {
  const { form, tests, updated } = setup(saved, (params) => (params.fingerprint === '99:99' ? answer({ fingerprint: '99:99' }) : untrusted('99:99')))
  expect(form.canTest).toBe(true)
  await form.test()
  expect(tests[0]).toEqual({ url: saved.url, token: null, fingerprint: FINGERPRINT, id: 's1' })
  expect(form.getSnapshot()).toMatchObject({ step: 'fingerprint', fingerprintChanged: true })
  await form.confirmFingerprint()
  await form.save()
  expect(updated).toEqual([{ id: 's1', name: 'Home', url: saved.url, token: null, fingerprint: '99:99' }])
})

test('addresses are completed and checked', () => {
  expect(normalizeServerUrl(' 10.0.0.2:3627/ ')).toBe('https://10.0.0.2:3627')
  expect(normalizeServerUrl('https://10.0.0.2:3625/control/')).toBe('https://10.0.0.2:3625')
  expect(normalizeServerUrl('localhost:3627')).toBe('http://localhost:3627')
  expect(normalizeServerUrl('127.0.0.1:3627')).toBe('http://127.0.0.1:3627')
  expect(normalizeServerUrl('[::1]:3627')).toBe('http://[::1]:3627')
  expect(normalizeServerUrl('http://box.lan:3627')).toBe('http://box.lan:3627')
  for (const bad of ['', '   ', 'ftp://box', 'https://', 'not a host']) expect(normalizeServerUrl(bad), bad).toBeNull()

  expect(isUnencryptedRemote('http://box.lan:3627')).toBe(true)
  expect(isUnencryptedRemote('http://127.0.0.1:3627')).toBe(false)
  expect(isUnencryptedRemote('box.lan')).toBe(false)

  expect(sameFingerprint('AB:CD', 'abcd')).toBe(true)
  expect(sameFingerprint(null, null)).toBe(false)
  expect(sameFingerprint('AB', 'AC')).toBe(false)
})
