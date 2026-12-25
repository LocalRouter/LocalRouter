/**
 * Adding or editing a server: test it, have the user confirm an unknown
 * certificate, then save.
 *
 * The access token is only sent to a server whose certificate is trusted, so
 * the first test of a self-signed server comes back with its fingerprint and
 * nothing else. After the user confirms it, the test runs again with that
 * fingerprint and reaches the server itself.
 */

import type {
  AddServerParams,
  ServerEntry,
  ServerProbe,
  TestServerParams,
  UpdateServerParams,
} from '../types/tauri-commands'
import { errorMessage } from '../utils/errors'
import { isLoopbackHost } from './server-connection'

export interface ServerFormBackend {
  test(params: TestServerParams): Promise<ServerProbe>
  add(params: AddServerParams): Promise<ServerEntry>
  update(params: UpdateServerParams): Promise<void>
}

export interface ServerFormValues {
  name: string
  url: string
  token: string
}

/**
 * - `edit`: entering the details
 * - `fingerprint`: the user compares the certificate with the server's
 * - `verified`: the test passed; ready to save
 */
export type ServerFormStep = 'edit' | 'fingerprint' | 'verified'

export interface ServerFormState {
  step: ServerFormStep
  values: ServerFormValues
  busy: 'testing' | 'saving' | null
  error: string | null
  /** Certificate waiting for confirmation, in the `fingerprint` step. */
  offeredFingerprint: string | null
  /** The offered certificate replaces one that was trusted before. */
  fingerprintChanged: boolean
  /** The server's answer, in the `verified` step. */
  probe: ServerProbe | null
}

export function sameFingerprint(a: string | null | undefined, b: string | null | undefined): boolean {
  const bare = (value: string | null | undefined) => (value ?? '').replace(/[^0-9a-f]/gi, '').toLowerCase()
  return bare(a) !== '' && bare(a) === bare(b)
}

/**
 * Completes an address typed without a scheme: HTTPS, except on this machine,
 * where servers do not encrypt by default. The browser UI's address will do.
 * Returns null when unusable.
 */
export function normalizeServerUrl(input: string): string | null {
  const text = input.trim()
  if (!text) return null
  let candidate = text
  if (!/^[a-z][a-z0-9+.-]*:\/\//i.test(text)) {
    try {
      candidate = `${isLoopbackHost(new URL(`http://${text}`).hostname) ? 'http' : 'https'}://${text}`
    } catch {
      return null
    }
  }
  try {
    const url = new URL(candidate)
    if ((url.protocol !== 'http:' && url.protocol !== 'https:') || !url.hostname) return null
    return candidate.replace(/\/+$/, '').replace(/\/control$/, '')
  } catch {
    return null
  }
}

/** The token would cross the network in plain text. */
export function isUnencryptedRemote(input: string): boolean {
  const url = normalizeServerUrl(input)
  if (!url) return false
  const parsed = new URL(url)
  return parsed.protocol === 'http:' && !isLoopbackHost(parsed.hostname)
}

function sameUrl(a: string, b: string | null): boolean {
  return a === (b ?? '') || normalizeServerUrl(a) === normalizeServerUrl(b ?? '')
}

export class ServerForm {
  private state: ServerFormState
  private listeners = new Set<() => void>()
  /** Certificate the server must present: stored earlier, or just confirmed. */
  private fingerprint: string | null

  constructor(
    private readonly backend: ServerFormBackend,
    readonly server: ServerEntry | null = null,
  ) {
    this.fingerprint = server?.fingerprint ?? null
    this.state = {
      step: 'edit',
      values: { name: server?.name ?? '', url: server?.url ?? '', token: '' },
      busy: null,
      error: null,
      offeredFingerprint: null,
      fingerprintChanged: false,
      probe: null,
    }
  }

