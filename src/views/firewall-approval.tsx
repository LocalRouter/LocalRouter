import { CODING_AGENT_TOOLS_ID, CODING_AGENT_TOOLS_NAME } from "@/constants/coding-agents"
import { LOCALROUTER_MCP_ID, LOCALROUTER_MCP_NAME } from "@/constants/localrouter-mcp"
import { SectionedText } from "@/components/shared/SectionedText"
import { PagedItems } from "@/components/shared/PagedItems"
import { useState, useEffect, useRef } from "react"
import { invoke } from "@tauri-apps/api/core"
import { useApprovalWindow } from "@/lib/approval-window"
import { LogicalSize } from "@tauri-apps/api/dpi"
import { Button } from "@/components/ui/Button"
import {
  FirewallApprovalCard,
  FirewallApprovalHeader,
  type ApprovalAction,
  type MarketplaceListingInfo,
} from "@/components/shared/FirewallApprovalCard"
import { PasswordUnlockCard, PasswordWriteCard } from "@/components/shared/PasswordApprovalCards"
import { NextStep } from "@/views/password-managers/NextStep"
import {
  CODING_AGENTS_SERVER,
  MARKETPLACE_SERVER,
  argumentsHeight,
  getRequestType,
  isToolRequest,
} from "@/utils/approval-request"
import {
  argumentFields,
  editedRequest,
  fieldsToArguments,
  isJsonObject,
  messageFields,
  normalizeJson,
  requestEdits,
  requestParams,
  type ArgumentField,
  type MessageField,
} from "@/utils/firewall-edit"
import type { HealthCacheState, DecodedSecretJwt, DecodeSecretScanJwtParams, ModelInfo, ClientInfo, ModelPermissions, SafetyVerdict, CategoryActionRequired, McpServerListing, SkillListing, SecretFindingSummary, RedactSecretPermanentlyParams, PushEventApprovalDetails, RequestPreview, PendingPushApproval, ListPendingPushApprovalsParams, SubmitPushApprovalParams, McpItem, PasswordUnlockDetails, PasswordWriteDetails, UnlockPasswordManagerParams, ContinuePasswordManagerUnlockParams, PasswordManagerForm, PasswordManagerSignInStep } from "@/types/tauri-commands"

interface ApprovalDetails {
  request_id: string
  client_id: string
  client_name: string
  tool_name: string
  server_name: string
  /** What to call the server, where its id does not say. */
  server_label?: string | null
  /** May be cut. `full_arguments` are complete. */
  arguments_preview: string
  full_arguments?: string | null
  timeout_seconds: number
  created_at_secs_ago: number
  is_model_request?: boolean
  is_guardrail_request?: boolean
  is_free_tier_fallback?: boolean
  is_auto_router_request?: boolean
  is_mcp_via_llm_request?: boolean
  is_secret_scan_request?: boolean
  is_notify_only?: boolean
  guardrail_details?: {
    verdicts: SafetyVerdict[]
    actions_required: CategoryActionRequired[]
    total_duration_ms: number
    scan_direction: "request" | "response"
    flagged_text: string
  }
  secret_scan_details?: {
    findings: SecretFindingSummary[]
    scan_duration_ms: number
    request_json: string | null
    llm_source: string | null
  }
  is_push_event_request?: boolean
  push_event_details?: PushEventApprovalDetails | null
  request_preview?: RequestPreview | null
  mcp_item?: McpItem | null
  password_unlock?: PasswordUnlockDetails | null
  password_write?: PasswordWriteDetails | null
}

/** Window size for a Push Relay popup: room for the payload view. */
function pushPopupSize(details: PushEventApprovalDetails): LogicalSize {
  if (details.kind === "webhook_url") return new LogicalSize(440, 300)
  let lines = 1
  try {
    lines = (JSON.stringify(details.data, null, 2) ?? "").split("\n").length
  } catch { /* keep one line */ }
  const queued = details.pending_of_type > 1 || details.pending_for_client > 1 ? 20 : 0
  return new LogicalSize(460, Math.min(600, 330 + queued + Math.min(lines, 14) * 16))
}

/** Everything a tool is called with, if the server sent it. */
function shownArguments(details: ApprovalDetails): string {
  return isToolRequest(getRequestType(details))
    ? details.full_arguments ?? details.arguments_preview
    : details.arguments_preview
}

/** Window size for what the approval shows; null for the size it opens with. */
function popupSize(details: ApprovalDetails): LogicalSize | null {
  const type = getRequestType(details)
  if (details.server_name === CODING_AGENT_TOOLS_ID) return new LogicalSize(500, 460)
  if (type === "push_event" && details.push_event_details) return pushPopupSize(details.push_event_details)
  if (details.password_unlock) {
    const { app, password, note, server } = details.password_unlock
    return new LogicalSize(420, 220 + (note ? 56 : 0) + (password ? 48 : 0) + (app ? 48 : 0) + (server ? 20 : 0))
  }
  if (type === "password_write") return new LogicalSize(440, 340)
  if (type === "marketplace") return new LogicalSize(440, 380)
  if (type === "free_tier_fallback") return new LogicalSize(400, 280)
  if (type === "guardrail") {
    const verdictCount = details.guardrail_details?.verdicts?.length || 0
    const hasFlaggedText = !!details.guardrail_details?.flagged_text
    return new LogicalSize(440, Math.min(580, 320 + verdictCount * 60 + (hasFlaggedText ? 80 : 0)))
  }
  if (type === "secret_scan") return new LogicalSize(440, 560)
  if (isToolRequest(type)) {
    const height = 200 + argumentsHeight(shownArguments(details))
    if (height > DEFAULT_POPUP_SIZE.height) return new LogicalSize(460, Math.min(600, height))
  }
  return null
}

