/**
 * What the back button or gesture of an Android phone does. `MainActivity.kt`
 * asks `window.__LOCALROUTER_BACK__`, and leaves the app when it returns false.
 */

declare global {
  interface Window {
    __LOCALROUTER_BACK__?: () => boolean
  }
}

/** Dialogs, menus and other layers that Escape closes. */
const LAYERS = ["dialog", "alertdialog", "menu", "listbox"].map((role) => `[role=${role}][data-state=open]`).join()

export class BackStack {
  private handlers: (() => void)[] = []

  /** Calls `handler` for the next step back, until the returned function is called. */
  add(handler: () => void): () => void {
    this.handlers.push(handler)
    return () => {
      this.handlers = this.handlers.filter((other) => other !== handler)
    }
  }

  /** Goes one step back. False when there is nothing to go back to. */
  back(page: Pick<Document, "querySelector" | "dispatchEvent"> = document): boolean {
    if (page.querySelector(LAYERS)) {
      page.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }))
      return true
    }
    const handler = this.handlers[this.handlers.length - 1]
    handler?.()
    return handler !== undefined
  }
}

const MAX_HISTORY = 50

/** The place itself, or its page when it only opens the add dialog there. */
function withoutAddDialog<Place extends { subTab?: string | null }>(place: Place): Place {
  const add = place.subTab?.match(/^(?:(providers)\/)?add\//)
  return add ? { ...place, subTab: add[1] ?? null } : place
}

/**
 * The places to go back to after moving from `from` to `to`. Moving to the
 * last one, as a view's own "Back" button does, is a step back. Going back
 * opens no add dialog.
 */
export function nextHistory<Place extends { subTab?: string | null }>(history: Place[], from: Place, to: Place): Place[] {
  const last = history[history.length - 1]
  if (last && JSON.stringify(last) === JSON.stringify(to)) return history.slice(0, -1)
  const left = withoutAddDialog(from)
  if (JSON.stringify(left) === JSON.stringify(to)) return history
  return [...history, left].slice(-MAX_HISTORY)
}

export const backStack = new BackStack()

if (typeof window !== "undefined") window.__LOCALROUTER_BACK__ = () => backStack.back()
