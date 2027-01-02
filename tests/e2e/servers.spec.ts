import { expect, test, type Page } from '@playwright/test'

/** Commands the desktop app answers itself, whatever state the server is in. */
const HOST_COMMANDS = ['list_servers', 'get_connection_status', 'detect_local_server', 'switch_server', 'get_background_service']

interface Overrides {
  /** Result by command; `{ reject }` makes it fail. */
  answers?: Record<string, unknown>
  /** Every command to the server fails. */
  serverFails?: boolean
}

/** Changes what the demo's commands answer, from the first one on. */
async function override(page: Page, overrides: Overrides) {
  await page.addInitScript(({ answers = {}, serverFails, host }) => {
    let handler: ((cmd: string, args: unknown) => unknown) | undefined
    // On the prototype, so the demo clearing its own mocks does not remove it.
    Object.defineProperty(Window.prototype, '__TAURI_IPC_HANDLER__', {
      get: () => handler,
      set: (original: typeof handler) => {
        handler = (cmd, args) => {
          if (cmd in answers) {
            const answer = answers[cmd] as { reject?: string } | null
            return answer?.reject ? Promise.reject(answer.reject) : answer
          }
          if (serverFails && !cmd.startsWith('plugin:') && !host.includes(cmd)) return Promise.reject('Not connected')
          return original!(cmd, args)
        }
      },
    })
  }, { ...overrides, host: HOST_COMMANDS })
}

const switcher = (page: Page) => page.getByRole('button', { name: /^Server: / })
const openServers = async (page: Page) => {
  await page.goto('/demo')
  await switcher(page).click()
  await page.getByRole('menuitem', { name: 'Manage servers…' }).click()
}

async function switchToHomeServer(page: Page) {
  await switcher(page).click()
  await page.getByRole('menuitem', { name: /Home server/ }).click()
  await expect(switcher(page)).toHaveAccessibleName(/Home server.*Connected/)
}

test('the switcher leaves the built-in server and returns to it', async ({ page }, testInfo) => {
  await page.goto('/demo')
  await expect(switcher(page)).toHaveAccessibleName(/Built-in server.*Connected/)
  await expect(switcher(page)).toHaveText('LocalRouterBuilt-in server')
  await switcher(page).click()
  await expect(page.getByRole('menuitem', { name: /Built-in server/ }).getByLabel('Current server')).toBeVisible()
  await expect(page.getByRole('menuitem', { name: /Connect to the server running on this computer/ })).toBeVisible()
  await page.screenshot({ path: testInfo.outputPath('switcher.png') })
  await page.getByRole('menuitem', { name: /Home server/ }).click()
  await expect(switcher(page)).toHaveAccessibleName(/Home server.*Connected/)
  await switcher(page).click()
  await page.getByRole('menuitem', { name: /Built-in server/ }).click()
  await expect(switcher(page)).toHaveAccessibleName(/Built-in server.*Connected/)
})

test('a failed switch keeps the current server and says why', async ({ page }) => {
  await override(page, { answers: { switch_server: { reject: 'Connection refused' } } })
  await page.goto('/demo')
  await switcher(page).click()
  await page.getByRole('menuitem', { name: /Home server/ }).click()
  await expect(page.getByText('Could not connect to Home server')).toBeVisible()
  await expect(page.getByText('Connection refused', { exact: true })).toBeVisible()
  await expect(switcher(page)).toHaveAccessibleName(/Built-in server/)
})

test('the collapsed sidebar still switches servers', async ({ page }, testInfo) => {
  await override(page, { answers: { get_sidebar_expanded: false } })
  await page.goto('/demo')
  await expect(switcher(page)).toHaveText('')
  await switchToHomeServer(page)
  await page.screenshot({ path: testInfo.outputPath('collapsed.png') })
})

test('the dashboard is reached from the navigation', async ({ page }) => {
  await openServers(page)
  await expect(page.getByRole('heading', { name: 'Dashboard' })).toHaveCount(0)
  await page.getByRole('navigation').getByRole('button', { name: 'Dashboard', exact: true }).click()
  await expect(page.getByRole('heading', { name: 'Dashboard' })).toBeVisible()
})

test('the background service takes over from the built-in server and gives back', async ({ page }, testInfo) => {
  await openServers(page)
  await page.screenshot({ path: testInfo.outputPath('not-installed.png'), fullPage: true })
  await page.getByRole('button', { name: 'Install as background service' }).click()
  await page.screenshot({ path: testInfo.outputPath('install.png') })
  await page.getByRole('alertdialog').getByRole('button', { name: 'Install' }).click()
  await expect(page.getByText('Installing…')).toBeVisible()
  await expect(switcher(page)).toHaveAccessibleName(/Background service.*Connected/)
  await expect(page.getByText(/^Running · LocalRouter/)).toBeVisible()
  await expect(page.getByRole('button', { name: 'Remove Background service' })).toHaveCount(0)
  await expect(page.getByText('A LocalRouter server is running on this computer')).toHaveCount(0)
  await page.screenshot({ path: testInfo.outputPath('installed.png'), fullPage: true })

  // Choosing the built-in server is the other way to remove the service.
  await switcher(page).click()
  await page.getByRole('menuitem', { name: /Built-in server/ }).click()
  await expect(page.getByRole('alertdialog')).toContainText('Remove the background service?')
  await page.getByRole('alertdialog').getByRole('button', { name: 'Remove' }).click()
  await expect(switcher(page)).toHaveAccessibleName(/Built-in server.*Connected/)
  await expect(page.getByRole('button', { name: 'Install as background service' })).toBeEnabled()
})

