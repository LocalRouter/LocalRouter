import { test, expect } from '@playwright/test'
import type { ProviderFreeTierStatus } from '../../../src/types/tauri-commands'
import { changedUsage, usageFields } from '../../../src/views/resources/provider-free-tier/usage'

const unchanged = {
  creditUsedUsd: null,
  creditRemainingUsd: null,
  dailyRequests: null,
  monthlyRequests: null,
  monthlyTokens: null,
}

test('the Set Usage dialog sends only the fields that were edited', () => {
  const shown = usageFields({
    credit_used_usd: 1.8,
    credit_remaining_usd: 3.2,
    rate_rpd_used: null,
    rate_monthly_calls_used: null,
    rate_monthly_tokens_used: null,
  } as ProviderFreeTierStatus)

  expect(changedUsage(shown, shown)).toEqual(unchanged)
  expect(changedUsage(shown, { ...shown, creditUsedUsd: '4' })).toEqual({
    ...unchanged,
    creditUsedUsd: 4,
  })
  expect(changedUsage(shown, { ...shown, creditRemainingUsd: '0' })).toEqual({
    ...unchanged,
    creditRemainingUsd: 0,
  })
  // An emptied field stays as it is.
  expect(changedUsage(shown, { ...shown, creditRemainingUsd: '' })).toEqual(unchanged)
})

test('request counters are read as whole numbers', () => {
  const shown = usageFields({
    credit_used_usd: null,
    credit_remaining_usd: null,
    rate_rpd_used: 5,
    rate_monthly_calls_used: 7,
    rate_monthly_tokens_used: 100,
  } as ProviderFreeTierStatus)
  expect(changedUsage(shown, { ...shown, dailyRequests: '12', monthlyTokens: '900' })).toEqual({
    ...unchanged,
    dailyRequests: 12,
    monthlyTokens: 900,
  })
})
