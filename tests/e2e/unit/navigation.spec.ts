import { expect, test } from '@playwright/test'
import { componentRenderer } from './render-component'
import { activatesRow } from '../../../src/components/layout/nav-group-row'
import { SHORTCUT_VIEWS, shortcutLabel, viewForKey } from '../../../src/components/layout/view-shortcuts'

test('a shortcut shown beside a view opens that view', () => {
  for (const view of SHORTCUT_VIEWS) expect(viewForKey(shortcutLabel(view)!.slice(1))).toBe(view)
  expect(viewForKey('5')).toBe('optimize-overview')
  expect(viewForKey('6')).toBe('settings')
  expect(shortcutLabel('skills')).toBeUndefined()
  for (const key of ['0', '7', '9', '12', '', 'k']) expect(viewForKey(key)).toBeUndefined()
})

test('the arrow of a sidebar group handles its own keys', () => {
  const row = new EventTarget()
  const arrow = new EventTarget()
  const press = (key: string, target: EventTarget) => activatesRow({ key, target, currentTarget: row as EventTarget & Element })
  expect(press('Enter', row)).toBe(true)
  expect(press(' ', row)).toBe(true)
  expect(press('Tab', row)).toBe(false)
  expect(press('Enter', arrow)).toBe(false)
  expect(press(' ', arrow)).toBe(false)
})

test('the arrow of a sidebar group says what it does', async () => {
  const render = await componentRenderer('src/components/layout/nav-group-row', 'NavGroupRow')
  const props = { icon: 'i', label: 'Clients', active: false, childActive: false, onActivate() {}, onToggle() {} }
  expect(render({ ...props, open: false })).toMatch(/aria-label="Expand Clients" aria-expanded="false"/)
  expect(render({ ...props, open: true })).toMatch(/aria-label="Collapse Clients" aria-expanded="true"/)
  expect(render({ ...props, open: true, expandable: false })).not.toContain('Collapse')
})
