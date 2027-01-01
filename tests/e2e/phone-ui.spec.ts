import { readFileSync } from 'node:fs'
import { expect, test, type Page } from '@playwright/test'

/** Makes the demo behave like the phone app, whose server runs on the phone. */
async function asPhoneApp(page: Page, answers: Record<string, unknown> = {}) {
  await page.addInitScript((answers) => {
    const mark = () => document.documentElement?.setAttribute('data-phone-app', 'android')
    mark()
    new MutationObserver(mark).observe(document, { childList: true })
    let handler: ((cmd: string, args: unknown) => unknown) | undefined
    Object.defineProperty(Window.prototype, '__TAURI_IPC_HANDLER__', {
      get: () => handler,
      set: (original: typeof handler) => {
        handler = (cmd, args) => (cmd in answers ? answers[cmd] : original!(cmd, args))
      },
    })
  }, {
    get_background_service: null,
    detect_local_server: null,
    get_connection_status: {
      server_id: 'builtin', server_name: 'Built-in server', kind: 'builtin', state: 'connected', error: null,
      version: '1.0.0', os: 'android', same_machine: true, grants: null,
    },
    ...answers,
  })
}

const bar = (page: Page) => page.getByRole('navigation', { name: 'Views' })
const goBack = (page: Page) => page.evaluate(() => window.__LOCALROUTER_BACK__!())
const openMenu = async (page: Page) => {
  await bar(page).getByRole('button', { name: 'More' }).click()
  return page.getByRole('region', { name: 'Menu' })
}
/** Nothing of the page is wider than the screen. */
const expectFits = async (page: Page) =>
  expect(await page.locator('main').evaluate((main) => main.scrollWidth - main.clientWidth)).toBe(0)

test('the main views are in reach and fit the screen', async ({ page }) => {
  await page.goto('/demo')
  for (const [button, heading] of [['Clients', 'Clients'], ['LLMs', 'LLM Providers'], ['MCPs', 'MCP'], ['Dashboard', 'Dashboard']]) {
    await bar(page).getByRole('button', { name: button }).click()
    await expect(page.locator('main').getByRole('heading', { name: heading, exact: true }).first()).toBeVisible()
    await expect(bar(page).getByRole('button', { name: button })).toHaveAttribute('aria-current', 'page')
    await expectFits(page)
  }
})

test('the menu leads to the other views and closes', async ({ page }) => {
  await page.goto('/demo')
  const menu = await openMenu(page)
  await menu.getByRole('button', { name: 'Settings' }).click()
  await expect(page.getByRole('heading', { name: 'Settings', exact: true })).toBeVisible()
  await expect(menu).toHaveAttribute('inert', '')
  await openMenu(page)
  expect(await goBack(page)).toBe(true)
  await expect(menu).toHaveAttribute('inert', '')
  await expect(page.getByRole('heading', { name: 'Settings', exact: true })).toBeVisible()
  // To the dashboard, where nothing is left to go back to.
  expect(await goBack(page)).toBe(true)
  await expect(page.getByRole('heading', { name: 'Dashboard', exact: true })).toBeVisible()
  expect(await goBack(page)).toBe(false)
})

test('a list gives way to the selected item', async ({ page }) => {
  await page.goto('/demo')
  await bar(page).getByRole('button', { name: 'LLMs' }).click()
  await page.getByRole('tab', { name: 'All Models' }).click()
  const search = page.getByPlaceholder('Search models...')
  await page.getByText('gpt-4o-mini', { exact: true }).first().click()
  await expect(search).toBeHidden()
  await expect(page.getByRole('heading', { name: 'gpt-4o-mini' })).toBeVisible()
  await page.getByRole('button', { name: 'Back', exact: true }).click()
  await expect(search).toBeVisible()
})

