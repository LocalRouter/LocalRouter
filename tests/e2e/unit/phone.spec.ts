import { test, expect } from '@playwright/test'
import { BackStack, nextHistory } from '../../../src/lib/back'
import { isPhoneSystem, phoneSystem } from '../../../src/lib/host'
import { connectionProblem } from '../../../src/lib/server-connection'

const page = (open: boolean) => {
  const keys: string[] = []
  return {
    keys,
    querySelector: (() => (open ? {} : null)) as unknown as Document['querySelector'],
    dispatchEvent: (event: Event) => {
      keys.push((event as KeyboardEvent).key)
      return true
    },
  }
}

test.beforeAll(() => {
  // Not in Node.
  globalThis.KeyboardEvent ??= class extends Event {
    key: string
    constructor(type: string, init: KeyboardEventInit) {
      super(type, init)
      this.key = init.key ?? ''
    }
  } as typeof KeyboardEvent
})

test('going back asks the latest first', () => {
  const stack = new BackStack()
  const calls: string[] = []
  stack.add(() => calls.push('view'))
  const closeDetail = stack.add(() => calls.push('detail'))
  expect(stack.back(page(false))).toBe(true)
  closeDetail()
  expect(stack.back(page(false))).toBe(true)
  expect(calls).toEqual(['detail', 'view'])
})

test('going back with nothing open leaves the app', () => {
  expect(new BackStack().back(page(false))).toBe(false)
})

test('going back closes an open dialog and nothing behind it', () => {
  const stack = new BackStack()
  let called = false
  stack.add(() => (called = true))
  const dialog = page(true)
  expect(stack.back(dialog)).toBe(true)
  expect(dialog.keys).toEqual(['Escape'])
  expect(called).toBe(false)
})

test('returning to the last place is a step back, not a new one', () => {
  const [home, list, item] = ['home', 'list', 'item'].map((view) => ({ view, subTab: null }))
  const atItem = nextHistory(nextHistory([], home, list), list, item)
  expect(atItem).toEqual([home, list])
  expect(nextHistory(atItem, item, list)).toEqual([home])
  expect(nextHistory(atItem, item, home)).toEqual([home, list, item])
})

test('the history stays short', () => {
  let history: { n: number }[] = []
  for (let n = 0; n < 200; n++) history = nextHistory(history, { n }, { n: n + 1 })
  expect(history).toHaveLength(50)
  expect(history[history.length - 1]).toEqual({ n: 199 })
})

test('phones are told from computers', () => {
  const mac = 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15'
  expect(phoneSystem('Mozilla/5.0 (Linux; Android 16; SM-S918W; wv) AppleWebKit/537.36', 5)).toBe('android')
  expect(phoneSystem('Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)', 5)).toBe('ios')
  expect(phoneSystem(mac, 5)).toBe('ios')
  expect(phoneSystem(mac, 0)).toBeNull()
  expect(phoneSystem('Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36', 10)).toBeNull()
  expect(phoneSystem('Mozilla/5.0 (Windows NT 10.0; Win64; x64)', 10)).toBeNull()
  expect(isPhoneSystem('linux')).toBe(false)
  expect(isPhoneSystem(null)).toBe(false)
})

test('a server stopped from its notification can be started again', () => {
  const problem = connectionProblem({
    server_id: 'builtin', server_name: 'Built-in server', kind: 'builtin', state: 'disconnected',
    error: 'connection refused', version: '1.0.0', os: 'android', same_machine: true, grants: null,
  })
  expect(problem).toMatchObject({ tone: 'error', title: 'The server on this phone is stopped', detail: null })
})