test('where a service is impossible, the reason replaces the button', async ({ page }) => {
  const unavailable = 'Nix manages services itself.'
  await override(page, { answers: { get_background_service: { unavailable, installed: false, running: false, version: null } } })
  await openServers(page)
  await expect(page.getByText(unavailable)).toBeVisible()
  await expect(page.getByRole('button', { name: 'Install as background service' })).toHaveCount(0)
})

test('adding a server confirms its fingerprint, then it can be renamed and removed', async ({ page }, testInfo) => {
  await openServers(page)
  await page.getByRole('button', { name: 'Add server' }).click()
  const dialog = page.getByRole('dialog')
  await dialog.getByLabel('Address').fill('10.0.0.7:3627')
  await dialog.getByLabel('Access token').fill('demo-token')
  await dialog.getByRole('button', { name: 'Test connection' }).click()
  await expect(dialog.getByTestId('offered-fingerprint')).toHaveText(/^3F:9A/)
  await page.screenshot({ path: testInfo.outputPath('fingerprint.png') })
  await dialog.getByRole('button', { name: 'They match, continue' }).click()
  await expect(dialog.getByText('Connected to 10.0.0.7')).toBeVisible()
  await page.screenshot({ path: testInfo.outputPath('verified.png') })
  await dialog.getByLabel('Name').fill('Rack')
  await dialog.getByRole('button', { name: 'Add server' }).click()
  await expect(dialog).toBeHidden()
  // The app opens the new server by itself.
  await expect(switcher(page)).toHaveAccessibleName(/Rack.*Connected/)
  const list = page.getByRole('list', { name: 'Servers' })
  await expect(list).toContainText('Rack')

  await page.getByRole('button', { name: 'Edit Rack' }).click()
  await dialog.getByLabel('Name').fill('Rack 2')
  await dialog.getByRole('button', { name: 'Save' }).click()
  await expect(list).toContainText('Rack 2')
  // The one in use cannot be removed.
  await expect(page.getByRole('button', { name: 'Remove Rack 2' })).toBeDisabled()
  await switcher(page).click()
  await page.getByRole('menuitem', { name: /Built-in server/ }).click()
  await expect(switcher(page)).toHaveAccessibleName(/Built-in server.*Connected/)
  await page.getByRole('button', { name: 'Remove Rack 2' }).click()
  await page.getByRole('alertdialog').getByRole('button', { name: 'Remove' }).click()
  await expect(list).not.toContainText('Rack')
})

test('remote control encrypts outside connections and shows a new token once', async ({ page }, testInfo) => {
  await openServers(page)
  await page.getByRole('switch', { name: 'Allow remote control' }).click()
  // On the server's own port at first, which the demo keeps to its machine.
  await expect(page.getByText('https://127.0.0.1:3625', { exact: true })).toBeVisible()
  await expect(page.getByLabel('Encryption')).toHaveCount(0)
  await page.screenshot({ path: testInfo.outputPath('shared-port.png'), fullPage: true })
  await page.getByRole('button', { name: 'Choose its network interfaces' }).click()
  await expect(page.getByText('Network Settings', { exact: true })).toBeVisible()
  await page.getByRole('tab', { name: 'Servers' }).click()

  await page.getByRole('radio', { name: 'Its own port' }).click()
  await page.getByRole('checkbox', { name: /^Tailscale/ }).click()
  await expect(page.getByLabel('Encryption')).toBeDisabled()
  await page.getByRole('button', { name: 'Save', exact: true }).click()
  await expect(page.getByText('https://100.64.0.10:3627')).toBeVisible()
  await expect(page.getByText(/^3F:9A/)).toBeVisible()

  await page.getByRole('button', { name: 'Create token' }).click()
  const dialog = page.getByRole('dialog')
  await dialog.getByLabel('Name').fill('Phone')
  await dialog.getByRole('radio', { name: /Custom/ }).click()
  await dialog.getByRole('checkbox', { name: /Providers/ }).click()
  await page.screenshot({ path: testInfo.outputPath('create-token.png') })
  await dialog.getByRole('button', { name: 'Create token' }).click()
  await expect(dialog.getByText(/^lrc_demo_/)).toBeVisible()
  await dialog.getByRole('button', { name: 'Done' }).click()
  const tokens = page.getByRole('list', { name: 'Access tokens' })
  await expect(tokens).toContainText('PhoneRead, Providers')
  await page.screenshot({ path: testInfo.outputPath('servers-tab.png'), fullPage: true })
  await page.getByRole('button', { name: 'Revoke Phone' }).click()
  await page.getByRole('alertdialog').getByRole('button', { name: 'Revoke' }).click()
  await expect(tokens).not.toContainText('Phone')
})

