/**
 * Approval requests in a browser. The desktop app opens a small window for
 * each; here each is a frame of this page, which shows the same view.
 */

export type ApprovalKind = 'firewall' | 'sampling' | 'elicitation'

/** Rust: crates/lr-core/src/control/approvals.rs - ApprovalRequest struct */
export interface ApprovalRequest {
  kind: ApprovalKind
  request_id: string
  notify_only: boolean
}

/** Rust: crates/lr-core/src/control/approvals.rs - ApprovalClosed struct */
export interface ApprovalClosed {
  kind: ApprovalKind
  request_id: string
}

const PREFIX: Record<ApprovalKind, string> = {
  firewall: 'firewall-approval',
  sampling: 'sampling-approval',
  elicitation: 'elicitation-form',
}

/** The window label the views read their request from. */
export const approvalLabel = (kind: ApprovalKind, requestId: string) => `${PREFIX[kind]}-${requestId}`

const PARAMETER = 'approval'

/** The label of the approval this page is a frame for. */
export function frameLabel(): string | null {
  const label = new URLSearchParams(location.search).get(PARAMETER)
  return label && Object.values(PREFIX).some((prefix) => label.startsWith(`${prefix}-`)) ? label : null
}

/** `value` as `setSize` of a Tauri window sends it. */
function logicalSize(value: unknown): { width: number; height: number } | null {
  const json = JSON.parse(JSON.stringify(value ?? null)) as { Logical?: { width?: unknown; height?: unknown } } | null
  const size = json?.Logical
  return typeof size?.width === 'number' && typeof size.height === 'number' ? { width: size.width, height: size.height } : null
}

export class ApprovalFrames {
  private frames = new Map<string, HTMLElement>()
  private container: HTMLElement | null = null
  private readonly title = document.title

  open(request: ApprovalRequest) {
    const label = approvalLabel(request.kind, request.request_id)
    if (this.frames.has(label)) return
    const frame = document.createElement('iframe')
    frame.src = `${location.pathname}?${PARAMETER}=${encodeURIComponent(label)}`
    frame.title = request.notify_only ? 'Notice' : 'Approval required'
    frame.className = 'block w-full h-full border-0 bg-background'
    const box = document.createElement('div')
    // Hidden until its view has loaded, but laid out.
    box.className = 'invisible h-0 max-w-full overflow-hidden rounded-lg border shadow-2xl bg-background shrink-0'
    box.append(frame)
    this.frames.set(label, box)
    this.host().append(box)
    this.updateTitle()
  }

  /** Labels of the approvals on display. */
  shown(): string[] {
    return [...this.frames.keys()]
  }

  show(label: string) {
    const box = this.frames.get(label)
    if (!box) return
    box.classList.remove('invisible', 'h-0')
    if (!box.style.height) this.setSize(box, 400, 320)
  }

  resize(label: string, value: unknown) {
    const box = this.frames.get(label)
    const size = logicalSize(value)
    if (box && size) this.setSize(box, size.width, size.height)
  }

  close(label: string) {
    this.frames.get(label)?.remove()
    this.frames.delete(label)
    this.updateTitle()
  }

  private setSize(box: HTMLElement, width: number, height: number) {
    box.style.width = `${width}px`
    box.style.height = `${height}px`
  }

  private host(): HTMLElement {
    if (!this.container) {
      this.container = document.createElement('div')
      // Above dialogs. Lets clicks between the frames through.
      this.container.className =
        'fixed inset-y-0 right-0 z-[200] flex max-w-full flex-col items-end gap-3 overflow-y-auto p-4 pointer-events-none [&>*]:pointer-events-auto [&>:first-child]:mt-auto'
      document.body.append(this.container)
    }
    return this.container
  }

  private updateTitle() {
    document.title = this.frames.size > 0 ? `(${this.frames.size}) ${this.title}` : this.title
  }
}
