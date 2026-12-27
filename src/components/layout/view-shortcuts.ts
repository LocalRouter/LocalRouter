import type { View } from "./sidebar"

/** The views ⌘1, ⌘2, … open, in this order. */
export const SHORTCUT_VIEWS: readonly View[] = ["dashboard", "clients", "resources", "mcp-servers", "optimize-overview", "settings"]

export function viewForKey(key: string): View | undefined {
  return /^[1-9]$/.test(key) ? SHORTCUT_VIEWS[Number(key) - 1] : undefined
}

/** What to show beside a view, such as "⌘1". Undefined for a view without a shortcut. */
export function shortcutLabel(view: View): string | undefined {
  const index = SHORTCUT_VIEWS.indexOf(view)
  return index < 0 ? undefined : `⌘${index + 1}`
}
