import { expect, test, type Locator, type Page } from '@playwright/test'

const openPage = async (page: Page) => {
  await page.goto('/demo')
  await page.getByRole('navigation').getByRole('button', { name: 'MCPs', exact: true }).click()
  page.setDefaultTimeout(5_000)
  await page.getByRole('navigation').getByRole('button', { name: 'Passwords', exact: true }).click()
  await expect(page.getByRole('heading', { name: 'Password managers' })).toBeVisible()
}

test('a password manager is unlocked, locked and set up', async ({ page }, testInfo) => {
  await openPage(page)
  await page.screenshot({ path: testInfo.outputPath('list.png') })
  const connected = page.locator('main').getByRole('listitem').getByRole('button', { name: /logo Bitwarden/ })
  await expect(connected).toContainText('Unlocked')
  await connected.click()

  const status = page.getByRole('status').filter({ hasText: 'you@example.com' })
  await expect(status).toContainText('Unlocked')
  await page.screenshot({ path: testInfo.outputPath('details.png') })
  await page.getByRole('button', { name: 'Lock now' }).click()
  await expect(status).toContainText('Locked')
  await page.screenshot({ path: testInfo.outputPath('locked.png') })
  await page.getByRole('button', { name: 'Unlock with Touch ID' }).click()
  await expect(status).toContainText('Unlocked')

  // When to lock: what Bitwarden offers, and only with a restart, or never.
  const lockAfter = page.getByRole('combobox', { name: 'When to lock it' })
  await expect(lockAfter).toContainText('15 minutes')
  const withScreen = page.getByRole('switch', { name: 'When the screen is locked' })
  await expect(withScreen).toBeVisible()
  for (const choice of ['Only when LocalRouter restarts', 'Never']) {
    await lockAfter.click()
    await page.getByRole('option', { name: choice, exact: true }).click()
    await expect(lockAfter).toContainText(choice)
    await expect(withScreen).toBeHidden()
  }
  await lockAfter.click()
  await page.getByRole('option', { name: 'Another time…' }).click()
  await page.getByLabel('Minutes').fill('45')
  await page.getByRole('button', { name: 'Set', exact: true }).click()
  await expect(lockAfter).toContainText('45 minutes')
  await expect(withScreen).toBeVisible()
  await lockAfter.click()
  await page.getByRole('option', { name: 'Never', exact: true }).click()
  await expect(page.locator('main')).toContainText('It stays unlocked after a restart too')
  await expect(page.getByRole('switch', { name: 'Ask before a password is used' })).not.toBeChecked()
  await page.getByRole('switch', { name: 'Ask before a password is used' }).click()
  await expect(page.getByRole('switch', { name: 'Ask before a password is used' })).toBeChecked()

  // No client has it by itself, also with all MCP servers allowed.
  const client = page.getByRole('listitem').filter({ hasText: 'Claude Code' })
  await expect(client.getByRole('button', { name: 'Off', exact: true })).toBeVisible()
  await client.getByRole('button', { name: 'Ask', exact: true }).click()
  await page.getByRole('button', { name: 'Claude Code', exact: true }).last().click()
  await expect(page.getByRole('tab', { name: 'MCP' })).toHaveAttribute('data-state', 'active')
  await expect(page.locator('main')).toContainText('Bitwarden')
  await page.screenshot({ path: testInfo.outputPath('client.png') })
})

