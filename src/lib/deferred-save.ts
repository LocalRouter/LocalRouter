/**
 * Holds the latest change of a form until it is saved: when `flush` is called
 * (a field loses focus, the form goes away) or after a pause. Saves run one
 * after the other, so an older one never overwrites a newer one.
 */
export class DeferredSave {
  private held: (() => Promise<void>) | null = null
  private timer: ReturnType<typeof setTimeout> | null = null
  private running: Promise<void> = Promise.resolve()

  /** Replace what is held. Without `delayMs` it waits for `flush`. */
  hold(save: () => Promise<void>, delayMs?: number) {
    this.held = save
    if (this.timer !== null) clearTimeout(this.timer)
    this.timer = delayMs === undefined ? null : setTimeout(() => void this.flush(), delayMs)
  }

  /** Save what is held now. Resolves when every save has finished. */
  flush(): Promise<void> {
    if (this.timer !== null) clearTimeout(this.timer)
    this.timer = null
    const save = this.held
    this.held = null
    if (save) this.running = this.running.then(save).catch(() => {})
    return this.running
  }
}