test('another machine’s files are browsed and its name is shown', async ({ page }, testInfo) => {
  await page.goto('/demo')
  await switchToHomeServer(page)
  await page.getByRole('navigation').getByRole('button', { name: 'Clients', exact: true }).click()
  await page.getByRole('navigation').getByRole('button', { name: /Cursor/ }).click()
  await page.getByRole('tab', { name: 'Connect' }).click()
  await expect(page.getByRole('note')).toContainText('LocalRouter runs on Home server')
  await page.screenshot({ path: testInfo.outputPath('connect-notice.png') })

  await page.getByRole('navigation').getByRole('button', { name: 'Settings', exact: true }).click()
  await page.getByRole('checkbox', { name: 'Enable HTTPS on the gateway port' }).click()
  await page.getByRole('button', { name: 'Browse for Certificate chain (PEM)' }).click()
  const picker = page.getByRole('dialog')
  await expect(picker).toContainText('Browsing the files of Home server')
  await expect(picker.getByLabel('Folder path')).toHaveValue('/home/demo')
  await picker.getByLabel('Folder path').fill('/nowhere')
  await picker.getByRole('button', { name: 'Go' }).click()
  await expect(picker.getByRole('alert')).toContainText('no such folder')
  await picker.getByLabel('Folder path').fill('/etc')
  await picker.getByLabel('Folder path').press('Enter')
  await picker.getByRole('button', { name: 'localrouter' }).click()
  await picker.getByRole('button', { name: /server\.crt/ }).click()
  await page.screenshot({ path: testInfo.outputPath('path-picker.png') })
  await picker.getByRole('button', { name: 'Choose file' }).click()
  await expect(page.getByLabel('Certificate chain (PEM)', { exact: true })).toHaveValue('/etc/localrouter/server.crt')
})

test('folders are chosen from inside another dialog, which stays open', async ({ page }) => {
  await page.goto('/demo')
  await switchToHomeServer(page)
  await page.keyboard.press('ControlOrMeta+k')
  await page.getByPlaceholder('Type a command or search...').fill('Skills')
  await page.getByRole('option', { name: /^Skills/ }).first().click()
  await page.getByRole('button', { name: /Add/ }).first().click()
  const skills = page.getByRole('dialog', { name: 'Add Skills' })
  await skills.getByRole('tab', { name: 'Import' }).click()
  await skills.getByRole('button', { name: 'Browse...' }).click()
  const picker = page.getByRole('dialog', { name: 'Select Skill Folder or File' })
  await picker.getByRole('button', { name: 'skills' }).click()
  await expect(picker.getByLabel('Folder path')).toHaveValue('/home/demo/skills')
  await picker.getByRole('button', { name: 'Choose this folder' }).click()
  await expect(picker).toBeHidden()
  await expect(skills).toBeVisible()
  await expect(page.getByText('Skill path added')).toBeVisible()
})

test('the command palette switches servers', async ({ page }) => {
  await page.goto('/demo')
  await expect(switcher(page)).toHaveAccessibleName(/Connected/)
  await page.keyboard.press('ControlOrMeta+k')
  await page.getByPlaceholder('Type a command or search...').fill('switch to home')
  await page.getByRole('option', { name: /Switch to Home server/ }).click()
  await expect(switcher(page)).toHaveAccessibleName(/Home server.*Connected/)
})

for (const [state, title] of [
  ['disconnected', 'Lost the connection to Home server. Reconnecting…'],
  ['unauthorized', 'Home server rejected the access token'],
  ['incompatible', 'Home server runs a version this app cannot control'],
  ['failed', 'The built-in server did not start'],
] as const) {
  test(`a ${state} server is explained even when every server command fails`, async ({ page }, testInfo) => {
    const builtin = state === 'failed'
    const status = {
      server_id: builtin ? 'builtin' : 'home', server_name: builtin ? 'Built-in server' : 'Home server',
      kind: builtin ? 'builtin' : 'remote', state, error: 'The exact reason', version: null, os: null,
      same_machine: builtin, grants: null,
    }
    await override(page, { serverFails: true, answers: { get_connection_status: status } })
    await page.goto('/demo')
    await expect(page.getByText(title)).toBeVisible()
    await expect(page.getByText('The exact reason')).toBeVisible()
    await expect(page.getByRole('button', { name: 'Retry' }).first()).toBeEnabled()
    for (const view of ['Clients', 'LLMs', 'MCPs', 'Optimize', 'Settings']) {
      await page.getByRole('navigation').getByRole('button', { name: view, exact: true }).click()
      await expect(page.getByText(title)).toBeVisible()
      await expect(page.getByText('This page could not be shown'), view).toBeHidden()
    }
    await page.screenshot({ path: testInfo.outputPath('banner.png') })
    await page.getByRole('button', { name: 'Switch server' }).click()
    await expect(page.getByRole('menuitem', { name: /Home server/ })).toBeVisible()
  })
}
