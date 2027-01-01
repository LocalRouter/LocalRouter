/** What the page of the password managers shows, without a UI. */
import type {
  PasswordLockAfter,
  PasswordManagerField,
  PasswordManagerInfo,
  PasswordManagerChanges,
  PasswordManagerStatus,
} from "@/types/tauri-commands"

const minutes = (n: number): [string, string] =>
  [`minutes:${n}`, n % 60 === 0 ? (n === 60 ? "1 hour" : `${n / 60} hours`) : n === 1 ? "1 minute" : `${n} minutes`]

/** The choices of Bitwarden's "Vault timeout". */
const LOCK_CHOICES: [value: string, label: string][] = [
  ["immediately", "Immediately after each use"],
  ...[1, 5, 15, 30, 60, 240].map(minutes),
  ["restart", "Only when LocalRouter restarts"],
  ["never", "Never"],
]

/** Stands for a number of minutes that is not in the list. */
export const OWN_TIME = "own"
/** A day; longer is "Never". */
const MOST_MINUTES = 24 * 60

/** The number of minutes that was typed, if it can be used. */
export function ownMinutes(text: string): number | null {
  const minutes = Number(text)
  return Number.isInteger(minutes) && minutes >= 1 && minutes <= MOST_MINUTES ? minutes : null
}

export const lockValue = (after: PasswordLockAfter): string =>
  typeof after === "string" ? after : `minutes:${after.minutes}`

export function lockAfter(value: string): PasswordLockAfter {
  if (value.startsWith("minutes:")) return { minutes: Number(value.slice("minutes:".length)) }
  return value as "immediately" | "restart" | "never"
}

/** With the value of a configuration that was written by hand, too. */
export function lockChoices(after: PasswordLockAfter): [value: string, label: string][] {
  const value = lockValue(after)
  const known = LOCK_CHOICES.some(([choice]) => choice === value)
  const choices = known || typeof after === "string" ? LOCK_CHOICES : [minutes(after.minutes), ...LOCK_CHOICES]
  return [...choices, [OWN_TIME, "Another time…"]]
}

export function changesOf(manager: PasswordManagerInfo): PasswordManagerChanges {
  const { name, enabled, options, lock } = manager
  return { name, enabled, options: options ?? {}, lock }
}

/** What is still missing in a form; empty if it can be sent. */
export function missingFields(fields: PasswordManagerField[], values: Record<string, string>): string[] {
  return fields
    .filter((field) => !field.optional && !(field.secret ? values[field.key] : values[field.key]?.trim()))
    .map((field) => field.label)
}

/** What a new form starts with: only choices that have to be made have one. */
export function startValues(fields: PasswordManagerField[]): Record<string, string> {
  const chosen = fields.filter((field) => field.choices.length > 0).map((field) => [field.key, field.choices[0][0]])
  return Object.fromEntries(chosen)
}

export function statusText({ state, locks_in }: PasswordManagerStatus): string {
  switch (state) {
    case "not_installed": return "Not installed"
    case "signed_out": return "Signed out"
    case "locked": return "Locked"
    case "failed": return "Not working"
    case "unlocked": {
      if (locks_in === null) return "Unlocked"
      const left = Math.max(1, Math.ceil(locks_in / 60))
      return `Unlocked · locks in ${left === 1 ? "1 minute" : `${left} minutes`} if it is not used`
    }
  }
}

/** What is sent for a form: everything that was filled in. */
export function givenValues(fields: PasswordManagerField[], values: Record<string, string>): Record<string, string> {
  const filled = { ...startValues(fields), ...values }
  const given = fields.filter((field) => filled[field.key]).map((field) => [field.key, filled[field.key]])
  return Object.fromEntries(given)
}
