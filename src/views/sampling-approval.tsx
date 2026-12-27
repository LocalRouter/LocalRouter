import { SectionedText } from "@/components/shared/SectionedText"
import { PagedItems } from "@/components/shared/PagedItems"
import { useState, useEffect } from "react"
import { invoke } from "@tauri-apps/api/core"
import type { GetSamplingApprovalDetailsParams, SamplingApprovalDetails, SubmitSamplingApprovalParams } from "@/types/tauri-commands"
import { useApprovalWindow } from "@/lib/approval-window"
import { LogicalSize } from "@tauri-apps/api/dpi"
import { Button } from "@/components/ui/Button"
import { APPROVAL_TYPES } from "@/constants/approval-types"
import { ProvidersIcon } from "@/components/icons/category-icons"
import { requestEnded } from "@/utils/elicitation"

export function SamplingApproval() {
  const approvalWindow = useApprovalWindow()
  const [details, setDetails] = useState<SamplingApprovalDetails | null>(null)
  const [loading, setLoading] = useState(true)
  const [submitting, setSubmitting] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [submitError, setSubmitError] = useState<string | null>(null)
  const [buttonsReady, setButtonsReady] = useState(false)

  useEffect(() => {
    const loadDetails = async () => {
      try {
        const label = approvalWindow.label
        const requestId = label.replace("sampling-approval-", "")

        const result = await invoke<SamplingApprovalDetails>("get_sampling_approval_details", {
          requestId,
        } satisfies GetSamplingApprovalDetailsParams)
        setDetails(result)

        // Resize and show window
        await approvalWindow.setSize(new LogicalSize(400, 320))
        await approvalWindow.center()
        await approvalWindow.present()
      } catch (err) {
        console.error("Failed to load sampling approval details:", err)
        setError(typeof err === "string" ? err : "Failed to load approval details")
        await approvalWindow.present().catch(() => {})
      } finally {
        setLoading(false)
      }
    }

    loadDetails()
  }, [])

  // Delay buttons until window is focused (prevent accidental clicks)
  useEffect(() => {
    if (loading || !details || buttonsReady) return
    let timer: ReturnType<typeof setTimeout> | null = null

    const startTimer = () => {
      if (timer) clearTimeout(timer)
      timer = setTimeout(() => setButtonsReady(true), 500)
    }
    approvalWindow.isFocused().then((focused) => {
      if (focused) startTimer()
    })

    const unlistenPromise = approvalWindow.onFocusChanged(({ payload: focused }) => {
      if (focused) startTimer()
    })

    return () => {
      if (timer) clearTimeout(timer)
      unlistenPromise.then(fn => { try { fn() } catch {} }).catch(() => {})
    }
  }, [loading, details, buttonsReady])

  const handleAction = async (action: "allow" | "deny") => {
    if (!details) return
    setSubmitting(true)
    setSubmitError(null)
    try {
      await invoke("submit_sampling_approval", {
        requestId: details.request_id,
        action,
      } satisfies SubmitSamplingApprovalParams)
      await approvalWindow.close()
    } catch (err) {
      console.error("Failed to submit sampling approval:", err)
      setSubmitError(typeof err === "string" ? err : "Failed to submit response")
      setSubmitting(false)
    }
  }

  if (loading) {
    return (
      <div className="flex items-center justify-center h-full bg-background p-4">
        <div className="text-muted-foreground text-sm">Loading...</div>
      </div>
    )
  }

  if (error || !details) {
    return (
      <div className="flex flex-col h-full bg-background p-4">
        <p className="text-sm text-destructive text-center">{error || "Request not found"}</p>
        <Button className="mt-4" onClick={() => void approvalWindow.close()}>Dismiss</Button>
      </div>
    )
  }

  const disabled = !buttonsReady || submitting
  const ended = submitError !== null && requestEnded(submitError)

  return (
    <div className="flex flex-col h-full bg-background overflow-hidden">
      <div className="flex flex-col flex-1 p-4 overflow-hidden">
        {/* Header */}
        <div className="mb-3 flex-shrink-0">
          <div className="flex items-center gap-2 mb-0.5">
            <ProvidersIcon className="h-5 w-5 text-blue-500" />
            <h1 className="text-sm font-bold">{APPROVAL_TYPES.sampling.title}</h1>
          </div>
          <p className="text-xs text-muted-foreground">
            {APPROVAL_TYPES.sampling.description}
          </p>
        </div>

        {submitError && (
          <p role="alert" className="mb-2 max-h-24 flex-shrink-0 overflow-auto break-words text-xs text-destructive">
            {ended ? "This request is no longer waiting for an answer." : submitError}
          </p>
        )}

        {/* Details Grid */}
        <div className="flex-1 overflow-auto">
          <div className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1.5 text-xs">
            <span className="text-muted-foreground">Server:</span>
            <span className="font-medium truncate">{details.server_id}</span>

            <span className="text-muted-foreground">Messages:</span>
            <span>{details.message_count}</span>

            {details.max_tokens && (
              <>
                <span className="text-muted-foreground">Max tokens:</span>
                <span>{details.max_tokens}</span>
              </>
            )}
          </div>

          {details.system_prompt && (
            <div className="mt-2">
              <span className="text-[10px] font-semibold text-muted-foreground uppercase">System prompt</span>
              <SectionedText text={details.system_prompt} label="System prompt" className="mt-0.5 max-h-16 rounded bg-muted/50 p-2" />
            </div>
          )}

          {details.messages_preview.length > 0 && (
            <div className="mt-2">
              <span className="text-[10px] font-semibold text-muted-foreground uppercase">Messages</span>
              <div className="mt-0.5 space-y-1 max-h-28 overflow-auto">
                <PagedItems items={details.messages_preview} label="Messages">{(msg, i) => (
                  <div key={i} className="text-xs bg-muted/50 rounded p-1.5">
                    <span className="font-semibold text-muted-foreground">{msg.role}: </span>
                    <SectionedText text={msg.content} label="Message content" />
                  </div>
                )}</PagedItems>
              </div>
            </div>
          )}
        </div>

        {/* Action Buttons */}
        {ended ? (
          <Button className="mt-3 h-10 flex-shrink-0" onClick={() => void approvalWindow.close()}>Dismiss</Button>
        ) : (
        <div className="flex gap-2 pt-3 mt-auto flex-shrink-0">
          <Button
            variant="destructive"
            className="flex-1 h-10 font-bold"
            onClick={() => handleAction("deny")}
            disabled={disabled}
          >
            {APPROVAL_TYPES.sampling.actions.deny}
          </Button>
          <Button
            className="flex-1 h-10 bg-emerald-600 hover:bg-emerald-700 text-white font-bold"
            onClick={() => handleAction("allow")}
            disabled={disabled}
          >
            {APPROVAL_TYPES.sampling.actions.allow}
          </Button>
        </div>
        )}
      </div>
    </div>
  )
}