test('password managers are set up from the phone', async ({ page }, testInfo) => {
  await page.goto('/demo')
  await bar(page).getByRole('button', { name: 'MCPs' }).click()
  await page.locator('main').getByText('Passwords', { exact: true }).click()
  await expect(page.getByRole('heading', { name: 'Password managers' })).toBeVisible()
  await expectFits(page)
  await page.screenshot({ path: testInfo.outputPath('list.png') })
  await page.getByRole('button', { name: 'Connect Keeper' }).click()
  const dialog = page.getByRole('dialog', { name: 'Connect Keeper' })
  await expect(dialog.getByRole('button', { name: 'Install', exact: true })).toBeVisible()
  expect(await dialog.evaluate((dialog) => dialog.scrollWidth - dialog.clientWidth)).toBe(0)
  await page.screenshot({ path: testInfo.outputPath('missing.png') })
  await dialog.getByRole('button', { name: 'Cancel', exact: true }).click()
  await page.getByRole('button', { name: 'Connect Bitwarden' }).click()
  await page.getByRole('dialog').getByRole('button', { name: 'Connect', exact: true }).click()
  await expect(page.getByRole('form', { name: 'Sign in to Bitwarden' })).toBeVisible()
  await expectFits(page)
  await page.screenshot({ path: testInfo.outputPath('sign-in.png') })
  await page.getByRole('button', { name: 'Back to password managers' }).click()
  await page.getByRole('button', { name: /logo Bitwarden/ }).first().click()
  await expect(page.getByRole('button', { name: 'Lock now' })).toBeVisible()
  await expectFits(page)
  await page.screenshot({ path: testInfo.outputPath('details.png') })
})

test('going back closes a dialog first', async ({ page }) => {
  await page.goto('/demo')
  await bar(page).getByRole('button', { name: 'MCPs' }).click()
  await page.getByTitle('Add MCP').click()
  await expect(page.getByRole('dialog')).toBeVisible()
  expect(await goBack(page)).toBe(true)
  await expect(page.getByRole('dialog')).toBeHidden()
  await expect(page.getByRole('heading', { name: 'MCP', exact: true })).toBeVisible()
})

test('the phone app leaves out what only a computer has', async ({ page }) => {
  await asPhoneApp(page)
  await page.goto('/demo')
  const switcher = page.getByRole('button', { name: /^Server: / })
  await switcher.click()
  await expect(page.getByRole('menuitem', { name: /Built-in server/ })).toContainText('Runs on this phone, also while the app is closed')
  await page.keyboard.press('Escape')

  const menu = await openMenu(page)
  await menu.getByRole('button', { name: 'Settings' }).click()
  await expect(page.getByRole('tab', { name: 'Health Checks' })).toBeVisible()
  await expect(page.getByRole('tab', { name: 'Updates' })).toHaveCount(0)
  await expect(page.getByRole('tab', { name: 'Appearance' })).toHaveCount(0)
  await expect(page.getByText('Start LocalRouter at login')).toHaveCount(0)
  await page.getByRole('tab', { name: 'Servers' }).click()
  await expect(page.getByText('Background service')).toHaveCount(0)
})

test('a server on a phone is not offered programs to run', async ({ page }) => {
  await asPhoneApp(page)
  await page.goto('/demo')
  await bar(page).getByRole('button', { name: 'MCPs' }).click()
  await expect(page.getByText('Marketplace', { exact: true }).first()).toBeVisible()
  await expect(page.locator('main').getByText('Coding Agents')).toHaveCount(0)
  await page.getByTitle('Add MCP').click()
  const dialog = page.getByRole('dialog')
  await expect(dialog.getByText('Only MCP servers reached over the network')).toBeVisible()
  await expect(dialog.getByText('Everything Demo')).toHaveCount(0)
  await dialog.getByRole('tab', { name: 'Custom' }).click()
  await expect(dialog.getByRole('option', { name: /STDIO/ })).toHaveCount(0)
  await goBack(page)
  await bar(page).getByRole('button', { name: 'LLMs' }).click()
  await page.locator('main button:has(svg.lucide-plus)').first().click()
  await expect(dialog.getByText('Local Providers', { exact: true })).toBeVisible()
  await expect(dialog.getByText('Local Embedded Providers')).toHaveCount(0)
})