const DEFAULT_POPUP_SIZE = new LogicalSize(400, 320)

// Model param field definitions
interface ModelParamField {
  key: string
  label: string
  type: "text" | "number"
  min?: number
  max?: number
  step?: number
}

// Resolve effective permission for a model given client's model permissions
function resolveModelPermission(
  perms: ModelPermissions,
  provider: string,
  modelId: string
): string {
  return perms.models?.[`${provider}__${modelId}`] ?? perms.providers?.[provider] ?? perms.global
}

const MODEL_PARAM_FIELDS: ModelParamField[] = [
  { key: "temperature", label: "Temperature", type: "number", min: 0, max: 2, step: 0.1 },
  { key: "max_tokens", label: "Max Tokens", type: "number", min: 1, step: 1 },
  { key: "max_completion_tokens", label: "Max Completion Tokens", type: "number", min: 1, step: 1 },
  { key: "top_p", label: "Top P", type: "number", min: 0, max: 1, step: 0.1 },
  { key: "frequency_penalty", label: "Frequency Penalty", type: "number", min: -2, max: 2, step: 0.1 },
  { key: "presence_penalty", label: "Presence Penalty", type: "number", min: -2, max: 2, step: 0.1 },
  { key: "seed", label: "Seed", type: "number", step: 1 },
]

type EditorTab = "params" | "messages" | "raw"

