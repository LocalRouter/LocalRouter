import { expect, test } from '@playwright/test'
import { pollUntil } from '../../../src/utils/poll'

const fail = () => Promise.reject(new Error('offline'))
const pending = () => Promise.resolve(null)
const done = () => Promise.resolve('done')

/** Ask with these answers in turn; resolves with how it ended. */
function run(asks: Array<() => Promise<string | null>>) {
  let asked = 0
  return new Promise<{ end: string; asked: number }>((resolve) => {
    pollUntil({
      every: 1,
      ask: () => asks[asked++](),
      onAnswer: (answer) => resolve({ end: answer, asked }),
      onGiveUp: (error) => resolve({ end: String(error), asked }),
    })
  })
}

test('a lost connection does not end the wait for a sign-in', async () => {
  expect(await run([fail, fail, pending, fail, fail, done])).toEqual({ end: 'done', asked: 6 })
})

test('three failures in a row do', async () => {
  expect(await run([pending, fail, fail, fail, done])).toEqual({ end: 'Error: offline', asked: 4 })
})

test('asks one question at a time and is silent once stopped', async () => {
  let asked = 0
  let answer: (value: string) => void = () => {}
  const ended: string[] = []
  const stop = pollUntil<string>({
    every: 1,
    ask: () => { asked++; return new Promise((resolve) => { answer = resolve }) },
    onAnswer: (value) => ended.push(value),
    onGiveUp: () => ended.push('gave up'),
  })
  await new Promise((resolve) => setTimeout(resolve, 30))
  expect(asked).toBe(1)
  stop()
  answer('done')
  await new Promise((resolve) => setTimeout(resolve, 10))
  expect(ended).toEqual([])
  expect(asked).toBe(1)
})
