import type { ProviderFreeTierStatus, SetProviderFreeTierUsageParams } from "@/types/tauri-commands"

/** The inputs of the Set Usage dialog, as typed. */
export interface UsageFields {
  creditUsedUsd: string
  creditRemainingUsd: string
  dailyRequests: string
  monthlyRequests: string
  monthlyTokens: string
}

export const EMPTY_USAGE: UsageFields = {
  creditUsedUsd: "",
  creditRemainingUsd: "",
  dailyRequests: "",
  monthlyRequests: "",
  monthlyTokens: "",
}

/** What the dialog shows when it opens. */
export function usageFields(status: ProviderFreeTierStatus): UsageFields {
  const text = (value: number | null) => (value != null ? String(value) : "")
  return {
    creditUsedUsd: text(status.credit_used_usd),
    creditRemainingUsd: text(status.credit_remaining_usd),
    dailyRequests: text(status.rate_rpd_used),
    monthlyRequests: text(status.rate_monthly_calls_used),
    monthlyTokens: text(status.rate_monthly_tokens_used),
  }
}

/**
 * The fields the user changed; the others are null and stay as they are.
 * Sending back a value nobody edited would fix it in place: a remaining
 * balance, for one, takes precedence over the used credits.
 */
export function changedUsage(
  shown: UsageFields,
  values: UsageFields,
): Omit<SetProviderFreeTierUsageParams, "providerInstance"> {
  const changed = (key: keyof UsageFields, parse: (text: string) => number) => {
    const text = values[key].trim()
    if (!text || text === shown[key]) return null
    const value = parse(text)
    return Number.isFinite(value) ? value : null
  }
  const integer = (text: string) => parseInt(text, 10)
  return {
    creditUsedUsd: changed("creditUsedUsd", parseFloat),
    creditRemainingUsd: changed("creditRemainingUsd", parseFloat),
    dailyRequests: changed("dailyRequests", integer),
    monthlyRequests: changed("monthlyRequests", integer),
    monthlyTokens: changed("monthlyTokens", integer),
  }
}
