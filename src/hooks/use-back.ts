import { useEffect, useRef } from "react"
import { backStack } from "@/lib/back"

/** While `active`, a phone's back button calls `goBack`. The latest to become active comes first. */
export function useBack(active: boolean, goBack: () => void) {
  const latest = useRef(goBack)
  latest.current = goBack
  useEffect(() => (active ? backStack.add(() => latest.current()) : undefined), [active])
}