test('a phone controlling a computer has the computer’s features', async ({ page }) => {
  await asPhoneApp(page, {
    get_connection_status: {
      server_id: 'home', server_name: 'Home server', kind: 'remote', state: 'connected', error: null,
      version: '1.0.0', os: 'macos', same_machine: false, grants: null,
    },
  })
  await page.goto('/demo')
  await bar(page).getByRole('button', { name: 'MCPs' }).click()
  await expect(page.locator('main').getByText('Coding Agents')).toBeVisible()
})

test('links leave the phone app for the browser', async ({ page }) => {
  await asPhoneApp(page)
  await page.goto('/demo')
  await expect(bar(page)).toBeVisible()
  const opened = await page.evaluate(async (module) => {
    const { openLinksOutside } = await import(/* @vite-ignore */ module)
    openLinksOutside()
    const calls: unknown[] = []
    const answer = window.__TAURI_IPC_HANDLER__!
    window.__TAURI_IPC_HANDLER__ = (cmd: string, args: unknown) => {
      if (cmd === 'open_link') calls.push(args)
      return cmd === 'open_link' ? null : answer(cmd, args)
    }
    const page = document.createElement('div')
    page.innerHTML = `<a href="https://a.example/sign-in?x=1" target="_blank"><b>out</b></a>
      <a href="mailto:a@b.example" target="_blank">mail</a><a href="#here">stay</a>`
    document.body.append(page)
    page.querySelectorAll<HTMLElement>('b, a:not(:has(b))').forEach((link) => link.click())
    page.remove()
    await new Promise((resolve) => setTimeout(resolve))
    return { calls, at: location.pathname + location.hash }
  }, `/@fs${process.cwd()}/src/lib/open-link.ts`)
  expect(opened.calls).toEqual([{ url: 'https://a.example/sign-in?x=1' }, { url: 'mailto:a@b.example' }])
  expect(opened.at).toBe('/demo#here')
})

test('a stopped server is explained and can be started', async ({ page }) => {
  await asPhoneApp(page, {
    get_connection_status: {
      server_id: 'builtin', server_name: 'Built-in server', kind: 'builtin', state: 'disconnected', error: 'refused',
      version: '1.0.0', os: 'android', same_machine: true, grants: null,
    },
  })
  await page.goto('/demo')
  const alert = page.getByRole('alert').filter({ hasText: 'The server on this phone is stopped' })
  await expect(alert.getByRole('button', { name: 'Start' })).toBeVisible()
})

test('servers are turned off and on', async ({ page }, testInfo) => {
  await asPhoneApp(page)
  // The demo's own answer, which changes with the switches.
  await page.addInitScript(() => {
    const handler = Object.getOwnPropertyDescriptor(Window.prototype, '__TAURI_IPC_HANDLER__')!
    Object.defineProperty(Window.prototype, '__TAURI_IPC_HANDLER__', {
      get: handler.get,
      set: (original: (cmd: string, args: unknown) => unknown) => {
        handler.set!(original)
        const answer = handler.get!()
        handler.set!((cmd: string, args: unknown) => (cmd === 'get_connection_status' ? original : answer)(cmd, args))
      },
    })
  })
  await page.goto('/demo')
  const menu = await openMenu(page)
  await menu.getByRole('button', { name: 'Settings' }).click()
  await page.getByRole('tab', { name: 'Servers' }).click()
  const builtin = page.getByRole('switch', { name: 'Built-in server is on' })
  const home = page.getByRole('switch', { name: 'Home server is on' })
  await expect(builtin).toBeChecked()
  await home.click()
  await expect(home).not.toBeChecked()
  await expect(page.getByText('Turned off')).toHaveCount(1)
  await expectFits(page)

  // Only what is on can be switched to.
  await page.getByRole('button', { name: /^Server: / }).click()
  await expect(page.getByRole('menuitem', { name: /Built-in server/ })).toBeVisible()
  await expect(page.getByRole('menuitem', { name: /Home server/ })).toHaveCount(0)
  await page.keyboard.press('Escape')

  await builtin.click()
  await expect(builtin).not.toBeChecked()
  const banner = page.getByRole('status').filter({ hasText: 'Built-in server is turned off' })
  await expect(banner).toBeVisible()
  await page.screenshot({ path: testInfo.outputPath('off.png') })
  await banner.getByRole('button', { name: 'Turn on' }).click()
  await expect(banner).toBeHidden()
  await expect(builtin).toBeChecked()
})

