import { useSyncExternalStore } from "react"

/** Below this, as on a phone, one thing is shown at a time. Tailwind's `md`. */
const QUERY = "(max-width: 767px)"

function subscribe(listener: () => void) {
  const query = window.matchMedia(QUERY)
  query.addEventListener("change", listener)
  return () => query.removeEventListener("change", listener)
}

export function useNarrow(): boolean {
  return useSyncExternalStore(subscribe, () => window.matchMedia(QUERY).matches)
}
