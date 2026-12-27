import { useEffect, useRef, useState } from "react"
import { PendingSave } from "@/utils/pending-save"

/** A `PendingSave` for a view: always calls the latest `save`, and saves what waits when the view goes away. */
export function usePendingSave<T>(
  delay: number,
  save: (id: string, edits: T) => Promise<void>,
  merge?: (earlier: T, later: T) => T,
): PendingSave<T> {
  const latest = useRef(save)
  latest.current = save
  const [pending] = useState(() => new PendingSave<T>(delay, (id, edits) => latest.current(id, edits), merge))
  useEffect(() => () => { pending.flush().catch(() => {}) }, [pending])
  return pending
}
