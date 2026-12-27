/**
 * Ask until there is an answer, one question at a time. Gives up after
 * `maxFailures` failures in a row: a connection may be lost for a moment.
 * Returns what stops it; nothing is called afterwards.
 */
export function pollUntil<T>({ ask, every, maxFailures = 3, onAnswer, onGiveUp }: {
  /** Null while there is no answer yet. */
  ask: () => Promise<T | null>
  every: number
  maxFailures?: number
  onAnswer: (answer: T) => void
  onGiveUp: (error: unknown) => void
}): () => void {
  let stopped = false
  let failures = 0
  let timer: ReturnType<typeof setTimeout>
  const next = () => {
    timer = setTimeout(async () => {
      try {
        const answer = await ask()
        if (stopped) return
        failures = 0
        if (answer !== null) return onAnswer(answer)
      } catch (error) {
        if (stopped) return
        if (++failures >= maxFailures) return onGiveUp(error)
      }
      next()
    }, every)
  }
  next()
  return () => {
    stopped = true
    clearTimeout(timer)
  }
}