const approval = (id: string) => ({
  request_id: id, client_id: 'c', client_name: 'Notes app', tool_name: 'send_mail', server_name: 'mail',
  arguments_preview: '{"to":"someone"}', timeout_seconds: 60, created_at_secs_ago: 0,
})

test('approvals are answered on the page, one after the other', async ({ page }, testInfo) => {
  await asPhoneApp(page, {
    list_pending_approvals: ['one', 'two'].map((request_id) => ({ kind: 'firewall', request_id, notify_only: false })),
    get_firewall_approval_details: approval('one'),
  })
  await page.goto('/demo')
  const card = page.getByRole('alertdialog', { name: 'Approval required' })
  await expect(card).toContainText('Notes app')
  await expect(page.getByText('1 more waiting')).toBeVisible()
  const box = (await card.boundingBox())!
  expect(box.x).toBeGreaterThanOrEqual(0)
  expect(box.x + box.width).toBeLessThanOrEqual(412)
  await page.screenshot({ path: testInfo.outputPath('approval.png') })
  // Neither answers it nor moves the page behind it.
  expect(await goBack(page)).toBe(true)
  await expect(card).toBeVisible()
  // Its menu opens above it.
  await card.getByRole('button', { name: /Allow/ }).locator('xpath=following-sibling::button').click()
  await page.getByRole('menuitem').first().click({ trial: true })
  await page.keyboard.press('Escape')
  await card.getByRole('button', { name: 'Deny' }).first().click()
  await expect(page.getByText('1 more waiting')).toBeHidden()
  await expect(card).toBeVisible()
  await card.getByRole('button', { name: 'Deny' }).first().click()
  await expect(card).toBeHidden()
})

/** What the page answers with, in the place of the demo. */
async function recordAnswers(page: Page, commands: string[], fail?: string, steps: Record<string, unknown[]> = {}) {
  await page.evaluate(([commands, fail, steps]) => {
    const w = window as unknown as { __TAURI_IPC_HANDLER__: (cmd: string, args: unknown) => unknown; answers: unknown[] }
    const handler = w.__TAURI_IPC_HANDLER__
    w.answers = []
    Object.defineProperty(window, '__TAURI_IPC_HANDLER__', {
      value: (cmd: string, args: { password?: string }) => {
        if (!commands.includes(cmd)) return handler(cmd, args)
        w.answers.push([cmd, args])
        if (fail && args.password === fail) throw 'Wrong password'
        return steps[cmd]?.shift() ?? null
      },
    })
  }, [commands, fail, steps] as const)
  return () => page.evaluate(() => (window as unknown as { answers: unknown[] }).answers)
}

test('a locked vault is unlocked where a client waits for it', async ({ page }, testInfo) => {
  await asPhoneApp(page, {
    list_pending_approvals: [{ kind: 'firewall', request_id: 'one', notify_only: false }],
    get_firewall_approval_details: {
      ...approval('one'), tool_name: '', arguments_preview: '', server_name: '_password_unlock',
      password_unlock: {
        id: 'vault', name: 'Bitwarden', kind: 'bitwarden', account: 'me@example.com', server: 'https://vault.example.com',
        app: 'Touch ID', password: 'Password of the vault', note: null,
      },
    },
  })
  await page.goto('/demo')
  const card = page.getByRole('alertdialog', { name: 'Approval required' })
  await expect(card).toContainText('Notes app')
  await expect(card).toContainText('me@example.com')
  await expect(card.getByRole('button', { name: 'Unlock with Touch ID' })).toBeVisible()
  await page.screenshot({ path: testInfo.outputPath('unlock.png') })
  const answers = await recordAnswers(page, ['unlock_password_manager', 'submit_firewall_approval'], 'wrong')
  const unlock = card.getByRole('button', { name: 'Unlock', exact: true })
  await expect(unlock).toBeDisabled()
  await card.getByLabel('Password of the vault').fill('wrong')
  await unlock.click()
  await expect(card).toContainText('Wrong password')
  await card.getByLabel('Password of the vault').fill('right')
  await unlock.click()
  await expect(card).toBeHidden()
  expect(await answers()).toEqual(['wrong', 'right'].map((password) => ['unlock_password_manager', { id: 'vault', password }]))
})

