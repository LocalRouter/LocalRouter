/**
 * The control API of the server this page came from (crates/lr-core/src/api).
 *
 * Kept free of React and Tauri imports so it can be unit tested.
 */

import type { ControlGrant } from '../types/tauri-commands'

export const GATEWAY_PATH = '/control/v1/gateway'
export const TOKEN_HEADER = 'x-localrouter-control-token'
const API_VERSION = 1

const RETRY_MS = { first: 1_000, longest: 30_000 }
/** The server sends something every 15 seconds. */
const SILENCE_MS = 45_000

export interface ServerInfo {
  api_version: number
  version: string
  name: string
  os: string
  grants: ControlGrant[]
}

export interface ServerEvent {
  event: string
  payload: unknown
}

export type ClientErrorKind = 'unauthorized' | 'incompatible' | 'unreachable' | 'refused'

export class ControlError extends Error {
  constructor(
    readonly kind: ClientErrorKind,
    message: string,
  ) {
    super(message)
  }
}

/** Encodes arguments the way Tauri does. */
export function encodeArguments(args: unknown): string {
  return JSON.stringify(args ?? {}, (_key, value: unknown) => {
    if (value instanceof Map) return Object.fromEntries(value)
    if (value instanceof Uint8Array) return Array.from(value)
    if (value instanceof ArrayBuffer) return Array.from(new Uint8Array(value))
    return value
  })
}

/** Splits a stream into its lines. */
export async function* readLines(body: ReadableStream<Uint8Array>): AsyncGenerator<string> {
  const reader = body.getReader()
  const decoder = new TextDecoder()
  let rest = ''
  try {
    for (;;) {
      const { done, value } = await reader.read()
      if (done) return
      const lines = (rest + decoder.decode(value, { stream: true })).split('\n')
      rest = lines.pop()!
      for (const line of lines) if (line) yield line
    }
  } finally {
    void reader.cancel().catch(() => {})
  }
}

export class ControlClient {
  constructor(
    readonly token: string,
    private readonly send: typeof fetch = (input, init) => fetch(input, init),
  ) {}

  private async request(path: string, init: RequestInit = {}): Promise<Response> {
    let response: Response
    try {
      response = await this.send(`/control/v1/${path}`, {
        ...init,
        headers: { ...init.headers, [TOKEN_HEADER]: this.token },
        cache: 'no-store',
      })
    } catch {
      throw new ControlError('unreachable', 'The server does not answer')
    }
    if (response.ok || response.status === 422) return response
    const answer = (await response.json().catch(() => null)) as { error?: string } | null
    const message = answer?.error ?? `The server answered ${response.status}`
    if (response.status === 401) throw new ControlError('unauthorized', message)
    throw new ControlError(answer?.error ? 'refused' : 'unreachable', message)
  }

  async info(): Promise<ServerInfo> {
    const info = (await (await this.request('info')).json()) as ServerInfo
    if (info.api_version !== API_VERSION) {
      throw new ControlError('incompatible', `The server runs LocalRouter ${info.version}. Reload this page.`)
    }
    return info
  }

  /** Rejects with the command's own error, like Tauri's `invoke`. */
  async invoke(command: string, args: unknown): Promise<unknown> {
    let response: Response
    try {
      response = await this.request(`invoke/${encodeURIComponent(command)}`, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: encodeArguments(args),
      })
    } catch (error) {
      throw error instanceof ControlError ? error.message : error
    }
    const result: unknown = await response.json()
    if (!response.ok) throw result
    return result
  }

  /**
   * Hands on every event until the stream breaks, then throws why. The first
   * one is a heartbeat: from then on nothing is missed.
   */
  async events(onEvent: (event: ServerEvent) => void, stop: AbortSignal): Promise<never> {
    const abort = new AbortController()
    const cancel = () => abort.abort()
    stop.addEventListener('abort', cancel)
    let silence: ReturnType<typeof setTimeout> | undefined
    const heard = () => {
      clearTimeout(silence)
      silence = setTimeout(cancel, SILENCE_MS)
    }
    try {
      heard()
      const response = await this.request('events', { signal: abort.signal })
      if (!response.body) throw new ControlError('unreachable', 'The server sent no events')
      for await (const line of readLines(response.body)) {
        heard()
        onEvent(JSON.parse(line) as ServerEvent)
      }
      throw new ControlError('unreachable', 'The server closed the connection')
    } catch (error) {
      if (error instanceof ControlError) throw error
      throw new ControlError('unreachable', 'The connection to the server broke')
    } finally {
      clearTimeout(silence)
      stop.removeEventListener('abort', cancel)
      cancel()
    }
  }
}

export interface FollowCallbacks {
  onEvent(event: ServerEvent): void
  onConnected(info: ServerInfo): void
  onLost(error: ControlError): void
}

/** Stays connected until stopped, or access is lost. */
export function follow(client: Pick<ControlClient, 'info' | 'events'>, callbacks: FollowCallbacks, retry = RETRY_MS) {
  const stop = new AbortController()
  let endPause = () => {}
  const run = async () => {
    let pause = retry.first
    while (!stop.signal.aborted) {
      try {
        const info = await client.info()
        let attached = false
        await client.events((event) => {
          if (!attached) {
            attached = true
            pause = retry.first
            callbacks.onConnected(info)
          }
          callbacks.onEvent(event)
        }, stop.signal)
      } catch (error) {
        if (stop.signal.aborted) return
        const lost = error instanceof ControlError ? error : new ControlError('unreachable', String(error))
        callbacks.onLost(lost)
        if (lost.kind === 'unauthorized') return
      }
      let ended = false
      await new Promise<void>((resolve) => {
        const timer = setTimeout(resolve, pause)
        endPause = () => {
          ended = true
          clearTimeout(timer)
          resolve()
        }
      })
      endPause = () => {}
      pause = ended ? retry.first : Math.min(pause * 2, retry.longest)
    }
  }
  void run()
  return {
    stop: () => stop.abort(),
    /** Try again now instead of after the pause. */
    retry: () => endPause(),
  }
}
