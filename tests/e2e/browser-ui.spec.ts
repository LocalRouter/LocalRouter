import { expect, test, type Page } from '@playwright/test'
import { execFileSync, spawn, type ChildProcess } from 'node:child_process'
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..')
const PROGRAM = path.join(process.env.CARGO_TARGET_DIR ?? path.join(ROOT, 'target'), 'debug/localrouterd')

const freePort = () =>
  new Promise<number>((resolve) => {
    const server = createServer().listen(0, '127.0.0.1', () => {
      const { port } = server.address() as { port: number }
      server.close(() => resolve(port))
    })
  })

/** A server of its own, with the built frontend. */
class Daemon {
  readonly home = mkdtempSync(path.join(tmpdir(), 'localrouterd-ui-'))
  readonly env = { ...process.env, HOME: this.home, LOCALROUTER_ENV: 'uitest', LOCALROUTER_KEYCHAIN: 'file' }
  private process: ChildProcess | null = null
  constructor(readonly port: number, gateway: number) {
    const config = path.join(this.home, '.localrouter-uitest')
    mkdirSync(config)
    writeFileSync(
      path.join(config, 'settings.yaml'),
      JSON.stringify({ server: { host: '127.0.0.1', port: gateway, enable_cors: true }, setup_wizard_shown: true }),
    )
  }
  start() {
    this.process = spawn(PROGRAM, ['--control-port', String(this.port), '--ui-dir', path.join(ROOT, 'dist')], { env: this.env, stdio: 'ignore' })
  }
  async stop() {
    const process = this.process
    this.process = null
    if (!process || process.exitCode !== null) return
    const ended = new Promise((resolve) => process.once('exit', resolve))
    process.kill('SIGTERM')
    await ended
  }
  run = (...args: string[]) => execFileSync(PROGRAM, args, { env: this.env, encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] }).trim()
}

let daemon: Daemon
let problems: string[]

test.beforeAll(async () => {
  daemon = new Daemon(await freePort(), await freePort())
  daemon.start()
})
test.afterAll(async () => {
  await daemon.stop()
  rmSync(daemon.home, { recursive: true, force: true })
})
test.beforeEach(({ page }) => {
  problems = []
  page.on('pageerror', (error) => problems.push(error.message))
  page.on('console', (message) => {
    if (message.text().includes('Content Security Policy')) problems.push(message.text())
  })
})
test.afterEach(() => expect(problems).toEqual([]))

const invoke = (page: Page, command: string, args: Record<string, unknown> = {}) =>
  page.evaluate(
    ([command, args]) => (window as unknown as { __TAURI_INTERNALS__: { invoke(c: string, a: unknown): Promise<unknown> } }).__TAURI_INTERNALS__.invoke(command, args),
    [command, args] as const,
  )
const switcher = (page: Page) => page.getByRole('button', { name: /^Server: / })

async function signIn(page: Page, name: string, ...grants: string[]) {
  const token = daemon.run('token', 'create', name, ...grants.flatMap((grant) => ['--grant', grant]))
  await expect(async () => {
    await page.goto(`https://127.0.0.1:${daemon.port}/`)
  }).toPass()
  await page.getByLabel('Access token').fill('lrc-wrong')
  await page.getByRole('button', { name: 'Continue' }).click()
  await expect(page.getByRole('alert')).toHaveText('The access token is not valid')
  // The server notices the new token within moments.
  await expect(async () => {
    await page.getByLabel('Access token').fill(token)
    await page.getByRole('button', { name: 'Continue' }).click()
    await expect(switcher(page)).toHaveAccessibleName(/Connected/, { timeout: 2_000 })
  }).toPass()
}

test('it stays signed in through a restart of the server, until the token is revoked', async ({ page }) => {
  await signIn(page, 'laptop')
  await page.reload()
  await expect(switcher(page)).toHaveAccessibleName(/Connected/)

  await daemon.stop()
  await expect(page.getByText(/Lost the connection/)).toBeVisible()
  daemon.start()
  await expect(switcher(page)).toHaveAccessibleName(/Connected/, { timeout: 45_000 })

  daemon.run('token', 'revoke', 'laptop')
  await expect(page.getByLabel('Access token')).toBeVisible()
})

