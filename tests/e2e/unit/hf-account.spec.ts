import { expect, test } from '@playwright/test'
import type { HfAccount, HfSignInStatus } from '../../../src/types/tauri-commands'
import { createHfAccountStore, SIGNED_OUT } from '../../../src/utils/hf-account'

const ADA: HfAccount = { signed_in: true, method: 'oauth', username: 'ada', expires_at: null }
const status = (state: HfSignInStatus['state'], account: HfAccount | null = null): HfSignInStatus => ({ state, message: null, account })
const settle = () => new Promise((resolve) => setTimeout(resolve, 30))

function setup(overrides: Partial<Parameters<typeof createHfAccountStore>[0]> = {}) {
  const log: string[] = []
  const store = createHfAccountStore({
    account: async () => SIGNED_OUT,
    startSignIn: async () => ({ flow_id: 'flow', auth_url: 'https://auth' }),
    pollSignIn: async () => status('pending'),
    cancelSignIn: async (id) => { log.push(`cancelled ${id}`) },
    openBrowser: async (url) => { log.push(`opened ${url}`) },
    ...overrides,
  }, {
    pollMs: 1,
    onSignedIn: (account) => log.push(`signed in ${account.username}`),
    onError: (message) => log.push(message),
  })
  return { store, log }
}

test('a failed check is not taken for being signed out', async () => {
  let answer: () => Promise<HfAccount> = () => Promise.reject(new Error('offline'))
  const { store } = setup({ account: () => answer() })
  await store.check()
  expect(store.get()).toMatchObject({ account: null, checkFailed: true })

  answer = async () => ADA
  await store.check()
  expect(store.get()).toMatchObject({ account: ADA, checkFailed: false })

  answer = () => Promise.reject(new Error('offline'))
  await store.check()
  expect(store.get()).toMatchObject({ account: ADA, checkFailed: true })
})

test('each check asks again, and an answer older than a change is dropped', async () => {
  let asked = 0
  let answer: (account: HfAccount) => void = () => {}
  const { store } = setup({ account: () => { asked++; return new Promise((resolve) => { answer = resolve }) } })
  const first = store.check()
  void store.check()
  expect(asked).toBe(1)
  store.publish(ADA)
  answer(SIGNED_OUT)
  await first
  expect(store.get().account).toEqual(ADA)
  void store.check()
  expect(asked).toBe(2)
})

test('a sign-in completes while no card is shown', async () => {
  let polls = 0
  const { store, log } = setup({ pollSignIn: async () => ++polls < 3 ? status('pending') : status('success', ADA) })
  const unsubscribe = store.subscribe(() => {})
  await store.signIn()
  expect(store.get().signIn?.auth_url).toBe('https://auth')
  unsubscribe()
  await expect.poll(() => store.get().account).toEqual(ADA)
  expect(store.get().signIn).toBeNull()
  expect(log).toEqual(['opened https://auth', 'signed in ada'])
})

test('a cancelled sign-in is cancelled on the server and says nothing more', async () => {
  const { store, log } = setup()
  await store.signIn()
  await store.cancelSignIn()
  await settle()
  expect(store.get().signIn).toBeNull()
  expect(log).toEqual(['opened https://auth', 'cancelled flow'])
})

test('a browser that does not open leaves no sign-in behind', async () => {
  const { store, log } = setup({ openBrowser: () => Promise.reject(new Error('no browser')) })
  await store.signIn()
  expect(store.get().signIn).toBeNull()
  expect(log).toEqual(['cancelled flow', 'Could not start Hugging Face sign-in: Error: no browser'])
})
