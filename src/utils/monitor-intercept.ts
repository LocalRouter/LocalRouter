import type { InterceptRule, MonitorIntercept } from "@/types/tauri-commands"

interface InterceptServer {
  get: () => Promise<MonitorIntercept | null>
  /** Without a rule, clears the one with this id, or any. Returns the id of the rule it set. */
  set: (rule: InterceptRule | null, id: string | null) => Promise<string | null>
}

/**
 * The intercept rule of the server, as one view shows and changes it. The rule
 * is shared by all UIs and MCP clients of the server: the view shows whatever
 * rule is active, and clears on leaving only the one it set.
 */
export function createIntercept(server: InterceptServer, onError: (action: "start" | "stop", error: unknown) => void) {
  let rule: InterceptRule | null = null
  const subscribers = new Set<() => void>()
  // The rule this view set. Its id is null if the server gives none.
  let own: { id: string | null } | null = null
  let shown = false
  // Counts what was asked: only the answer to the last question is shown.
  let asked = 0
  let expiry: ReturnType<typeof setTimeout> | undefined

  const show = (next: InterceptRule | null) => {
    clearTimeout(expiry)
    rule = next
    subscribers.forEach((notify) => notify())
  }

  const load = async () => {
    const question = ++asked
    const active = await server.get()
    if (question !== asked || !shown) return
    show(active?.rule ?? null)
    if (active?.expires_in_ms != null) expiry = setTimeout(() => load().catch(console.error), active.expires_in_ms + 100)
  }

  const clearOwn = () => {
    if (!own) return
    const { id } = own
    own = null
    server.set(null, id).catch(console.error)
  }

  return {
    get: () => rule,
    subscribe: (notify: () => void) => {
      subscribers.add(notify)
      return () => { subscribers.delete(notify) }
    },
    load,
    /** Start with this rule, or stop with null. */
    change: async (next: InterceptRule | null) => {
      const question = ++asked
      try {
        const id = await server.set(next, null)
        own = next ? { id } : null
        if (!shown) return clearOwn()
        if (question === asked) show(next)
        else await load()
      } catch (error) {
        onError(next ? "start" : "stop", error)
        // An answer that was on its way is not shown any more
        if (shown) load().catch(console.error)
      }
    },
    enter: () => {
      shown = true
      load().catch(console.error)
    },
    leave: () => {
      shown = false
      clearTimeout(expiry)
      clearOwn()
    },
  }
}