test('what belongs to the desktop app is not offered', async ({ page }) => {
  await signIn(page, 'reader', 'read')
  await page.getByRole('button', { name: 'Settings', exact: true }).click()
  await expect(page.getByRole('tab', { name: 'General' })).toBeVisible()
  await expect(page.getByText('Start LocalRouter at login')).toHaveCount(0)
  await expect(page.getByRole('tab', { name: 'Updates' })).toHaveCount(0)
  await page.getByRole('tab', { name: 'Servers' }).click()
  await expect(page.getByText(/LocalRouter [\d.]+ · Read$/)).toBeVisible()
  await switcher(page).click()
  await page.getByRole('menuitem', { name: 'Sign out' }).click()
  await expect(page.getByLabel('Access token')).toBeVisible()
  await page.reload()
  await expect(page.getByLabel('Access token')).toBeVisible()
})

test('on-screen keyboards do not change addresses and names', async ({ page }) => {
  await signIn(page, 'typist')
  await page.getByRole('button', { name: 'LLMs', exact: true }).click()
  const search = page.getByPlaceholder('Search providers...')
  await search.focus()
  await expect(search).toHaveAttribute('autocapitalize', 'none')
  await expect(search).toHaveAttribute('autocorrect', 'off')
})

test('approvals are answered in the page', async ({ page }) => {
  await signIn(page, 'approver')
  await invoke(page, 'debug_trigger_firewall_popup', { popupType: 'mcp_tool', sendMultiple: false })
  await invoke(page, 'debug_trigger_sampling_approval_popup')
  await expect(page).toHaveTitle(/^\(2\) /)
  const answer = async (kind: string, heading: RegExp, button: string) => {
    const frame = page.locator(`iframe[src*="${kind}"]`).contentFrame()
    // Buttons react once the popup has had the focus for a moment.
    await frame.getByText(heading).first().click()
    await frame.getByRole('button', { name: button }).click()
    await expect(page.locator(`iframe[src*="${kind}"]`)).toHaveCount(0)
  }
  await answer('sampling-approval', /Sampling Request/, 'Allow')
  await answer('firewall-approval', /Tool|Approval/, 'Allow Once')
  await expect(page).toHaveTitle('LocalRouter')
})

test('approvals the server forgot in a restart are not left waiting', async ({ page }) => {
  await signIn(page, 'witness')
  await invoke(page, 'debug_trigger_firewall_popup', { popupType: 'mcp_tool', sendMultiple: false })
  await invoke(page, 'debug_trigger_sampling_approval_popup')
  await expect(page).toHaveTitle(/^\(2\) /)
  const firewall = page.locator('iframe[src*="firewall-approval"]').contentFrame()
  await expect(firewall.getByRole('button', { name: 'Allow Once' })).toBeVisible()
  await daemon.stop()
  await expect(page.getByLabel('Server status and controls')).toHaveText('Not connected')
  daemon.start()
  await expect(page).toHaveTitle(/^\(1\) /, { timeout: 45_000 })
  await expect(firewall.getByRole('button', { name: 'Allow Once' })).toHaveCount(0)
})

test('Try It Out reaches the gateway through the control address', async ({ page }, testInfo) => {
  await signIn(page, 'tester')
  await invoke(page, 'create_client', { name: 'Notebook' })
  const models = page.waitForResponse((response) => response.url().includes('/control/v1/gateway/v1/models'))
  await page.getByRole('button', { name: 'Try It Out' }).first().click()
  await page.getByRole('combobox').filter({ hasText: 'Select a client' }).click()
  await page.getByRole('option', { name: 'Notebook' }).click()
  expect((await models).status()).toBe(200)
  await page.screenshot({ path: testInfo.outputPath('llm.png') })
  await page.getByRole('tab', { name: 'MCP' }).click()
  await page.screenshot({ path: testInfo.outputPath('mcp.png') })
  await expect(page.getByRole('button', { name: 'Disconnect' })).toBeVisible()
})
