import { readFileSync } from 'node:fs'
import { test, expect } from '@playwright/test'
import { ControlClient, ControlError, encodeArguments, follow, readLines, type ServerEvent } from '../../../src/browser/control-client'

const INFO = { api_version: 1, version: '1.0.0', name: 'home', os: 'linux', grants: ['read'] }
const json = (status: number, body: unknown) => new Response(JSON.stringify(body), { status })

function stream(...chunks: string[]) {
  const encoder = new TextEncoder()
  return new ReadableStream<Uint8Array>({
    start(controller) {
      chunks.forEach((chunk) => controller.enqueue(encoder.encode(chunk)))
      controller.close()
    },
  })
}

const client = (answer: (path: string, init: RequestInit) => Response | Promise<Response>) =>
  new ControlClient('lrc-1', (async (input, init) => answer(String(input), init!)) as typeof fetch)

test('events survive being split anywhere', async () => {
  const lines: string[] = []
  for await (const line of readLines(stream('{"a":', '1}\n{"b"', ':2}\n', '\n{"c":3}\nrest'))) lines.push(line)
  expect(lines).toEqual(['{"a":1}', '{"b":2}', '{"c":3}'])
})

test('arguments are encoded like the desktop app does', () => {
  expect(encodeArguments(undefined)).toBe('{}')
  expect(encodeArguments({ bytes: new Uint8Array([1, 2]), map: new Map([['a', 1]]), gone: undefined })).toBe('{"bytes":[1,2],"map":{"a":1}}')
})

test('a command rejects with its own error, and others with their message', async () => {
  let seen: { path: string; init: RequestInit } | undefined
  const ok = client((path, init) => { seen = { path, init }; return json(200, 'done') })
  expect(await ok.invoke('do_it', { clientId: 'x' })).toBe('done')
  expect(seen!.path).toBe('/control/v1/invoke/do_it')
  expect(seen!.init.body).toBe('{"clientId":"x"}')
  expect(new Headers(seen!.init.headers).get('x-localrouter-control-token')).toBe('lrc-1')
  await expect(client(() => json(422, { code: 7 })).invoke('x', {})).rejects.toEqual({ code: 7 })
  await expect(client(() => json(403, { error: 'missing: manage' })).invoke('x', {})).rejects.toBe('missing: manage')
  await expect(client(() => Promise.reject(new TypeError('fetch'))).invoke('x', {})).rejects.toBe('The server does not answer')
})

test('a rejected token and another version are told apart', async () => {
  const kind = (answer: Response) => client(() => answer).info().then(() => 'ok', (e: ControlError) => e.kind)
  expect(await kind(json(200, INFO))).toBe('ok')
  expect(await kind(json(401, { error: 'no' }))).toBe('unauthorized')
  expect(await kind(json(200, { ...INFO, api_version: 2 }))).toBe('incompatible')
  expect(await kind(new Response('Bad gateway', { status: 502 }))).toBe('unreachable')
})

test('it reconnects until access is lost', async () => {
  let attempts = 0
  const log: string[] = []
  await new Promise<void>((resolve) => {
    const flaky = client((path) => {
      if (path.endsWith('/info')) return ++attempts === 3 ? json(401, { error: 'revoked' }) : json(200, INFO)
      return new Response(stream('{"event":"control:heartbeat","payload":null}\n{"event":"clients-changed","payload":null}\n'))
    })
    follow(flaky, {
      onConnected: () => log.push('connected'),
      onEvent: ({ event }: ServerEvent) => log.push(event),
      onLost: (error) => { log.push(error.kind); if (error.kind === 'unauthorized') resolve() },
    }, { first: 1, longest: 2 })
  })
  const once = ['connected', 'control:heartbeat', 'clients-changed', 'unreachable']
  expect(log).toEqual([...once, ...once, 'unauthorized'])
  await new Promise((resolve) => setTimeout(resolve, 20))
  expect(attempts).toBe(3)
})

test('retry ends the pause', async () => {
  let attempts = 0
  const connection = follow({
    info: async () => { attempts++; throw new ControlError('unreachable', 'down') },
    events: async () => { throw new Error('unused') },
  }, { onConnected: () => {}, onEvent: () => {}, onLost: () => {} }, { first: 60_000, longest: 60_000 })
  await expect.poll(() => attempts).toBe(1)
  connection.retry()
  await expect.poll(() => attempts).toBe(2)
  connection.stop()
  connection.retry()
})

test('the app and the browser reload the same after events were missed', () => {
  const names = (file: string) => {
    const [, list] = readFileSync(file, 'utf8').match(/RELOAD_EVENTS[^=]*= \[([^\]]+)\]/)!
    return list.match(/(?<=["'])[a-z-]+(?=["'])/g)
  }
  const inBrowser = names('src/browser/bridge.ts')
  expect(inBrowser).toContain('events-missed')
  expect(names('src-tauri/src/backend/mod.rs')).toEqual(inBrowser)
})
