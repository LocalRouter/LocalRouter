export type MemoryRunKind = "compact" | "recompact" | "reindex"
export interface MemoryRunProgress { current: number; total: number }

/** The runs under way, by client. */
export type MemoryRuns = Record<string, Partial<Record<MemoryRunKind, MemoryRunProgress>>>

/** A run that has reported no progress yet. */
export const STARTED: MemoryRunProgress = { current: 0, total: 0 }

/** The runs after one of a client made progress, or ended (null). Those of other clients stay. */
export function withRun(runs: MemoryRuns, clientId: string, kind: MemoryRunKind, progress: MemoryRunProgress | null): MemoryRuns {
  const { [kind]: _previous, ...others } = runs[clientId] ?? {}
  return { ...runs, [clientId]: progress ? { ...others, [kind]: progress } : others }
}
