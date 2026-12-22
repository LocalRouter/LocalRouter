/**
 * Picking a file or folder on the server's machine.
 *
 * On the same machine the operating system's dialog does it. Otherwise that
 * dialog would show the wrong disk, so the request is handed to
 * `PathPickerDialog`, which browses the server's files.
 */

export interface PathFilter {
  name: string
  extensions: string[]
}

export interface PickPathOptions {
  /** Pick folders instead of files. */
  directory?: boolean
  multiple?: boolean
  title?: string
  filters?: PathFilter[]
  /** Where to start. */
  defaultPath?: string
}

/** The same results as `open` from @tauri-apps/plugin-dialog. */
export type PickedPath = string | string[] | null

export interface PathPickerDeps {
  isSameMachine(): Promise<boolean>
  openNative(options: PickPathOptions): Promise<PickedPath>
}

interface PendingPick {
  options: PickPathOptions
  resolve: (paths: PickedPath) => void
}

export class PathPicker {
  private pending: PendingPick | null = null
  private listeners = new Set<() => void>()

  constructor(private readonly deps: PathPickerDeps) {}

  async pick(options: PickPathOptions): Promise<PickedPath> {
    if (await this.deps.isSameMachine()) return this.deps.openNative(options)
    this.settle(null)
    return new Promise((resolve) => {
      this.pending = { options, resolve }
      this.notify()
    })
  }

  /** The request the dialog should show, or null when it should be closed. */
  getSnapshot = (): PickPathOptions | null => this.pending?.options ?? null

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener)
    return () => {
      this.listeners.delete(listener)
    }
  }

  /** Answers the open request; no paths means it was cancelled. */
  complete(paths: string[]) {
    if (!this.pending) return
    this.settle(paths.length === 0 ? null : this.pending.options.multiple ? paths : paths[0])
  }

  private settle(result: PickedPath) {
    const pending = this.pending
    if (!pending) return
    this.pending = null
    pending.resolve(result)
    this.notify()
  }

  private notify() {
    this.listeners.forEach((listener) => listener())
  }
}

/** Whether a file can be chosen under the request's filters. */
export function matchesFilters(name: string, filters: PathFilter[] | undefined): boolean {
  if (!filters?.length) return true
  const lower = name.toLowerCase()
  return filters.some((filter) =>
    filter.extensions.some((extension) => extension === '*' || lower.endsWith(`.${extension.toLowerCase().replace(/^\./, '')}`)),
  )
}
