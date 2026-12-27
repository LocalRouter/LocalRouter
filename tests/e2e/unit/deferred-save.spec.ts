import { test, expect } from '@playwright/test'
import { DeferredSave } from '../../../src/lib/deferred-save'

test('a value that is being typed is saved once, when the field is left', async () => {
  const saved: string[] = []
  const save = new DeferredSave()
  for (const value of ['h', 'htt', 'http://host']) {
    save.hold(async () => { saved.push(value) })
  }
  await new Promise(resolve => setTimeout(resolve, 20))
  expect(saved).toEqual([])
  await save.flush()
  await save.flush()
  expect(saved).toEqual(['http://host'])
})

test('a held change is saved after its pause', async () => {
  const saved: string[] = []
  const save = new DeferredSave()
  save.hold(async () => { saved.push('on') }, 5)
  await expect.poll(() => saved).toEqual(['on'])
})

test('saves run one after the other, also after one that failed', async () => {
  const order: string[] = []
  const save = new DeferredSave()
  save.hold(async () => {
    await new Promise(resolve => setTimeout(resolve, 20))
    order.push('first')
    throw new Error('refused')
  })
  void save.flush()
  save.hold(async () => { order.push('second') })
  await save.flush()
  expect(order).toEqual(['first', 'second'])
})