test('a second one is connected, signed in and removed', async ({ page }, testInfo) => {
  await openPage(page)
  await page.getByRole('button', { name: 'Connect Bitwarden' }).click()
  const dialog = page.getByRole('dialog', { name: 'Connect Bitwarden' })
  await page.screenshot({ path: testInfo.outputPath('add.png') })
  await dialog.getByLabel('Name').fill('Work vault')
  await dialog.getByRole('button', { name: 'Connect', exact: true }).click()

  const form = page.getByRole('form', { name: 'Sign in to Bitwarden' })
  const signIn = form.getByRole('button', { name: 'Sign in' })
  await expect(signIn).toBeDisabled()
  await page.screenshot({ path: testInfo.outputPath('sign-in.png') })
  await form.getByLabel('Email').fill('me@example.com')
  await form.getByLabel('Master password').fill('made up')
  await expect(form.getByLabel('Master password')).toHaveAttribute('type', 'password')
  await signIn.click()
  await expect(page.getByRole('status').filter({ hasText: 'me@example.com' })).toContainText('Unlocked')
  await expect(page.locator('main')).toContainText('work-vault__')

  await page.getByRole('button', { name: 'Remove', exact: true }).click()
  await page.getByRole('alertdialog').getByRole('button', { name: 'Remove', exact: true }).click()
  await expect(page.getByRole('heading', { name: 'Password managers' })).toBeVisible()
  await expect(page.locator('main')).not.toContainText('Work vault')
})

test('each one is unlocked in its own way', async ({ page }, testInfo) => {
  await openPage(page)
  const connect = async (name: string, fill: (dialog: Locator) => Promise<void>) => {
    await page.getByRole('button', { name: `Connect ${name}` }).click()
    const dialog = page.getByRole('dialog', { name: `Connect ${name}` })
    await fill(dialog)
    await page.screenshot({ path: testInfo.outputPath(`${name}.png`) })
    await dialog.getByRole('button', { name: 'Connect', exact: true }).click()
  }

  await connect('KeePass', async (dialog) => {
    await expect(dialog.getByRole('button', { name: 'Connect', exact: true })).toBeDisabled()
    await dialog.getByLabel('File', { exact: true }).fill('~/Passwords.kdbx')
  })
  await expect(page.locator('main')).toContainText('~/Passwords.kdbx')
  await expect(page.getByRole('button', { name: /^Unlock with/ })).toHaveCount(0)
  await expect(page.getByRole('button', { name: 'Sign out' })).toHaveCount(0)
  await page.getByLabel('Master password').fill('made up')
  await page.screenshot({ path: testInfo.outputPath('keepass-locked.png') })
  await page.getByRole('button', { name: 'Unlock', exact: true }).click()
  await expect(page.getByRole('status').filter({ hasText: 'kdbx' })).toContainText('Unlocked')

  await page.getByRole('button', { name: 'Back to password managers' }).click()
  await connect('1Password', async () => {})
  await page.getByRole('form', { name: 'Sign in to 1Password' }).getByRole('button', { name: 'Use the 1Password app' }).click()
  await page.getByRole('button', { name: 'Lock now' }).click()
  await expect(page.getByRole('button', { name: 'Unlock with the 1Password app' })).toBeVisible()
  await expect(page.locator('main input[type=password]')).toHaveCount(0)
  await page.screenshot({ path: testInfo.outputPath('1password-locked.png') })

  // In the browser, while the app waits.
  await page.getByRole('button', { name: 'Back to password managers' }).click()
  await connect('Proton Pass', async () => {})
  const proton = page.getByRole('form', { name: 'Sign in to Proton Pass' })
  await proton.getByLabel('New passcode').fill('made up')
  await page.screenshot({ path: testInfo.outputPath('proton-sign-in.png') })
  await proton.getByRole('button', { name: 'Sign in' }).click()
  await expect(proton.getByRole('button', { name: 'Open the page' })).toBeVisible()
  await page.screenshot({ path: testInfo.outputPath('proton-browser.png') })
  await proton.getByRole('button', { name: 'Continue' }).click()
  await page.getByRole('button', { name: 'Lock now' }).click()
  await expect(page.getByLabel('Passcode you chose for LocalRouter')).toBeVisible()
})

test('a read password is listed under its password manager', async ({ page }) => {
  await openPage(page)
  await page.locator('main').getByRole('listitem').getByRole('button', { name: /logo Bitwarden/ }).click()
  await page.getByRole('button', { name: 'See what is always redacted' }).click()
  await expect(page.getByRole('region', { name: /Bitwarden/ }).getByRole('listitem')).toHaveCount(1)
})