test('a locked vault that wants a code is unlocked too', async ({ page }, testInfo) => {
  await asPhoneApp(page, {
    list_pending_approvals: [{ kind: 'firewall', request_id: 'one', notify_only: false }],
    get_firewall_approval_details: {
      ...approval('one'), tool_name: '', arguments_preview: '', server_name: '_password_unlock',
      password_unlock: {
        id: 'vault', name: 'Keeper', kind: 'keeper', account: 'me@example.com', server: null,
        app: null, password: 'Master password', note: null,
      },
    },
  })
  await page.goto('/demo')
  const card = page.getByRole('alertdialog', { name: 'Approval required' })
  await expect(card).toContainText('me@example.com')
  const code = {
    step: 'form', id: 'code', title: 'Two-step login', description: 'Enter the code of your two-step login.', url: null,
    fields: [{ key: 'code', label: 'Code', secret: false, optional: false, placeholder: '', help: '', choices: [] }],
  }
  const commands = ['unlock_password_manager', 'continue_password_manager_unlock', 'password_manager_cancel_sign_in']
  const answers = await recordAnswers(page, commands, undefined, {
    unlock_password_manager: [code],
    continue_password_manager_unlock: [{ ...code, description: 'The code is not correct.' }, { step: 'done' }],
  })
  await card.getByLabel('Master password').fill('right')
  await card.getByRole('button', { name: 'Unlock', exact: true }).click()
  await card.getByLabel('Code').fill('111111')
  await page.screenshot({ path: testInfo.outputPath('code.png') })
  await card.getByRole('button', { name: 'Continue' }).click()
  await expect(card).toContainText('The code is not correct.')
  await expect(card.getByLabel('Code')).toHaveValue('')
  await card.getByLabel('Code').fill('424242')
  await card.getByRole('button', { name: 'Continue' }).click()
  await expect(card).toBeHidden()
  const next = (code: string) => ['continue_password_manager_unlock', { id: 'vault', form: 'code', values: { code } }]
  expect(await answers()).toEqual([['unlock_password_manager', { id: 'vault', password: 'right' }], next('111111'), next('424242')])
})

test('an item is written after the user agrees', async ({ page }, testInfo) => {
  await asPhoneApp(page, {
    list_pending_approvals: [{ kind: 'firewall', request_id: 'one', notify_only: false }],
    get_firewall_approval_details: {
      ...approval('one'), server_name: '_password_write', arguments_preview: '',
      password_write: {
        id: 'vault', name: 'Bitwarden', kind: 'bitwarden', new: true, delete: false, note: false, item: 'Android signing key', renamed: null,
        username: 'release', url: 'https://example.com', password: 'generated', notes: false, file: '/Users/me/keys/release.jks',
      },
    },
  })
  await page.goto('/demo')
  const card = page.getByRole('alertdialog', { name: 'Approval required' })
  for (const text of ['Android signing key', 'New login', 'release', 'https://example.com', 'A new random one', '/Users/me/keys/release.jks']) {
    await expect(card).toContainText(text)
  }
  await expect(card.getByRole('button', { name: 'More allow options' })).toBeHidden()
  await page.screenshot({ path: testInfo.outputPath('write.png') })
  const answers = await recordAnswers(page, ['submit_firewall_approval'])
  await card.getByRole('button', { name: 'Allow Once' }).click()
  await expect(card).toBeHidden()
  expect(await answers()).toEqual([['submit_firewall_approval', expect.objectContaining({ requestId: 'one', action: 'allow_once' })]])
})