export function FirewallApproval() {
  const approvalWindow = useApprovalWindow()
  const [details, setDetails] = useState<ApprovalDetails | null>(null)
  const [loading, setLoading] = useState(true)
  const [submitting, setSubmitting] = useState(false)
  const submittingRef = useRef(false)
  const [inactive, setInactive] = useState(false)
  /** What unlocking asks for after the password, such as a code. */
  const [unlockStep, setUnlockStep] = useState<PasswordManagerForm | null>(null)
  const [decisionAccepted, setDecisionAccepted] = useState(false)
  const inactiveRef = useRef(false)
  const [error, setError] = useState<string | null>(null)
  const [buttonsReady, setButtonsReady] = useState(false)

  // Edit mode state
  const [editMode, setEditMode] = useState(false)
  const [fullArguments, setFullArguments] = useState<string | null>(null)
  const [editedJson, setEditedJson] = useState<string>("")
  const [jsonValid, setJsonValid] = useState(true)
  const [editorTab, setEditorTab] = useState<EditorTab>("params")
  // Key-value pairs for kv editor mode (tool/skill)
  const [kvPairs, setKvPairs] = useState<ArgumentField[]>([])
  // The request that the params and messages of the model/auto-router editor belong to
  const [requestBase, setRequestBase] = useState<Record<string, unknown>>({})
  // Model params for model/auto-router editor
  const [modelParams, setModelParams] = useState<Record<string, string>>({})
  // Available models for dropdown (filtered by client permissions)
  const [allowedModels, setAllowedModels] = useState<ModelInfo[]>([])
  // Candidate models for auto-router
  const [candidateModels, setCandidateModels] = useState<string[]>([])
  // Messages editor
  const [editedMessages, setEditedMessages] = useState<MessageField[]>([])
  // Marketplace listing details
  const [marketplaceListing, setMarketplaceListing] = useState<MarketplaceListingInfo | null>(null)
  // Name of the MCP server; the details have its id
  const [mcpServerName, setMcpServerName] = useState<string | null>(null)
  // When a held push event arrived (from the relay's queue)
  const [pushReceivedAt, setPushReceivedAt] = useState<string | null>(null)

  const markInactive = () => {
    inactiveRef.current = true
    setInactive(true)
    setError(null)
    setEditMode(false)
    setSubmitting(false)
  }

  useEffect(() => {
    let disposed = false
    let unlisten: (() => void) | undefined
    const loadDetails = async () => {
      try {
        const label = approvalWindow.label
        const requestId = label.replace("firewall-approval-", "")

        // Subscribe before loading to cover a session ending during the load.
        // Every window hears about every request; null means it is ours.
        const stop = await approvalWindow.listen<string | null>("firewall-approval-ended", (event) => {
          if (event.payload != null && event.payload !== requestId) return
          if (!submittingRef.current) markInactive()
        })
        if (disposed) { stop(); return }
        unlisten = stop
        const result = await invoke<ApprovalDetails | null>("get_firewall_approval_details", {
          requestId,
        })
        if (disposed) return
        setDetails(result)
        if (!result) {
          markInactive()
          await approvalWindow.present()
          return
        }

        // What the marketplace says about the package to install
        if (result.server_name === MARKETPLACE_SERVER) {
          try {
            const args = JSON.parse(shownArguments(result) || "{}")
            const name = args.name as string | undefined
            const installType = args.type as string | undefined
            // Sources can have packages of the same name.
            const isPackage = (l: { name: string; source_id: string }) => l.name === name && l.source_id === args.source
            if (name && installType === "mcp") {
              const listings = await invoke<McpServerListing[]>("marketplace_search_mcp_servers", { query: name })
              const listing = listings.find(isPackage)
              if (listing) {
                const packaged = listing.packages.find((p) => p.command)
                setMarketplaceListing({
                  name: listing.name,
                  description: listing.description,
                  runs: packaged ? [packaged.command, ...packaged.args].join(" ") : listing.remotes[0]?.url,
                  homepage: listing.homepage,
                  vendor: listing.vendor,
                  install_type: "mcp_server",
                })
              }
            } else if (name && installType === "skill") {
              const listings = await invoke<SkillListing[]>("marketplace_search_skills", { query: name })
              const listing = listings.find(isPackage)
              if (listing) {
                setMarketplaceListing({
                  name: listing.name,
                  description: listing.description,
                  author: listing.author,
                  source_label: listing.source_label,
                  source_repo: listing.source_repo,
                  install_type: "skill",
                })
              }
            }
          } catch (err) {
            console.error("Failed to fetch marketplace listing:", err)
          }
        }

        if (isToolRequest(getRequestType(result)) && !result.server_label && !result.server_name.startsWith("_")) {
          const health = await invoke<HealthCacheState | null>("get_health_cache").catch(() => null)
          setMcpServerName(health?.mcp_servers?.[result.server_name]?.name ?? null)
        }

        // Push Relay: when the held event arrived
        const push = result.is_push_event_request ? result.push_event_details : null
        if (push && push.kind === "event") {
          try {
            const held = await invoke<PendingPushApproval[]>("list_pending_push_approvals", {
              clientId: result.client_id,
            } satisfies ListPendingPushApprovalsParams)
            setPushReceivedAt(held.find((h) => h.request_id === push.hold_id)?.received_at ?? null)
          } catch (err) {
            console.error("Failed to load the held event:", err)
          }
        }

        // Resize window based on content type, then show
        const size = popupSize(result)
        if (size) {
          await approvalWindow.setSize(size)
          await approvalWindow.center()
        }
        await approvalWindow.present()
      } catch (err) {
        console.error("Failed to load approval details:", err)
        setError(typeof err === "string" ? err : "Failed to load approval details")
        // Loading errors must remain visible rather than silently losing an alert.
        await approvalWindow.present().catch(() => {})
      } finally {
        if (!disposed) setLoading(false)
      }
    }

    loadDetails()
    return () => { disposed = true; unlisten?.() }
  }, [])

  // Notifications and Secret Scan approvals release their backend session
  // when dismissed through the title bar. Secret Scan cancellation proceeds
  // with best-effort redaction rather than becoming an implicit denial.
  // Hold the close until the dismiss lands (a fire-and-forget invoke can be
  // dropped mid-teardown), then destroy — which skips this handler.
  useEffect(() => {
    if (!(details?.is_notify_only || details?.is_secret_scan_request) || inactive) return
    const unlistenPromise = approvalWindow.onCloseRequested(async (event) => {
      if (submittingRef.current) return // Dismiss button already cleaned up
      event.preventDefault()
      submittingRef.current = true
      try {
        await invoke("dismiss_firewall_notification", { requestId: details.request_id })
      } catch {
        // session already gone — nothing to clean up
      }
      try {
        await approvalWindow.destroy()
      } catch {
        approvalWindow.close().catch(() => {}) // re-entry guarded by submittingRef
      }
    })
    return () => {
      unlistenPromise.then(fn => { try { fn() } catch {} }).catch(() => {})
    }
  }, [details, inactive])

  // Closing a waiting request's window only hides it, so that the tray can
  // bring it back. Once the request ended there is nothing to come back to:
  // with a listener that does not object, Tauri destroys the window.
  useEffect(() => {
    if (!inactive) return
    const unlistenPromise = approvalWindow.onCloseRequested(() => {})
    return () => {
      unlistenPromise.then(fn => { try { fn() } catch {} }).catch(() => {})
    }
  }, [inactive])

  // Start button delay when the window gains focus (not on mount)
  // This prevents accidental clicks when popups appear suddenly.
  // Also handles the case where the window spawns already focused.
  useEffect(() => {
    if (loading || !details || buttonsReady) return
    let timer: ReturnType<typeof setTimeout> | null = null

    const startTimer = () => {
      if (timer) clearTimeout(timer)
      timer = setTimeout(() => setButtonsReady(true), 500)
    }

    // Check if already focused (window spawned with focus)
    approvalWindow.isFocused().then((focused) => {
      if (focused) startTimer()
    })

    // Also listen for future focus changes
    const unlistenPromise = approvalWindow.onFocusChanged(({ payload: focused }) => {
      if (focused) startTimer()
    })

    return () => {
      if (timer) clearTimeout(timer)
      unlistenPromise.then(fn => { try { fn() } catch {} }).catch(() => {})
    }
  }, [loading, details, buttonsReady])

  /** Resize the window based on the active editor tab */
  const resizeForTab = async (tab: EditorTab) => {
    if (tab === "params") {
      await approvalWindow.setSize(new LogicalSize(500, 520))
    } else {
      // Messages and Raw JSON need more space
      await approvalWindow.setSize(new LogicalSize(560, 600))
    }
    await approvalWindow.center()
  }

  /** Extract the request object from full arguments (handles auto-router nesting) */
  const getRequestFromArgs = (obj: Record<string, unknown>, isAutoRouter: boolean): Record<string, unknown> => {
    if (isAutoRouter && typeof obj.request === "object" && obj.request !== null) {
      return obj.request as Record<string, unknown>
    }
    return obj
  }

  const enterEditMode = async () => {
    if (!details) return
    try {
      const args = await invoke<string | null>("get_firewall_full_arguments", {
        requestId: details.request_id,
      })
      const jsonStr = args || "{}"
      setFullArguments(jsonStr)
      setJsonValid(true)
      setEditMode(true)

      const isModelLike = details.is_model_request || details.is_auto_router_request

      try {
        const obj = JSON.parse(jsonStr)
        if (isModelLike) {
          // For model/auto-router: extract request object and initialize params + messages
          const reqObj = getRequestFromArgs(obj, !!details.is_auto_router_request)
          loadRequest(reqObj)

          // For auto-router: extract candidate models
          if (details.is_auto_router_request && Array.isArray(obj.candidate_models)) {
            setCandidateModels(obj.candidate_models as string[])
          }

          // Set raw JSON to the request portion only
          setEditedJson(JSON.stringify(reqObj, null, 2))
        } else {
          setKvPairs(argumentFields(obj) ?? [])
          setEditedJson(jsonStr)
        }
      } catch {
        setKvPairs([])
        setEditedJson(jsonStr)
      }

      // Fetch allowed models for model/auto-router
      if (isModelLike) {
        try {
          const [allModels, clients] = await Promise.all([
            invoke<ModelInfo[]>("list_all_models"),
            invoke<ClientInfo[]>("list_clients"),
          ])
          const clientInfo = clients.find((c) => c.id === details.client_id || c.client_id === details.client_id)
          if (!clientInfo) throw new Error(`Client ${details.client_id} not found`)
          const filtered = allModels.filter((m) => {
            const perm = resolveModelPermission(clientInfo.model_permissions, m.provider, m.id)
            return perm === "allow" || perm === "ask"
          })
          setAllowedModels(filtered)
        } catch (err) {
          console.error("Failed to fetch models for dropdown:", err)
          setAllowedModels([])
        }
      }

      // Reset tab to params and resize. Arguments that are not an object have
      // no fields to edit, so they open as JSON.
      let startTab: EditorTab = "params"
      if (!isModelLike) {
        try {
          if (!isJsonObject(JSON.parse(jsonStr))) startTab = "raw"
        } catch {
          startTab = "raw"
        }
      }
      setEditorTab(startTab)
      await resizeForTab(startTab)
    } catch (err) {
      console.error("Failed to enter edit mode:", err)
    }
  }

  const exitEditMode = async () => {
    setEditMode(false)
    setFullArguments(null)
    setEditedJson("")
    setKvPairs([])
    setRequestBase({})
    setModelParams({})
    setAllowedModels([])
    setCandidateModels([])
    setEditedMessages([])
    setEditorTab("params")
    await approvalWindow.setSize((details && popupSize(details)) ?? DEFAULT_POPUP_SIZE)
    await approvalWindow.center()
  }

  /** Take over the request into the params and messages editors */
  const loadRequest = (request: Record<string, unknown>) => {
    setRequestBase(request)
    setModelParams(requestParams(request))
    setEditedMessages(messageFields(request))
  }

  // Sync kv pairs to JSON string
  const syncKvToJson = (pairs: ArgumentField[]) => {
    setEditedJson(JSON.stringify(fieldsToArguments(pairs), null, 2))
    setJsonValid(true)
  }

  // Sync JSON string to kv pairs. False if there are no fields for it.
  const syncJsonToKv = (json: string): boolean => {
    try {
      const fields = argumentFields(JSON.parse(json))
      if (fields) setKvPairs(fields)
      return fields !== null
    } catch {
      setJsonValid(false)
      return false
    }
  }

  /** What to send for the edits; undefined if there are none */
  const editedArguments = (): string | undefined => {
    if (!details) return undefined
    if (!details.is_model_request && !details.is_auto_router_request) {
      return normalizeJson(editedJson) === normalizeJson(fullArguments) ? undefined : editedJson
    }
    const isAutoRouter = !!details.is_auto_router_request
    const original = getRequestFromArgs(JSON.parse(fullArguments ?? "{}"), isAutoRouter)
    const edited: unknown = editorTab === "raw"
      ? JSON.parse(editedJson)
      : editedRequest(requestBase, modelParams, editedMessages)
    if (!isJsonObject(edited)) throw "The request must be a JSON object"
    const edits = requestEdits(original, edited)
    if (!edits) return undefined
    return JSON.stringify(isAutoRouter ? { request: edits } : edits)
  }

  const handleDismiss = async () => {
    if (submittingRef.current) return
    submittingRef.current = true
    setSubmitting(true)
    setError(null)
    try {
      if (!inactiveRef.current && details) await invoke("dismiss_firewall_notification", { requestId: details.request_id })
    } catch (err) {
      console.error("Failed to dismiss notification:", err)
    }
    try {
      await approvalWindow.close()
      await approvalWindow.destroy()
    } catch {
      // Keep Dismiss usable if the window manager rejects closure again.
      submittingRef.current = false
      setSubmitting(false)
      setError("Could not close this window. Try Dismiss again.")
    }
  }

  /** Fetch one finding's plaintext on demand (reveal button in the card). */
  const handleReveal = async (findingIndex: number): Promise<string | null> => {
    if (!details || inactiveRef.current) return null
    try {
      return await invoke<string>("reveal_secret_scan_match", {
        requestId: details.request_id,
        findingIndex,
      })
    } catch {
      // Session answered, dismissed, or expired — the secret is gone with it
      return null
    }
  }

  const handleDecodeJwt = async (findingIndex: number): Promise<DecodedSecretJwt | null> => {
    if (!details || inactiveRef.current) return null
    return invoke<DecodedSecretJwt>("decode_secret_scan_jwt", { requestId: details.request_id, findingIndex } satisfies DecodeSecretScanJwtParams)
  }

  /** Permanently stop flagging one finding's value for this client. */
  const handleIgnorePermanently = async (findingIndex: number): Promise<void> => {
    if (!details || inactiveRef.current) throw new Error("This secret is no longer available")
    await invoke("ignore_secret_permanently", {
      requestId: details.request_id,
      findingIndex,
    })
  }

  const handleRedactPermanently = async (findingIndex: number): Promise<void> => {
    if (!details) throw new Error("Approval is no longer available")
    await invoke<void>("redact_secret_permanently", {
      requestId: details.request_id,
      findingIndex,
    } satisfies RedactSecretPermanentlyParams)
  }

  const handleAction = async (action: ApprovalAction) => {
    // Guard with ref to prevent double-invocation from Radix dropdown click-through.
    // When a dropdown item is clicked, the portal is removed on pointerup, causing
    // the browser click event to fall through to the button underneath. React state
    // (setSubmitting) is batched and won't block the second call, but a ref is synchronous.
    if (!details || inactiveRef.current || submittingRef.current) return
    submittingRef.current = true
    setSubmitting(true)
    setError(null)
    try {
      const params: Record<string, unknown> = {
        requestId: details.request_id,
        action,
      }

      // In edit mode, send edited data
      if (editMode && action.startsWith("allow")) {
        const edits = editedArguments()
        if (edits !== undefined) params.editedArguments = edits
      }

      await invoke("submit_firewall_approval", params)
      setDecisionAccepted(true)
    } catch (err) {
      console.error("Failed to submit approval:", err)
      setError(typeof err === "string" ? err : "Failed to submit response")
      submittingRef.current = false
      setSubmitting(false)
      // A session can end between rendering the buttons and submitting. Preserve
      // the alert as information; do not infer that the request was forwarded.
      try {
        const pending = await invoke<ApprovalDetails | null>("get_firewall_approval_details", { requestId: details.request_id })
        if (!pending) markInactive()
      } catch { /* Keep the original error when session status cannot be checked. */ }
      return
    }
    // Submission has consumed the session. A window teardown failure must
    // never re-enable actions against that already-resolved request.
    try {
      await approvalWindow.close()
      await approvalWindow.destroy()
    } catch {
      // If teardown failed, retain an informational alert that can be dismissed.
      submittingRef.current = false
      markInactive()
    }
  }

  /** Unlocking ends this request, and every other one that waits for it. */
  const handleUnlock = async (password: string | null) => {
    const vault = details?.password_unlock
    if (!vault || inactiveRef.current || submittingRef.current) return
    submittingRef.current = true
    setSubmitting(true)
    setError(null)
    try {
      const next = await invoke<PasswordManagerSignInStep | null>("unlock_password_manager", { id: vault.id, password } satisfies UnlockPasswordManagerParams)
      // Older servers answer nothing.
      if (next?.step === "form") {
        setUnlockStep(next)
        submittingRef.current = false
        setSubmitting(false)
        approvalWindow.setSize(new LogicalSize(440, 400)).catch(() => {})
        return
      }
    } catch (err) {
      setError(typeof err === "string" ? err : "It could not be unlocked")
      submittingRef.current = false
      setSubmitting(false)
      return
    }
    await closeUnlocked()
  }

  const closeUnlocked = async () => {
    setDecisionAccepted(true)
    try {
      await approvalWindow.close()
      await approvalWindow.destroy()
    } catch {
      submittingRef.current = false
      markInactive()
    }
  }

  /** "Allow all pending of this type": the relay decides every held event of
   *  the type for this client, this popup's own included. */
  const handleAllowAllPending = async () => {
    const push = details?.push_event_details
    if (!details || !push || inactiveRef.current || submittingRef.current) return
    submittingRef.current = true
    setSubmitting(true)
    setError(null)
    try {
      const decided = await invoke<number>("submit_push_approval", {
        requestId: push.hold_id,
        action: "allow_all_pending_of_type",
      } satisfies SubmitPushApprovalParams)
      // A sample popup has no held event behind it; answer the popup itself.
      if (decided === 0) {
        await invoke("submit_firewall_approval", { requestId: details.request_id, action: "allow_once" })
      }
      setDecisionAccepted(true)
    } catch (err) {
      console.error("Failed to allow pending events:", err)
      setError(typeof err === "string" ? err : "Failed to submit response")
      submittingRef.current = false
      setSubmitting(false)
      try {
        const pending = await invoke<ApprovalDetails | null>("get_firewall_approval_details", { requestId: details.request_id })
        if (!pending) markInactive()
      } catch { /* keep the original error */ }
      return
    }
    try {
      await approvalWindow.close()
      await approvalWindow.destroy()
    } catch {
      submittingRef.current = false
      markInactive()
    }
  }

  if (loading) {
    return (
      <div className="flex items-center justify-center h-full bg-background p-4">
        <div className="text-muted-foreground text-sm">Loading...</div>
      </div>
    )
  }

  if (!details) {
    return (
      <div className="flex flex-col h-full bg-background p-4">
        <p role="status" className="text-sm text-muted-foreground">{inactive
          ? "This approval is no longer active. This window can no longer block or change the request. The request's final outcome is unknown here."
          : error || "Approval details unavailable"}</p>
        <Button className="mt-4" onClick={handleDismiss}>Dismiss</Button>
      </div>
    )
  }

  const requestType = getRequestType(details)
  const isModelLike = requestType === "model" || requestType === "auto_router"

  // Tab style helper
  const tabClass = (tab: EditorTab) =>
    `text-xs px-2 py-1 rounded ${editorTab === tab ? "bg-primary text-primary-foreground" : "bg-muted text-muted-foreground"}`

  // Render the model + params editor (used by model and auto-router)
  const renderParamsEditor = () => (
    <div className="flex flex-col gap-2 overflow-auto flex-1">
      {requestType === "model" && (
        <div className="text-xs text-muted-foreground mb-1">
          Provider: <span className="font-medium text-foreground">{details.server_name}</span>
        </div>
      )}
      {/* Model dropdown */}
      <div className="grid grid-cols-[120px_1fr] gap-2 items-center">
        <label className="text-xs text-muted-foreground">Model:</label>
        <select
          className="h-7 px-2 text-xs rounded border border-border bg-background text-foreground font-mono focus:outline-none focus:ring-1 focus:ring-ring"
          value={modelParams.model ?? ""}
          onChange={(e) => setModelParams((prev) => ({ ...prev, model: e.target.value }))}
        >
          {/* For auto-router: option to keep auto */}
          {requestType === "auto_router" && (
            <option value="localrouter/auto">Auto (let router decide)</option>
          )}
          {/* Candidate models for auto-router */}
          {candidateModels.length > 0 && (
            <optgroup label="Router Candidates">
              {candidateModels.map((m) => (
                <option key={`candidate-${m}`} value={m.split("/").slice(1).join("/") || m}>
                  {m}
                </option>
              ))}
            </optgroup>
          )}
          {/* All allowed models */}
          <optgroup label={candidateModels.length > 0 ? "All Available" : "Models"}>
            {/* Include current value even if not in the list */}
            {modelParams.model &&
              modelParams.model !== "localrouter/auto" &&
              !allowedModels.some((m) => m.id === modelParams.model) &&
              !candidateModels.some((c) => c.endsWith(`/${modelParams.model}`)) && (
                <option value={modelParams.model}>{modelParams.model}</option>
              )}
            {allowedModels.map((m) => (
              <option key={`${m.provider}__${m.id}`} value={m.id}>
                {m.id}
              </option>
            ))}
          </optgroup>
          {allowedModels.length === 0 && !modelParams.model && (
            <option value="" disabled>Loading models...</option>
          )}
        </select>
      </div>
      {/* Other param fields */}
      {MODEL_PARAM_FIELDS.filter((f) => f.key !== "model").map((field) => (
        <div key={field.key} className="grid grid-cols-[120px_1fr] gap-2 items-center">
          <label className="text-xs text-muted-foreground">{field.label}:</label>
          <input
            type="number"
            className="h-7 px-2 text-xs rounded border border-border bg-background text-foreground placeholder:text-muted-foreground font-mono focus:outline-none focus:ring-1 focus:ring-ring"
            value={modelParams[field.key] ?? ""}
            onChange={(e) => setModelParams((prev) => ({ ...prev, [field.key]: e.target.value }))}
            placeholder="not set"
            min={field.min}
            max={field.max}
            step={field.step}
          />
        </div>
      ))}
    </div>
  )

  // Render messages editor
  const renderMessagesEditor = () => (
    <div className="flex flex-col flex-1 overflow-hidden">
      <div className="flex items-center justify-between mb-2 flex-shrink-0">
        <span className="text-xs text-muted-foreground">
          {editedMessages.length} message{editedMessages.length !== 1 ? "s" : ""}
        </span>
        <button
          className="text-xs px-2 py-1 rounded bg-muted text-muted-foreground hover:bg-muted/80"
          onClick={() => setEditedMessages((prev) => [...prev, { role: "user", content: "", original: null }])}
        >
          + Add
        </button>
      </div>
      <div className="flex flex-col gap-2 overflow-auto flex-1">
        <PagedItems items={editedMessages} label="Messages">{(msg, idx) => (
          <div key={idx} className="flex flex-col gap-1 bg-muted/30 rounded p-2">
            <div className="flex items-center gap-2">
              <select
                className="h-6 px-1 text-xs rounded border border-border bg-background text-foreground focus:outline-none focus:ring-1 focus:ring-ring"
                value={msg.role}
                onChange={(e) => {
                  const updated = [...editedMessages]
                  updated[idx] = { ...msg, role: e.target.value }
                  setEditedMessages(updated)
                }}
              >
                <option value="system">system</option>
                <option value="user">user</option>
                <option value="assistant">assistant</option>
                <option value="tool">tool</option>
              </select>
              <button
                className="ml-auto text-[10px] text-destructive hover:text-destructive/80"
                onClick={() => setEditedMessages((prev) => prev.filter((_, i) => i !== idx))}
              >
                Remove
              </button>
            </div>
            <SectionedText label={`Message ${idx + 1}`}
              className="min-h-[48px] px-2 py-1 text-xs rounded border border-border bg-background text-foreground font-mono resize-y focus:outline-none focus:ring-1 focus:ring-ring"
              text={msg.content}
              onChange={(value) => {
                const updated = [...editedMessages]
                updated[idx] = { ...msg, content: value }
                setEditedMessages(updated)
              }}
            />
          </div>
        )}</PagedItems>
        {editedMessages.length === 0 && (
          <div className="text-xs text-muted-foreground italic">No messages</div>
        )}
      </div>
    </div>
  )

  // Render raw JSON editor
  const renderRawJsonEditor = () => (
    <div className="flex flex-col flex-1 overflow-hidden">
      <SectionedText label="Raw JSON"
        className={`flex-1 px-2 py-1 text-xs rounded border font-mono resize-none bg-background text-foreground focus:outline-none focus:ring-1 focus:ring-ring ${
          jsonValid ? "border-border" : "border-destructive"
        }`}
        text={editedJson}
        onChange={(value) => {
          setEditedJson(value)
          try {
            JSON.parse(value)
            setJsonValid(true)
          } catch {
            setJsonValid(false)
          }
        }}
      />
    </div>
  )

  // Render edit mode view for tool/skill (kv + raw toggle — unchanged from original)
  const renderToolEditor = () => (
    <div className="flex flex-col flex-1 overflow-hidden">
      {/* Editor mode tabs */}
      <div className="flex gap-1 mb-2 flex-shrink-0">
        <button
          className={`text-xs px-2 py-1 rounded ${editorTab === "params" ? "bg-primary text-primary-foreground" : "bg-muted text-muted-foreground"}`}
          onClick={() => {
            if (editorTab === "raw" && !syncJsonToKv(editedJson)) return
            setEditorTab("params")
          }}
        >
          Fields
        </button>
        <button
          className={`text-xs px-2 py-1 rounded ${editorTab === "raw" ? "bg-primary text-primary-foreground" : "bg-muted text-muted-foreground"}`}
          onClick={() => {
            if (editorTab === "params") syncKvToJson(kvPairs)
            setEditorTab("raw")
          }}
        >
          JSON
        </button>
      </div>

      {editorTab === "params" ? (
        <div className="flex flex-col gap-1.5 overflow-auto flex-1">
          <PagedItems items={kvPairs} label="Arguments">{({ key, value, original }, idx) => (
            <div key={key} className="grid grid-cols-[100px_1fr] gap-2 items-start">
              <label className="text-xs text-muted-foreground pt-1 truncate" title={key}>
                {key}:
              </label>
              <SectionedText label={key}
                className="min-h-[28px] px-2 py-1 text-xs rounded border border-border bg-background text-foreground font-mono resize-y focus:outline-none focus:ring-1 focus:ring-ring"
                text={value}
                onChange={(nextValue) => {
                  const newPairs = [...kvPairs]
                  newPairs[idx] = { key, value: nextValue, original }
                  setKvPairs(newPairs)
                  syncKvToJson(newPairs)
                }}
              />
            </div>
          )}</PagedItems>
          {kvPairs.length === 0 && (
            <div className="text-xs text-muted-foreground italic">No arguments</div>
          )}
        </div>
      ) : (
        renderRawJsonEditor()
      )}
    </div>
  )

  /** Sync model params + messages into the raw JSON editor when switching to raw tab */
  const syncModelStateToJson = () => {
    const obj = editedRequest(requestBase, modelParams, editedMessages)
    setEditedJson(JSON.stringify(obj, null, 2))
    setJsonValid(true)
  }

  /** Sync raw JSON back to model params + messages when switching away from raw
   *  tab. False if it is not a request. */
  const syncJsonToModelState = (): boolean => {
    try {
      const obj: unknown = JSON.parse(editedJson)
      if (isJsonObject(obj)) {
        loadRequest(obj)
        return true
      }
    } catch { /* not JSON */ }
    setJsonValid(false)
    return false
  }

  // Render the three-tab editor for model/auto-router
  const renderModelLikeEditor = () => (
    <div className="flex flex-col flex-1 overflow-hidden">
      {details.is_mcp_via_llm_request && (
        <div className="text-[11px] text-blue-400 bg-blue-500/10 px-2 py-1 rounded mb-2 flex-shrink-0">
          MCP via LLM — request includes server-injected tools
        </div>
      )}
      {/* Tab bar */}
      <div className="flex gap-1 mb-2 flex-shrink-0">
        <button
          className={tabClass("params")}
          onClick={async () => {
            if (editorTab === "raw" && !syncJsonToModelState()) return
            setEditorTab("params")
            await resizeForTab("params")
          }}
        >
          Model + Params
        </button>
        <button
          className={tabClass("messages")}
          onClick={async () => {
            if (editorTab === "raw" && !syncJsonToModelState()) return
            setEditorTab("messages")
            await resizeForTab("messages")
          }}
        >
          Messages ({editedMessages.length})
        </button>
        <button
          className={tabClass("raw")}
          onClick={async () => {
            if (editorTab !== "raw") syncModelStateToJson()
            setEditorTab("raw")
            await resizeForTab("raw")
          }}
        >
          JSON
        </button>
      </div>

      {editorTab === "params" && renderParamsEditor()}
      {editorTab === "messages" && renderMessagesEditor()}
      {editorTab === "raw" && renderRawJsonEditor()}
    </div>
  )

  // Normal mode: use the shared card component
  const submissionError = error && (
    <p role="alert" className="text-xs text-destructive px-4 pt-3 flex-shrink-0">{error}</p>
  )
  const localrouterApproval = details.server_name === LOCALROUTER_MCP_ID
  const codingAgentTool = details.server_name === CODING_AGENT_TOOLS_ID
  const serverLabel = localrouterApproval ? LOCALROUTER_MCP_NAME
    : codingAgentTool ? CODING_AGENT_TOOLS_NAME
    : details.server_name === CODING_AGENTS_SERVER ? "Coding Agents"
    : details.server_label ?? mcpServerName

  if (details.password_unlock || details.password_write) {
    const common = {
      className: "flex flex-col flex-1 p-4 overflow-hidden",
      clientName: details.client_name,
      submitting,
      inactive,
      onDismiss: handleDismiss,
    }
    return (
      <div className="flex flex-col h-full bg-background overflow-hidden">
        {submissionError}
        {details.password_unlock && unlockStep ? (
          <div className="flex-1 overflow-auto p-4">
            <p className="mb-3 text-xs text-muted-foreground">Unlock {details.password_unlock.name}</p>
            <NextStep
              id={details.password_unlock.id}
              form={unlockStep}
              label={`Unlock ${details.password_unlock.name}`}
              send={(form, values) => invoke<PasswordManagerSignInStep>("continue_password_manager_unlock", { id: details.password_unlock!.id, form, values } satisfies ContinuePasswordManagerUnlockParams)}
              onDone={() => void closeUnlocked()}
              onEnded={(error) => { setUnlockStep(null); setError(error) }}
            />
          </div>
        ) : details.password_unlock ? (
          <PasswordUnlockCard
            {...common}
            details={details.password_unlock}
            onUnlock={buttonsReady ? handleUnlock : undefined}
            onDeny={buttonsReady ? () => handleAction("deny") : undefined}
          />
        ) : details.password_write ? (
          <PasswordWriteCard
            {...common}
            details={details.password_write}
            onAction={buttonsReady ? handleAction : undefined}
          />
        ) : null}
      </div>
    )
  }

  if (!editMode) {
    return (
      <div className="flex flex-col h-full bg-background overflow-hidden">
        {submissionError}
        <FirewallApprovalCard
          className="flex flex-col flex-1 p-4 overflow-hidden"
          clientName={details.client_name}
          toolName={details.tool_name}
          serverName={details.server_name}
          serverLabel={serverLabel}
          oneShotOnly={localrouterApproval || codingAgentTool}
          codingAgentInput={codingAgentTool ? shownArguments(details) : undefined}
          argumentsPreview={shownArguments(details)}
          mcpItem={details.mcp_item}
          isModelRequest={details.is_model_request}
          isGuardrailRequest={details.is_guardrail_request}
          isFreeTierFallback={details.is_free_tier_fallback}
          isAutoRouterRequest={details.is_auto_router_request}
          isSecretScanRequest={details.is_secret_scan_request}
          isNotifyOnly={details.is_notify_only}
          isInactive={inactive}
          decisionAccepted={decisionAccepted}
          guardrailVerdicts={details.guardrail_details?.verdicts}
          guardrailDirection={details.guardrail_details?.scan_direction}
          guardrailActions={details.guardrail_details?.actions_required}
          guardrailFlaggedText={details.guardrail_details?.flagged_text}
          secretScanFindings={details.secret_scan_details?.findings}
          secretScanRequestJson={details.secret_scan_details?.request_json}
          requestPreview={details.request_preview}
          secretScanLlmSource={details.secret_scan_details?.llm_source}
          marketplaceListing={marketplaceListing}
          isPushEventRequest={details.is_push_event_request}
          pushEvent={details.push_event_details}
          pushReceivedAt={pushReceivedAt}
          onAllowAllPending={buttonsReady && !inactive ? handleAllowAllPending : undefined}
          onAction={buttonsReady && !inactive ? handleAction : undefined}
          onDismiss={buttonsReady || inactive ? handleDismiss : undefined}
          onReveal={details.is_secret_scan_request ? handleReveal : undefined}
          onDecodeJwt={details.is_secret_scan_request ? handleDecodeJwt : undefined}
          onRedactPermanently={details.is_secret_scan_request && !details.is_notify_only && !inactive ? handleRedactPermanently : undefined}
          onAllowSecretPermanently={
            details.is_secret_scan_request && !inactive ? handleIgnorePermanently : undefined
          }
          onEdit={enterEditMode}
          submitting={submitting}
        />
      </div>
    )
  }

  // Edit mode: custom layout with editors
  return (
    <div className="flex flex-col h-full bg-background overflow-hidden">
      {submissionError}
      <div className="flex flex-col flex-1 p-4 overflow-hidden">
        {/* Header */}
        <FirewallApprovalHeader requestType={requestType} />

        {/* Edit Mode Content */}
        <div className="flex-1 overflow-hidden flex flex-col">
          {/* Context info */}
          <div className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-xs mb-3 flex-shrink-0">
            <span className="text-muted-foreground">Client:</span>
            <span className="font-medium truncate">{details.client_name}</span>
            {requestType === "model" ? (
              <>
                <span className="text-muted-foreground">Provider:</span>
                <span className="truncate">{details.server_name}</span>
              </>
            ) : requestType === "auto_router" ? (
              <>
                <span className="text-muted-foreground">Mode:</span>
                <span className="font-medium">Auto Model Selection</span>
              </>
            ) : requestType === "push_event" ? (
              <>
                <span className="text-muted-foreground">Server:</span>
                <span className="truncate">{details.push_event_details?.server_name ?? details.server_name}</span>
                <span className="text-muted-foreground">Event:</span>
                <code className="font-mono bg-muted px-1 py-0.5 rounded truncate">{details.push_event_details?.event_name ?? details.tool_name}</code>
              </>
            ) : (
              <>
                <span className="text-muted-foreground">{requestType === "skill" ? "Skill" : requestType === "prompt" ? "Prompt" : "Tool"}:</span>
                <code className="font-mono bg-muted px-1 py-0.5 rounded truncate">{details.tool_name}</code>
              </>
            )}
          </div>

          {/* Editor */}
          {isModelLike ? renderModelLikeEditor() : renderToolEditor()}
        </div>

        {/* Edit mode actions */}
        <div className="flex gap-2 pt-3 mt-auto flex-shrink-0">
          <Button
            variant="ghost"
            className="h-10"
            onClick={exitEditMode}
            disabled={submitting}
          >
            Back
          </Button>
          <div className="flex-1" />
          <Button
            className="h-10 bg-emerald-600 hover:bg-emerald-700 text-white font-bold"
            onClick={() => handleAction("allow_once")}
            disabled={submitting || (!jsonValid && editorTab === "raw")}
          >
            Allow with Edits
          </Button>
        </div>
      </div>
    </div>
  )
}
