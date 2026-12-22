import { test, expect } from '@playwright/test'
import { signInReturnPort } from '../../../src/lib/sign-in'

test('only a sign-in that returns to this machine has a return port', () => {
  const page = (redirect: string) => `https://auth.example.com/authorize?state=s&redirect_uri=${encodeURIComponent(redirect)}`
  expect(signInReturnPort(page('http://localhost:1455/auth/callback'))).toBe(1455)
  expect(signInReturnPort(page('http://127.0.0.1/callback'))).toBe(80)
  for (const other of [page('https://localhost:1455/callback'), page('http://example.com:1455/callback'), page('not a url'), 'https://github.com/login/device', 'nonsense'])
    expect(signInReturnPort(other), other).toBeNull()
})
