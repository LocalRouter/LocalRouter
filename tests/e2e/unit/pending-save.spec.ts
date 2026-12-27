import { test, expect } from '@playwright/test'
import { formChange, PendingSave } from '../../../src/utils/pending-save'

type Edits = Record<string, unknown>
const later = (ms: number) => new Promise(resolve => setTimeout(resolve, ms))

function recorder(fail = false) {
  const saved: [string, Edits][] = []
  const pending = new PendingSave<Edits>(20, async (id, edits) => {
    saved.push([id, edits])
    if (fail) throw new Error('refused')
  }, (a, b) => ({ ...a, ...b }))
  return { saved, pending }
}

test('edits are merged and saved once', async () => {
  const { saved, pending } = recorder()
  pending.add('a', { permission: 'ask' })
  pending.add('a', { permission: 'off', limits: 1 })
  expect(pending.pending('a')).toEqual({ permission: 'off', limits: 1 })
  expect(pending.pending('b')).toBeNull()
  expect(saved).toEqual([])
  await later(50)
  expect(saved).toEqual([['a', { permission: 'off', limits: 1 }]])
  expect(pending.pending('a')).toBeNull()
})

test('leaving saves what waits, and only once', async () => {
  const { saved, pending } = recorder()
  await pending.flush()
  expect(saved).toEqual([])
  pending.add('a', { permission: 'off' })
  await pending.flush()
  await later(40)
  expect(saved).toEqual([['a', { permission: 'off' }]])
})

test('edits to another client do not carry over those to the first', async () => {
  const { saved, pending } = recorder()
  pending.add('a', { permission: 'off' })
  pending.add('b', { limits: 2 })
  await pending.flush()
  expect(saved).toEqual([['a', { permission: 'off' }], ['b', { limits: 2 }]])
})

test('a failure reaches whoever waits for the save', async () => {
  const { saved, pending } = recorder(true)
  pending.add('a', { permission: 'off' })
  await expect(pending.flush()).rejects.toThrow('refused')
  pending.add('a', { permission: 'off' })
  await later(40)
  expect(saved).toHaveLength(2)
})

test('saves do not overtake each other', async () => {
  const log: string[] = []
  const pending = new PendingSave<string>(5, async (_, text) => {
    log.push(`start ${text}`)
    await later(text === 'first' ? 40 : 1)
    log.push(`end ${text}`)
  })
  pending.add('a', 'first')
  await later(15)
  pending.add('a', 'second')
  await pending.flush()
  expect(log).toEqual(['start first', 'end first', 'start second', 'end second'])
})

test('the form of what was left is never saved for what is shown now', () => {
  const owner = { id: 'a', saved: 'name: A' }
  expect(formChange(owner, 'a', 'name: A2')).toEqual({ id: 'a', edited: true })
  expect(formChange(owner, 'a', 'name: A')).toEqual({ id: 'a', edited: false })
  expect(formChange(owner, 'b', 'name: A2')).toBeNull()
  expect(formChange(owner, null, 'name: A2')).toBeNull()
  expect(formChange(null, 'b', 'name: A2')).toBeNull()
})

test('a value that is being typed is saved once, when the field is left', async () => {
  const { saved, pending } = recorder()
  for (const url of ['h', 'htt', 'http://host']) pending.hold('a', { url })
  await later(50)
  expect(saved).toEqual([])
  await pending.flush()
  await pending.flush()
  expect(saved).toEqual([['a', { url: 'http://host' }]])
})
