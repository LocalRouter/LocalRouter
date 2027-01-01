import { expect, test } from '@playwright/test'
import { changesOf, lockAfter, lockChoices, lockValue, missingFields, OWN_TIME, ownMinutes, startValues, statusText } from '../../../src/utils/password-managers'
import type { PasswordLockAfter, PasswordManagerField, PasswordManagerInfo, PasswordManagerStatus } from '../../../src/types/tauri-commands'

const field = (key: string, more: Partial<PasswordManagerField> = {}): PasswordManagerField =>
  ({ key, label: key.toUpperCase(), secret: false, optional: false, placeholder: '', help: '', choices: [], ...more })

test('every choice of when to lock is read back as itself', () => {
  const choices = lockChoices('never')
  expect(choices.map(([, label]) => label)).toEqual([
    'Immediately after each use', '1 minute', '5 minutes', '15 minutes', '30 minutes', '1 hour', '4 hours',
    'Only when LocalRouter restarts', 'Never', 'Another time…',
  ])
  for (const [value] of choices.filter(([value]) => value !== OWN_TIME)) expect(lockValue(lockAfter(value))).toBe(value)
  const after: PasswordLockAfter = { minutes: 45 }
  expect(lockChoices(after)[0]).toEqual(['minutes:45', '45 minutes'])
  expect(lockChoices({ minutes: 15 })).toEqual(choices)
  expect(['7', '1440'].map(ownMinutes)).toEqual([7, 1440])
  for (const text of ['', '0', '-5', '1.5', '1441', 'x']) expect(ownMinutes(text), text).toBeNull()
})

test('a form is sent once what it needs is there', () => {
  const fields = [field('email'), field('password', { secret: true }), field('server', { optional: true })]
  expect(missingFields(fields, {})).toEqual(['EMAIL', 'PASSWORD'])
  expect(missingFields(fields, { email: '  ', password: ' ' })).toEqual(['EMAIL'])
  expect(missingFields(fields, { email: 'a', password: 'b' })).toEqual([])
  expect(startValues([field('a', { choices: [['one', 'One'], ['two', 'Two']] }), field('b')]).a).toBe('one')
})

test('only what can be changed is sent', () => {
  const lock = { after: 'never' as const, on_idle: true, on_sleep: false, on_screen_lock: false }
  const info: PasswordManagerInfo = {
    id: 'i', type: 'bitwarden', slug: 'b', unlocked: true, tools: [], name: 'B', enabled: true, lock, protect_all: false, ask_before_use: true,
  }
  expect(changesOf(info)).toEqual({ name: 'B', enabled: true, options: {}, lock, protect_all: false, ask_before_use: true })
})

test('the status says when it locks', () => {
  const status = (more: Partial<PasswordManagerStatus>): PasswordManagerStatus =>
    ({ state: 'unlocked', account: { name: null, server: null }, problem: null, locks_in: null, app: false, password: null, ...more })
  expect(statusText(status({}))).toMatch(/^Unlocked/)
  expect(statusText(status({ locks_in: 600 }))).toContain('10 minutes')
  for (const state of ['not_installed', 'signed_out', 'locked', 'failed'] as const) {
    expect(statusText(status({ state })), state).not.toMatch(/^Unlocked/)
  }
})
