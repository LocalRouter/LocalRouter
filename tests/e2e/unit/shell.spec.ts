import { expect, test } from '@playwright/test'
import { shellWord } from '../../../src/utils/shell'

test('words of a shown shell command are quoted when needed', () => {
  expect(shellWord('http://cid:lr-secret@127.0.0.1:3626')).toBe('http://cid:lr-secret@127.0.0.1:3626')
  expect(shellWord('/Users/Bob Smith/ca.pem')).toBe("'/Users/Bob Smith/ca.pem'")
  expect(shellWord("it's")).toBe("'it'\\''s'")
  expect(shellWord('')).toBe("''")
})
