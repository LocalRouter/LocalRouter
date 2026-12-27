import { readFileSync, readdirSync } from 'node:fs'
import { join } from 'node:path'
import { expect, test } from '@playwright/test'

// Its `open` starts a desktop program, so no link would open on a phone.
test('nothing opens links through the shell plugin', () => {
  const sources = (readdirSync('src', { recursive: true }) as string[]).filter((file) => /\.tsx?$/.test(file))
  expect(sources.filter((file) => readFileSync(join('src', file), 'utf8').includes('@tauri-apps/plugin-shell'))).toEqual([])
})