  getSnapshot = (): ServerFormState => this.state

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener)
    return () => {
      this.listeners.delete(listener)
    }
  }

  /** Changing where or how to connect makes an earlier test meaningless. */
  setValues(patch: Partial<ServerFormValues>) {
    if (this.state.busy) return
    const values = { ...this.state.values, ...patch }
    const connectionChanged = values.url !== this.state.values.url || values.token !== this.state.values.token
    if (values.url !== this.state.values.url) this.fingerprint = this.storedFingerprint(values.url)
    this.update(
      connectionChanged
        ? { values, step: 'edit', probe: null, offeredFingerprint: null, fingerprintChanged: false, error: null }
        : { values, error: null },
    )
  }

  back() {
    if (this.state.busy) return
    this.update({ step: 'edit', probe: null, offeredFingerprint: null, fingerprintChanged: false, error: null })
  }

  get canTest(): boolean {
    const { values, busy } = this.state
    return !busy && normalizeServerUrl(values.url) !== null && (this.server !== null || values.token.trim() !== '')
  }

  /** Saving takes a passed test, unless only the name of a known server changes. */
  get canSave(): boolean {
    const { values, busy, step } = this.state
    if (busy || values.name.trim() === '') return false
    return step === 'verified' || (step === 'edit' && this.sameConnection && values.name.trim() !== this.server?.name)
  }

  private get sameConnection(): boolean {
    const { values } = this.state
    return (
      this.server !== null &&
      values.token.trim() === '' &&
      sameUrl(values.url, this.server.url)
    )
  }

  /** Contacts the server and moves to the next step. */
  async test(): Promise<void> {
    if (this.state.busy) return
    const url = normalizeServerUrl(this.state.values.url)
    if (!url) {
      this.update({ error: 'Enter the server’s address, for example https://192.168.1.20:3625' })
      return
    }
    const token = this.state.values.token.trim() || null
    this.update({ busy: 'testing', error: null })
    try {
      const probe = await this.backend.test({ url, token, fingerprint: this.fingerprint, id: this.server?.id ?? null })
      if (!probe.certificate_trusted) {
        if (!probe.fingerprint) {
          this.fail('The server’s certificate could not be verified.')
          return
        }
        this.update({
          busy: null,
          step: 'fingerprint',
          offeredFingerprint: probe.fingerprint,
          fingerprintChanged: this.fingerprint !== null && !sameFingerprint(this.fingerprint, probe.fingerprint),
          probe: null,
        })
        return
      }
      if (!probe.compatible) {
        this.fail(
          `The server runs LocalRouter ${probe.version}, which this app cannot control. Install the same version on both sides.`,
        )
        return
      }
      // Only pin a certificate the user confirmed; one signed by a trusted
      // authority may be renewed at any time.
      if (!sameFingerprint(this.fingerprint, probe.fingerprint)) this.fingerprint = null
      const name = this.state.values.name.trim() || probe.name || new URL(url).hostname
      this.update({
        busy: null,
        step: 'verified',
        probe,
        offeredFingerprint: null,
        fingerprintChanged: false,
        values: { ...this.state.values, name },
      })
    } catch (error) {
      this.fail(errorMessage(error))
    }
  }

  /** The user checked that the offered certificate is the server's. */
  async confirmFingerprint(): Promise<void> {
    if (this.state.busy || this.state.step !== 'fingerprint') return
    this.fingerprint = this.state.offeredFingerprint
    await this.test()
  }

  /** Saves a tested server, or a new name. Resolves to false when it failed. */
  async save(): Promise<ServerEntry | boolean> {
    if (!this.canSave) return false
    const { values, step } = this.state
    const name = values.name.trim()
    const token = values.token.trim()
    this.update({ busy: 'saving', error: null })
    try {
      let result: ServerEntry | boolean = true
      if (this.server) {
        const url = this.sameConnection ? this.server.url ?? '' : normalizeServerUrl(values.url)!
        const fingerprint = step === 'verified' ? this.fingerprint : this.server.fingerprint
        await this.backend.update({ id: this.server.id, name, url, token: token || null, fingerprint })
      } else {
        result = await this.backend.add({
          name,
          url: normalizeServerUrl(values.url)!,
          token,
          fingerprint: this.fingerprint,
        })
      }
      this.update({ busy: null })
      return result
    } catch (error) {
      this.update({ busy: null, error: errorMessage(error) })
      return false
    }
  }

  /** The stored certificate only vouches for the address it was stored for. */
  private storedFingerprint(url: string): string | null {
    return this.server && sameUrl(url, this.server.url) ? this.server.fingerprint : null
  }

  /** Back to the details. A confirmed certificate stays confirmed. */
  private fail(error: string) {
    this.update({ busy: null, step: 'edit', probe: null, offeredFingerprint: null, fingerprintChanged: false, error })
  }

  private update(patch: Partial<ServerFormState>) {
    this.state = { ...this.state, ...patch }
    this.listeners.forEach((listener) => listener())
  }
}
