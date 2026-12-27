/**
 * Collects the edits to one thing and saves them shortly after the last one.
 * Edits to another thing, and `flush` when a view goes away, save what waits
 * at once, so no edit is lost.
 */
export class PendingSave<T> {
  private waiting: { id: string; edits: T } | null = null
  private timer: ReturnType<typeof setTimeout> | null = null
  private saving: Promise<void> | null = null

  /** `save` reports its own failures; they reach only the caller of `flush`. */
  constructor(
    private readonly delay: number,
    private readonly save: (id: string, edits: T) => Promise<void>,
    private readonly merge: (earlier: T, later: T) => T = (_, later) => later,
  ) {}

  /** What waits to be saved for `id`. */
  pending(id: string): T | null {
    return this.waiting?.id === id ? this.waiting.edits : null
  }

  add(id: string, edits: T) {
    this.hold(id, edits)
    this.timer = setTimeout(() => this.flush().catch(() => {}), this.delay)
  }

  /** Like `add`, but for what is still being typed: it waits for `flush`. */
  hold(id: string, edits: T) {
    if (this.waiting && this.waiting.id !== id) this.flush().catch(() => {})
    this.waiting = { id, edits: this.waiting ? this.merge(this.waiting.edits, edits) : edits }
    this.stopTimer()
  }

  /** Forget what waits. */
  discard() {
    this.stopTimer()
    this.waiting = null
  }

  /** Save what waits now. Done once everything is saved. */
  async flush(): Promise<void> {
    const waiting = this.waiting
    this.discard()
    if (waiting) {
      // One after the other, so that the last edit is the last to arrive.
      const earlier = this.saving
      const saving = earlier
        ? earlier.catch(() => {}).then(() => this.save(waiting.id, waiting.edits))
        : this.save(waiting.id, waiting.edits)
      this.saving = saving
      const done = () => { if (this.saving === saving) this.saving = null }
      saving.then(done, done)
    }
    await this.saving
  }

  private stopTimer() {
    if (this.timer) clearTimeout(this.timer)
    this.timer = null
  }
}

/** Whose values a form has, and what was last loaded or sent of them, as text. */
export interface FormOwner {
  id: string
  saved: string
}

/**
 * What a form with this text means for what is `shown`. Null if the form is not
 * that of what is shown: right after a switch it still has the values of what
 * was left, and saving them would overwrite what is shown now.
 */
export function formChange(owner: FormOwner | null, shown: string | null, text: string): { id: string; edited: boolean } | null {
  if (!owner || owner.id !== shown) return null
  return { id: owner.id, edited: text !== owner.saved }
}
