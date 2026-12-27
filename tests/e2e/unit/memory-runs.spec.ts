import { expect, test } from '@playwright/test'
import { STARTED, withRun } from '../../../src/views/memory/memory-runs'

test('a run belongs to its client, whichever is selected', () => {
  let runs = withRun({}, 'a', 'compact', STARTED)
  expect(runs.b).toBeUndefined()
  runs = withRun(runs, 'b', 'reindex', { current: 1, total: 4 })
  runs = withRun(runs, 'a', 'compact', { current: 2, total: 3 })
  expect(runs).toEqual({ a: { compact: { current: 2, total: 3 } }, b: { reindex: { current: 1, total: 4 } } })
  runs = withRun(runs, 'a', 'compact', null)
  expect(runs).toEqual({ a: {}, b: { reindex: { current: 1, total: 4 } } })
})