test('an item is deleted after the user agrees', async ({ page }) => {
  await asPhoneApp(page, {
    list_pending_approvals: [{ kind: 'firewall', request_id: 'one', notify_only: false }],
    get_firewall_approval_details: {
      ...approval('one'), server_name: '_password_write', arguments_preview: '',
      password_write: {
        id: 'vault', name: 'Bitwarden', kind: 'bitwarden', new: false, delete: true, note: false, item: 'Old account (me)', renamed: null,
        username: null, url: null, password: null, notes: false, file: null,
      },
    },
  })
  await page.goto('/demo')
  const card = page.getByRole('alertdialog', { name: 'Approval required' })
  await expect(card).toContainText('Delete:')
  await expect(card).toContainText('Old account (me)')
})

test('a tapped notification opens its approval first', async ({ page }) => {
  await asPhoneApp(page, {
    list_pending_approvals: [
      { kind: 'firewall', request_id: '1', notify_only: false },
      { kind: 'sampling', request_id: '2', notify_only: false },
    ],
    get_firewall_approval_details: approval('1'),
    get_sampling_approval_details: {
      request_id: '2', server_id: 'mail', message_count: 1, system_prompt: null, messages_preview: [],
      model_preferences: null, max_tokens: null, timeout_seconds: 60, created_at_secs_ago: 0,
    },
    take_tapped_approval: { kind: 'sampling', request_id: '2' },
  })
  await page.goto('/demo')
  const card = page.getByRole('alertdialog')
  await expect(card.getByRole('heading', { name: 'Sampling Request' })).toBeVisible()
  await expect(page.getByText('1 more waiting')).toBeVisible()

  // Another one while the app is open, with all that its dialog offers.
  await page.evaluate(() => {
    const handler = (window as unknown as { __TAURI_IPC_HANDLER__: (cmd: string, args: unknown) => unknown }).__TAURI_IPC_HANDLER__
    Object.defineProperty(window, '__TAURI_IPC_HANDLER__', {
      value: (cmd: string, args: unknown) =>
        cmd === 'take_tapped_approval' ? { kind: 'firewall', request_id: '1' } : handler(cmd, args),
    })
  })
  await page.evaluate(async (events) => {
    const { emit } = await import(/* @vite-ignore */ events)
    await emit('approval-tapped')
  }, '/src/stubs/tauri-api-event.ts')
  await expect(card.getByRole('heading', { name: 'Tool Approval' })).toBeVisible()
  await expect(card.getByRole('button', { name: 'Modify' })).toBeVisible()
})

test('after events were missed the page catches up and keeps what was typed', async ({ page }) => {
  await asPhoneApp(page)
  await page.goto('/demo')
  await expect(page.locator('main').getByRole('heading', { name: 'Dashboard' })).toBeVisible()
  const errors: string[] = []
  page.on('pageerror', (error) => errors.push(error.message))
  /** What the app does once it is connected anew. */
  const [, list] = readFileSync('src/browser/bridge.ts', 'utf8').match(/RELOAD_EVENTS = \[([^\]]+)\]/)!
  const catchUp = () => page.evaluate(async ([events, ...names]) => {
    const { emit } = await import(/* @vite-ignore */ events)
    for (const name of names) await emit(name, null)
  }, ['/src/stubs/tauri-api-event.ts', ...list.match(/(?<=')[a-z-]+(?=')/g)!])

  // Asked for again, although no single event tells of a change.
  await page.evaluate(() => {
    const w = window as unknown as { __TAURI_IPC_HANDLER__: (cmd: string, args: unknown) => unknown; asked: string[] }
    const handler = w.__TAURI_IPC_HANDLER__
    w.asked = []
    Object.defineProperty(window, '__TAURI_IPC_HANDLER__', {
      value: (cmd: string, args: unknown) => {
        w.asked.push(cmd)
        return handler(cmd, args)
      },
    })
  })
  await catchUp()
  const asked = () => page.evaluate(() => (window as unknown as { asked: string[] }).asked)
  for (const command of ['get_monitor_events', 'get_traffic_timeline', 'get_usage_limits', 'get_health_cache']) {
    await expect.poll(asked).toContain(command)
  }

  await bar(page).getByRole('button', { name: 'LLMs' }).click()
  const search = page.locator('main').getByRole('textbox').first()
  await search.fill('open')
  await catchUp()
  await page.waitForTimeout(500)
  await expect(search).toHaveValue('open')
  expect(errors).toEqual([])
})
