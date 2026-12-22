import { test, expect } from '@playwright/test'
import { matchesFilters, PathPicker, type PickPathOptions } from '../../../src/lib/path-picker'

function setup(sameMachine: boolean, native: string | string[] | null = '/native/file') {
  const opened: PickPathOptions[] = []
  const picker = new PathPicker({
    isSameMachine: async () => sameMachine,
    openNative: async (options) => { opened.push(options); return native },
  })
  return { picker, opened }
}
const settle = () => new Promise((resolve) => setTimeout(resolve, 0))

test('the native dialog is used on the server’s own machine', async () => {
  const { picker, opened } = setup(true)
  const options = { directory: true, title: 'Pick' }
  expect(await picker.pick(options)).toBe('/native/file')
  expect(opened).toEqual([options])
  expect(picker.getSnapshot()).toBeNull()
})

test('another machine’s files are browsed instead, with the same results', async () => {
  const { picker, opened } = setup(false)
  const one = picker.pick({ title: 'One' })
  await settle()
  expect(picker.getSnapshot()).toEqual({ title: 'One' })
  picker.complete(['/srv/a'])
  expect(await one).toBe('/srv/a')
  expect(picker.getSnapshot()).toBeNull()

  const many = picker.pick({ multiple: true })
  await settle()
  picker.complete(['/srv/a', '/srv/b'])
  expect(await many).toEqual(['/srv/a', '/srv/b'])

  const cancelled = picker.pick({ multiple: true })
  await settle()
  picker.complete([])
  expect(await cancelled).toBeNull()
  expect(opened).toEqual([])
})

test('a second request cancels the first', async () => {
  const { picker } = setup(false)
  const first = picker.pick({ title: 'First' })
  await settle()
  const second = picker.pick({ title: 'Second' })
  expect(await first).toBeNull()
  expect(picker.getSnapshot()?.title).toBe('Second')
  picker.complete(['/srv'])
  expect(await second).toBe('/srv')
})

test('filters match extensions like the native dialog', () => {
  const gguf = [{ name: 'GGUF model', extensions: ['gguf'] }]
  expect(matchesFilters('model.GGUF', gguf)).toBe(true)
  expect(matchesFilters('modelgguf', gguf)).toBe(false)
  expect(matchesFilters('model.gguf.part', gguf)).toBe(false)
  expect(matchesFilters('anything', undefined)).toBe(true)
  expect(matchesFilters('anything', [{ name: 'All', extensions: ['*'] }])).toBe(true)
})
