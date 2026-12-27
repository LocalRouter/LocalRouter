import type { HfAccount, HfSignInStart, HfSignInStatus } from "@/types/tauri-commands"
import { pollUntil } from "./poll"

export const SIGNED_OUT: HfAccount = { signed_in: false, method: null, username: null, expires_at: null }

export interface HfAccountState {
  /** The last known account. Null until the server has answered once. */
  account: HfAccount | null
  /** The last check failed: `account` may be out of date. */
  checkFailed: boolean
  /** The browser sign-in that is waiting for the user. */
  signIn: HfSignInStart | null
}

interface HfAccountServer {
  account: () => Promise<HfAccount>
  startSignIn: () => Promise<HfSignInStart>
  pollSignIn: (flowId: string) => Promise<HfSignInStatus>
  cancelSignIn: (flowId: string) => Promise<unknown>
  openBrowser: (url: string) => Promise<unknown>
}

/**
 * The Hugging Face account of the server, shared by all cards that show it. A
 * sign-in belongs to the store, so it completes when its card is gone: the
 * server stores the tokens only once it is asked how the sign-in went.
 */
export function createHfAccountStore(
  server: HfAccountServer,
  { onSignedIn, onError, pollMs = 1500 }: {
    onSignedIn: (account: HfAccount) => void
    onError: (message: string) => void
    pollMs?: number
  }
) {
  let state: HfAccountState = { account: null, checkFailed: false, signIn: null }
  const subscribers = new Set<() => void>()
  let checking: Promise<void> | null = null
  // Counts the known changes: an answer asked for before one is out of date.
  let changes = 0
  let starting = false
  let stopPolling = () => {}

  const update = (change: Partial<HfAccountState>) => {
    state = { ...state, ...change }
    subscribers.forEach((notify) => notify())
  }

  const get = () => state

  const publish = (account: HfAccount) => {
    changes += 1
    update({ account, checkFailed: false })
  }

  /** Ask the server who is signed in. Callers at the same time share one request. */
  const check = (): Promise<void> => {
    if (checking) return checking
    const asked = changes
    const current = server.account()
      .then(
        (account) => { if (asked === changes) update({ account, checkFailed: false }) },
        () => { if (asked === changes) update({ checkFailed: true }) },
      )
      .finally(() => { checking = null })
    checking = current
    return current
  }

  const signIn = async () => {
    if (starting || get().signIn) return
    starting = true
    try {
      const started = await server.startSignIn()
      update({ signIn: started })
      try {
        await server.openBrowser(started.auth_url)
      } catch (error) {
        await cancelSignIn()
        throw error
      }
      if (get().signIn !== started) return
      stopPolling = pollUntil<HfSignInStatus>({
        every: pollMs,
        ask: async () => {
          const status = await server.pollSignIn(started.flow_id)
          return status.state === "pending" ? null : status
        },
        onAnswer: (status) => {
          update({ signIn: null })
          if (status.state === "success" && status.account) {
            publish(status.account)
            onSignedIn(status.account)
          } else if (status.state === "error") {
            onError(`Hugging Face sign-in failed: ${status.message ?? "unknown error"}`)
          } else if (status.state === "timeout") {
            onError("Hugging Face sign-in timed out")
          }
        },
        onGiveUp: (error) => {
          void cancelSignIn()
          onError(`Hugging Face sign-in failed: ${error}`)
        },
      })
    } catch (error) {
      onError(`Could not start Hugging Face sign-in: ${error}`)
    } finally {
      starting = false
    }
  }

  const cancelSignIn = async () => {
    stopPolling()
    const flow = state.signIn
    if (!flow) return
    update({ signIn: null })
    await server.cancelSignIn(flow.flow_id).catch(() => {})
  }

  return {
    get,
    subscribe: (notify: () => void) => {
      subscribers.add(notify)
      return () => { subscribers.delete(notify) }
    },
    /** What the user changed the account to. */
    publish,
    check,
    signIn,
    cancelSignIn,
  }
}
