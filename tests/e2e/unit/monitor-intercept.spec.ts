import { expect, test } from '@playwright/test'
import type { InterceptRule, MonitorIntercept } from '../../../src/types/tauri-commands'
import { createIntercept } from '../../../src/utils/monitor-intercept'

const RULE: InterceptRule = { categories: ['llm'], client_ids: [] }
const OTHER: InterceptRule = { categories: ['mcp'], client_ids: ['c1'] }
const settle = () => new Promise((resolve) => setTimeout(resolve, 5))

/** One server, with the rules that were sent to it. */
function setup() {
  let next = 0
  const server = {
    active: null as MonitorIntercept | null,
    sent: [] as Array<[InterceptRule | null, string | null]>,
    refuse: false,
  }
  const errors: string[] = []
  const open = () => createIntercept({
    get: async () => server.active,
    set: async (rule, id) => {
      if (server.refuse) throw new Error('not allowed')
      server.sent.push([rule, id])
      if (rule) server.active = { id: `rule-${++next}`, rule, expires_in_ms: null }
      else if (!id || id === server.active?.id) server.active = null
      return rule ? server.active!.id : null
    },
  }, (action, error) => errors.push(`${action}: ${error}`))
  return { server, errors, open }
}

test('opening and leaving the view changes no rule', async () => {
  const { server, open } = setup()
  server.active = { id: 'theirs', rule: OTHER, expires_in_ms: null }
  const view = open()
  view.enter()
  await settle()
  expect(view.get()).toEqual(OTHER)
  view.leave()
  await settle()
  expect(server.sent).toEqual([])
  expect(server.active?.id).toBe('theirs')
})

test('leaving clears the rule the view set, and only that', async () => {
  const { server, open } = setup()
  const view = open()
  view.enter()
  await view.change(RULE)
  expect(view.get()).toEqual(RULE)
  view.leave()
  await settle()
  expect(server.sent).toEqual([[RULE, null], [null, 'rule-1']])
  expect(server.active).toBeNull()

  view.enter()
  await view.change(RULE)
  server.active = { id: 'theirs', rule: OTHER, expires_in_ms: null }
  view.leave()
  await settle()
  expect(server.active?.id).toBe('theirs')
})

test('any view can stop the active rule', async () => {
  const { server, open } = setup()
  server.active = { id: 'theirs', rule: OTHER, expires_in_ms: null }
  const view = open()
  view.enter()
  await settle()
  await view.change(null)
  expect(view.get()).toBeNull()
  expect(server.active).toBeNull()
})

test('a refused rule is not shown as active', async () => {
  const { server, errors, open } = setup()
  const view = open()
  view.enter()
  server.refuse = true
  await view.change(RULE)
  await settle()
  expect(view.get()).toBeNull()
  expect(errors).toEqual(['start: Error: not allowed'])
  view.leave()
  expect(server.sent).toEqual([])
})

test('a rule that starts after the view is left does not stay', async () => {
  const { server, open } = setup()
  const view = open()
  view.enter()
  const change = view.change(RULE)
  view.leave()
  await change
  await settle()
  expect(server.active).toBeNull()
})

test('a temporary rule disappears when its time is over', async () => {
  const { server, open } = setup()
  server.active = { id: 'mcp', rule: OTHER, expires_in_ms: 1 }
  const view = open()
  view.enter()
  await settle()
  expect(view.get()).toEqual(OTHER)
  server.active = null
  await expect.poll(() => view.get()).toBeNull()
})
