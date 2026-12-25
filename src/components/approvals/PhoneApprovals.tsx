import { useEffect, useMemo, useState } from "react"
import { createPortal } from "react-dom"
import { invoke } from "@tauri-apps/api/core"
import { listen } from "@tauri-apps/api/event"
import { approvalLabel, type ApprovalClosed, type ApprovalKind, type ApprovalRequest } from "@/browser/approvals"
import { useBack } from "@/hooks/use-back"
import { listenSafe } from "@/hooks/useTauriListener"
import { ApprovalWindowContext, type ApprovalWindow } from "@/lib/approval-window"
import { ElicitationForm } from "@/views/elicitation-form"
import type { TakeTappedApprovalParams, TakeTappedApprovalResult } from "@/types/tauri-commands"
import { FirewallApproval } from "@/views/firewall-approval"
import { SamplingApproval } from "@/views/sampling-approval"

const VIEWS: Record<ApprovalKind, () => React.ReactNode> = {
  firewall: FirewallApproval,
  sampling: SamplingApproval,
  elicitation: ElicitationForm,
}

const labelOf = (request: ApprovalClosed) => approvalLabel(request.kind, request.request_id)

/**
 * Approvals of the phone app, which has one window: cards over its page, one
 * after the other. Rust: src-tauri/src/ui/phone/popups.rs
 */
export function PhoneApprovals() {
  const [requests, setRequests] = useState<ApprovalRequest[]>([])

  useEffect(() => {
    const add = (request: ApprovalRequest) =>
      setRequests((known) => (known.some((other) => labelOf(other) === labelOf(request)) ? known : [...known, request]))
    const listeners = [
      listenSafe<ApprovalRequest>("approval-requested", (event) => add(event.payload)),
      listenSafe<ApprovalClosed>("approval-closed", (event) => remove(labelOf(event.payload))),
    ]
    // The one whose notification was tapped comes first, also if it has ended:
    // its card then says so.
    const showTapped = () =>
      void invoke<TakeTappedApprovalResult>("take_tapped_approval", {} satisfies TakeTappedApprovalParams)
        .then((tapped) => {
          if (!tapped) return
          setRequests((known) => {
            const other = (request: ApprovalClosed) => labelOf(request) !== labelOf(tapped)
            const request = known.find((request) => !other(request)) ?? { ...tapped, notify_only: false }
            return [request, ...known.filter(other)]
          })
        })
        .catch((error) => console.error("The tapped approval is not shown:", error))
    listeners.push(listenSafe("approval-tapped", showTapped))
    showTapped()
    // Those from before this page. Answered once the server is connected.
    invoke<ApprovalRequest[]>("list_pending_approvals")
      .then((pending) => pending.forEach(add))
      .catch((error) => console.info("Pending approvals are not shown:", error))
    return () => listeners.forEach((listener) => listener.cleanup())
  }, [])

  const remove = (label: string) => setRequests((known) => known.filter((request) => labelOf(request) !== label))
  // Going back must neither answer it nor change the page behind it.
  useBack(requests.length > 0, () => {})

  const request = requests[0]
  if (!request) return null
  return createPortal(
    // Last in the page, so it covers an open dialog, which would also keep it
    // from being touched. Its own menus come after it.
    <div className="pointer-events-auto fixed inset-0 z-50 flex flex-col items-center justify-center gap-2 bg-black/60 p-3">
      <ApprovalCard key={labelOf(request)} request={request} onClose={() => remove(labelOf(request))} />
      {requests.length > 1 && <p className="text-xs text-white">{requests.length - 1} more waiting</p>}
    </div>,
    document.body,
  )
}

function ApprovalCard({ request, onClose }: { request: ApprovalRequest; onClose: () => void }) {
  const [size, setSize] = useState({ width: 400, height: 320 })
  const approvalWindow = useMemo<ApprovalWindow>(() => {
    const nothing = async () => {}
    return {
      label: labelOf(request),
      listen,
      setSize: async (value) => {
        // Views use logical sizes, which are the page's own.
        const { width, height } = value as { width: number; height: number }
        setSize({ width, height })
      },
      center: nothing,
      present: nothing,
      close: async () => onClose(),
      destroy: nothing,
      isFocused: async () => document.visibilityState === "visible",
      onFocusChanged: async (handler) => {
        const changed = () =>
          handler({ event: "tauri://focus", id: 0, payload: document.visibilityState === "visible" })
        document.addEventListener("visibilitychange", changed)
        return () => document.removeEventListener("visibilitychange", changed)
      },
      // Only its buttons close it.
      onCloseRequested: async () => () => {},
    }
    // One window per request, for as long as it is shown.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])
  const View = VIEWS[request.kind]
  return (
    <div
      role="alertdialog"
      aria-modal="true"
      aria-label={request.notify_only ? "Notice" : "Approval required"}
      className="max-h-full max-w-full overflow-hidden rounded-lg border bg-background shadow-2xl"
      style={size}
    >
      <ApprovalWindowContext.Provider value={approvalWindow}>
        <View />
      </ApprovalWindowContext.Provider>
    </div>
  )
}
