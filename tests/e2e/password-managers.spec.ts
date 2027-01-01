import { expect, test, type Page } from '@playwright/test'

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

test('a read password is listed under its password manager', async ({ page }) => {
  await openPage(page)
  await page.locator('main').getByRole('listitem').getByRole('button', { name: /logo Bitwarden/ }).click()
  await page.getByRole('button', { name: 'See what is always redacted' }).click()
  await expect(page.getByRole('region', { name: /Bitwarden/ }).getByRole('listitem')).toHaveCount(1)
})
