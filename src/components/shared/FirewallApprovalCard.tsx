import { SectionedText } from "./SectionedText"
import { PagedItems } from "./PagedItems"
/**
 * Shared presentational component for the firewall approval dialog.
 * Used by both the Tauri app (src/views/firewall-approval.tsx)
 * and the website demo (website/src/components/FirewallApprovalDemo.tsx).
 *
 * Keep this component free of Tauri-specific imports so the website can use it.
 */
import { useRef, useState, type ReactNode } from "react"
import { ChevronDown, Pencil, Eye, EyeOff } from "lucide-react"
import { SecretFindingDetails } from "./SecretFindingDetails"
import { Button } from "@/components/ui/Button"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { ProvidersIcon, McpIcon, SkillsIcon, StoreIcon } from "@/components/icons/category-icons"
import { Coins, Bot, Vault } from "lucide-react"
import { APPROVAL_TYPES } from "@/constants/approval-types"
import { FEATURES } from "@/constants/features"
import { isValidHttpUrl } from "@/utils/url"
import { categoryActionLabel } from "@/components/permissions/CategoryActionButton"
import { openLink } from "@/lib/open-link"
import { getRequestType, isLongValue, isToolRequest, parseArguments, rawArguments, type RequestType } from "@/utils/approval-request"
import type { DecodedSecretJwt, SafetyVerdict, CategoryActionRequired, SecretFindingSummary, PushEventApprovalDetails, RequestPreview, McpItem } from "@/types/tauri-commands"

export type ApprovalAction = "deny" | "deny_session" | "deny_always" | "block_categories" | "allow_once" | "redact_once" | "replace_secrets" | "allow_session" | "allow_1_minute" | "allow_1_hour" | "allow_permanent" | "allow_categories" | "deny_1_hour" | "disable_client"

const TYPE_ICONS: Record<RequestType, ReactNode> = {
  marketplace: <StoreIcon className="h-5 w-5 text-pink-500" />,
  skill: <SkillsIcon className="h-5 w-5 text-purple-500" />,
  model: <ProvidersIcon className="h-5 w-5 text-amber-500" />,
  free_tier_fallback: <Coins className="h-5 w-5 text-amber-500" />,
  guardrail: <FEATURES.guardrails.icon className={`h-5 w-5 ${FEATURES.guardrails.color}`} />,
  auto_router: <Bot className="h-5 w-5 text-emerald-500" />,
  secret_scan: <FEATURES.secretScanning.icon className={`h-5 w-5 ${FEATURES.secretScanning.color}`} />,
  push_event: <FEATURES.pushRelay.icon className={`h-5 w-5 ${FEATURES.pushRelay.color}`} />,
  password_unlock: <Vault className="h-5 w-5 text-indigo-500" />,
  password_use: <Vault className="h-5 w-5 text-indigo-500" />,
  password_write: <Vault className="h-5 w-5 text-indigo-500" />,
  tool: <McpIcon className="h-5 w-5 text-blue-500" />,
  resource: <McpIcon className="h-5 w-5 text-blue-500" />,
  prompt: <McpIcon className="h-5 w-5 text-blue-500" />,
}

/** Get header icon, title, and description for a request type */
export function getHeaderContent(requestType: RequestType, notifyOnly?: boolean) {
  const type = requestType === "secret_scan" && notifyOnly ? "secret_notice" : requestType
  const { title, description } = APPROVAL_TYPES[type]
  return { icon: TYPE_ICONS[requestType], title, description }
}

/** Header section - exported for reuse in edit mode */
export function FirewallApprovalHeader({ requestType, notifyOnly, inactive }: { requestType: RequestType; notifyOnly?: boolean; inactive?: boolean }) {
  const header = getHeaderContent(requestType, notifyOnly)
  if (inactive) header.description = "This approval is no longer active."
  return (
    <div className="mb-3 flex-shrink-0">
      <div className="flex items-center gap-2 mb-0.5">
        {header.icon}
        <h1 className="text-sm font-bold">{header.title}</h1>
      </div>
      <p className="text-xs text-muted-foreground">{header.description}</p>
    </div>
  )
}

/** Marketplace listing metadata for display in the approval popup */
export interface MarketplaceListingInfo {
  name: string
  description?: string | null
  homepage?: string | null
  vendor?: string | null
  author?: string | null
  source_label?: string | null
  source_repo?: string | null
  install_type?: "mcp_server" | "skill"
  /** The command that will run, or the address that will be connected to */
  runs?: string | null
}

export interface FirewallApprovalCardProps {
  clientName: string
  toolName: string
  /** Decides on the kind of request, as `server_name` does in `getRequestType`. */
  serverName: string
  /** Shown instead of `serverName`. */
  serverLabel?: string | null
  argumentsPreview?: string
  /** Decisions apply to the current request only. */
  oneShotOnly?: boolean
  /** What a coding agent passes to the tool, as JSON; shown in full. */
  codingAgentInput?: string
  /** The resource or prompt this is about, where it is not a tool. */
  mcpItem?: McpItem | null
  isModelRequest?: boolean
  isGuardrailRequest?: boolean
  isFreeTierFallback?: boolean
  isAutoRouterRequest?: boolean
  isSecretScanRequest?: boolean
  /** Non-blocking notification: request already sent; offer dismissal policies. */
  isNotifyOnly?: boolean
  /** Backend session ended unexpectedly; retain context and offer only Dismiss. */
  isInactive?: boolean
  /** The backend accepted this window's own decision before teardown failed. */
  decisionAccepted?: boolean
  secretScanFindings?: SecretFindingSummary[]
  secretScanRequestJson?: string | null
  /** Read-only beginning of a request too large to edit (streamed proxy requests). */
  requestPreview?: RequestPreview | null
  secretScanLlmSource?: string | null
  guardrailVerdicts?: SafetyVerdict[]
  guardrailDirection?: "request" | "response"
  guardrailActions?: CategoryActionRequired[]
  guardrailFlaggedText?: string
  /** Marketplace listing details for install popups */
  marketplaceListing?: MarketplaceListingInfo | null
  /** Push Relay approval: a held event or a new webhook callback URL */
  isPushEventRequest?: boolean
  pushEvent?: PushEventApprovalDetails | null
  /** When the held event arrived (RFC 3339), if known */
  pushReceivedAt?: string | null
  /** "Allow all pending of this type" (held events only) */
  onAllowAllPending?: () => void
  /** If not provided, all buttons are disabled (demo mode) */
  onAction?: (action: ApprovalAction) => void
  /** Dismiss handler for notify-only popups */
  onDismiss?: () => void
  /**
   * Fetch the unmasked secret for a finding, on explicit user request.
   * Returns null when it is no longer available. Omitted (demo) = no reveal.
   */
  onReveal?: (findingIndex: number) => Promise<string | null>
  onDecodeJwt?: (findingIndex: number) => Promise<DecodedSecretJwt | null>
  /** Remember a salted hash so this specific value is always allowed for this client. */
  onAllowSecretPermanently?: (findingIndex: number) => Promise<void>
  /** Save a salted hash for automatic redaction of this exact value. */
  onRedactPermanently?: (findingIndex: number) => Promise<void>
  onEdit?: () => void
  submitting?: boolean
  className?: string
}

/** Human-readable size of a byte count. */
function formatBytes(bytes: number): string {
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KiB`
  return `${bytes} B`
}

/** Format a confidence value (0-1) as a percentage string */
/** Format a SafetyCategory for display (handles both string and Custom object variants) */
function formatCategory(category: string | Record<string, string>): string {
  if (typeof category === "string") return category.replace(/_/g, " ")
  if (typeof category === "object" && category !== null) {
    const value = Object.values(category)[0]
    return typeof value === "string" ? value.replace(/_/g, " ") : String(value)
  }
  return String(category)
}

function formatConfidence(confidence: number | null): string {
  if (confidence === null) return "N/A"
  return `${Math.round(confidence * 100)}%`
}

export function FirewallApprovalCard({
  clientName,
  toolName,
  serverName,
  serverLabel,
  argumentsPreview,
  oneShotOnly,
  codingAgentInput,
  mcpItem,
  isModelRequest,
  isGuardrailRequest,
  isFreeTierFallback,
  isAutoRouterRequest,
  isSecretScanRequest,
  isNotifyOnly,
  isInactive,
  decisionAccepted,
  secretScanFindings,
  secretScanRequestJson,
  secretScanLlmSource,
  requestPreview,
  guardrailVerdicts,
  guardrailDirection,
  guardrailActions,
  guardrailFlaggedText,
  marketplaceListing,
  isPushEventRequest,
  pushEvent,
  pushReceivedAt,
  onAllowAllPending,
  onAction,
  onDismiss,
  onReveal,
  onDecodeJwt,
  onAllowSecretPermanently,
  onRedactPermanently,
  onEdit,
  submitting = false,
  className,
}: FirewallApprovalCardProps) {
  if (isPushEventRequest && pushEvent && !isInactive) {
    return (
      <PushEventApprovalCard
        className={className}
        clientName={clientName}
        details={pushEvent}
        receivedAt={pushReceivedAt}
        onAction={onAction}
        onAllowAllPending={onAllowAllPending}
        onEdit={onEdit}
        submitting={submitting}
      />
    )
  }
  return (
    <StandardApprovalCard
      clientName={clientName}
      toolName={toolName}
      serverName={serverName}
      serverLabel={serverLabel}
      argumentsPreview={argumentsPreview}
      oneShotOnly={oneShotOnly}
      codingAgentInput={codingAgentInput}
      mcpItem={mcpItem}
      isModelRequest={isModelRequest}
      isGuardrailRequest={isGuardrailRequest}
      isFreeTierFallback={isFreeTierFallback}
      isAutoRouterRequest={isAutoRouterRequest}
      isSecretScanRequest={isSecretScanRequest}
      isNotifyOnly={isNotifyOnly}
      isInactive={isInactive}
      decisionAccepted={decisionAccepted}
      secretScanFindings={secretScanFindings}
      secretScanRequestJson={secretScanRequestJson}
      requestPreview={requestPreview}
      secretScanLlmSource={secretScanLlmSource}
      guardrailVerdicts={guardrailVerdicts}
      guardrailDirection={guardrailDirection}
      guardrailActions={guardrailActions}
      guardrailFlaggedText={guardrailFlaggedText}
      marketplaceListing={marketplaceListing}
      onAction={onAction}
      onDismiss={onDismiss}
      onReveal={onReveal}
      onDecodeJwt={onDecodeJwt}
      onAllowSecretPermanently={onAllowSecretPermanently}
      onRedactPermanently={onRedactPermanently}
      onEdit={onEdit}
      submitting={submitting}
      className={className}
    />
  )
}

/** "3 min ago" for an RFC 3339 timestamp. */
function timeAgo(iso: string): string {
  const t = Date.parse(iso)
  if (Number.isNaN(t)) return iso
  const secs = Math.max(0, Math.round((Date.now() - t) / 1000))
  if (secs < 5) return "just now"
  if (secs < 60) return `${secs} s ago`
  if (secs < 3600) return `${Math.round(secs / 60)} min ago`
  return `${Math.round(secs / 3600)} h ago`
}

/** Pretty JSON for the payload view; strings are shown as they are. */
export function formatPushPayload(data: unknown): string {
  if (typeof data === "string") return data
  try {
    return JSON.stringify(data, null, 2) ?? "null"
  } catch {
    return String(data)
  }
}

interface PushEventApprovalCardProps {
  clientName: string
  details: PushEventApprovalDetails
  receivedAt?: string | null
  onAction?: (action: ApprovalAction) => void
  onAllowAllPending?: () => void
  onEdit?: () => void
  submitting?: boolean
  className?: string
}

/** A held push event (or a new webhook callback URL) awaiting a decision. */
export function PushEventApprovalCard({
  clientName,
  details,
  receivedAt,
  onAction,
  onAllowAllPending,
  onEdit,
  submitting = false,
  className,
}: PushEventApprovalCardProps) {
  const isWebhookUrl = details.kind === "webhook_url"
  const disabled = !onAction || submitting
  const act = (action: ApprovalAction) => {
    if (!submitting) onAction?.(action)
  }
  // pending_of_type includes this event
  const othersOfType = Math.max(0, details.pending_of_type - 1)
  const othersForClient = Math.max(0, details.pending_for_client - 1)
  const { title, description, actions } = APPROVAL_TYPES[isWebhookUrl ? "webhook_url" : "push_event"]

  return (
    <div className={className}>
      <div className="mb-3 flex-shrink-0">
        <div className="flex items-center gap-2 mb-0.5">
          {TYPE_ICONS.push_event}
          <h1 className="text-sm font-bold">{title}</h1>
        </div>
        <p className="text-xs text-muted-foreground">{description}</p>
      </div>

      <div className="flex-1 overflow-auto flex flex-col min-h-0">
        <div className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1.5 text-xs flex-shrink-0">
          <span className="text-muted-foreground">Client:</span>
          <span className="font-medium truncate">{clientName}</span>
          <span className="text-muted-foreground">Server:</span>
          <span className="truncate">{details.server_name}</span>
          <span className="text-muted-foreground">Event:</span>
          <code className="font-mono bg-muted px-1 py-0.5 rounded truncate" title={details.qualified_name}>
            {details.event_name}
          </code>
          {isWebhookUrl ? (
            <>
              <span className="text-muted-foreground">URL:</span>
              <code className="font-mono bg-muted px-1 py-0.5 rounded break-all">{details.webhook_url}</code>
            </>
          ) : (
            <>
              {receivedAt && (
                <>
                  <span className="text-muted-foreground">Received:</span>
                  <span title={receivedAt}>{timeAgo(receivedAt)}</span>
                </>
              )}
              {details.ingress_mode && (
                <>
                  <span className="text-muted-foreground">Via:</span>
                  <span>{details.ingress_mode === "channel" ? "Claude channel" : details.ingress_mode === "resource" ? "Resource update" : details.ingress_mode === "test" ? "LocalRouter test source" : `MCP Events (${details.ingress_mode})`}</span>
                </>
              )}
            </>
          )}
        </div>

        {!isWebhookUrl && (othersOfType > 0 || othersForClient > 0) && (
          <p className="mt-2 text-xs text-amber-600 dark:text-amber-400 flex-shrink-0">
            {othersOfType > 0
              ? `${othersOfType} more ${details.event_name} event${othersOfType === 1 ? "" : "s"} waiting`
              : null}
            {othersOfType > 0 && othersForClient > othersOfType ? " · " : null}
            {othersForClient > othersOfType
              ? `${othersForClient} held for ${clientName} in total`
              : null}
          </p>
        )}

        {!isWebhookUrl && (
          <div className="mt-2 flex flex-col min-h-0 flex-1">
            <span className="text-[10px] font-semibold text-muted-foreground mb-0.5">Payload</span>
            <SectionedText label="Push event payload" className="text-[11px] bg-muted/50 rounded px-2 py-1.5 min-h-[3rem] leading-relaxed" text={formatPushPayload(details.data)} />
          </div>
        )}
      </div>

      <div className="flex gap-2 pt-3 mt-auto flex-shrink-0">
        <div className="flex flex-1">
          <Button
            variant="destructive"
            className={`flex-1 h-10 font-bold ${isWebhookUrl ? "" : "rounded-r-none"}`}
            onClick={() => act("deny")}
            disabled={disabled}
          >
            {actions.deny}
          </Button>
          {!isWebhookUrl && (
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <Button
                  variant="destructive"
                  className="h-10 px-2 rounded-l-none border-l border-red-700"
                  aria-label="More deny options"
                  disabled={disabled}
                >
                  <ChevronDown className="h-4 w-4" />
                </Button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="start">
                <DropdownMenuItem onClick={() => act("deny_session")}>
                  Deny this event type for session
                </DropdownMenuItem>
                <DropdownMenuItem onClick={() => act("deny_always")}>
                  Turn this event type off
                </DropdownMenuItem>
              </DropdownMenuContent>
            </DropdownMenu>
          )}
        </div>

        {!isWebhookUrl && onEdit && (
          <Button
            className="h-10 px-3 bg-yellow-600 hover:bg-yellow-700 dark:bg-[#807000] dark:hover:bg-[#6b5e00] text-white font-bold"
            onClick={onEdit}
            disabled={disabled}
          >
            <Pencil className="h-3.5 w-3.5 mr-1" />
            Edit
          </Button>
        )}

        <div className="flex flex-1">
          <Button
            className="flex-1 h-10 rounded-r-none bg-emerald-600 hover:bg-emerald-700 text-white font-bold"
            onClick={() => act("allow_once")}
            disabled={disabled}
          >
            {actions.allow_once}
          </Button>
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button
                className="h-10 px-2 rounded-l-none border-l border-emerald-700 bg-emerald-600 hover:bg-emerald-700 text-white"
                aria-label="More allow options"
                disabled={disabled}
              >
                <ChevronDown className="h-4 w-4" />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              {!isWebhookUrl && othersOfType > 0 && onAllowAllPending && (
                <DropdownMenuItem onClick={() => { if (!submitting) onAllowAllPending() }}>
                  Allow all {othersOfType + 1} pending of this type
                </DropdownMenuItem>
              )}
              {!isWebhookUrl && (
                <DropdownMenuItem onClick={() => act("allow_session")}>
                  Allow this event type for session
                </DropdownMenuItem>
              )}
              <DropdownMenuItem onClick={() => act("allow_permanent")}>
                {isWebhookUrl ? "Always allow this URL" : "Always allow this event type"}
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
        </div>
      </div>
    </div>
  )
}

function StandardApprovalCard({
  clientName,
  toolName,
  serverName,
  serverLabel,
  argumentsPreview,
  oneShotOnly,
  codingAgentInput,
  mcpItem,
  isModelRequest,
  isGuardrailRequest,
  isFreeTierFallback,
  isAutoRouterRequest,
  isSecretScanRequest,
  isNotifyOnly,
  isInactive,
  decisionAccepted,
  secretScanFindings,
  secretScanRequestJson,
  secretScanLlmSource,
  requestPreview,
  guardrailVerdicts,
  guardrailDirection,
  guardrailActions,
  guardrailFlaggedText,
  marketplaceListing,
  onAction,
  onDismiss,
  onReveal,
  onDecodeJwt,
  onAllowSecretPermanently,
  onRedactPermanently,
  onEdit,
  submitting = false,
  className,
}: FirewallApprovalCardProps) {
  // Revealed plaintext per finding index; absent = still masked.
  const [revealed, setRevealed] = useState<Record<number, string>>({})
  const [revealError, setRevealError] = useState<Record<number, string>>({})
  const [policyErrors, setPolicyErrors] = useState<Record<number, string>>({})
  const [savingPolicy, setSavingPolicy] = useState(false)
  const savingPolicyRef = useRef(false)

  const act = (action: ApprovalAction) => {
    if (!isInactive && !savingPolicyRef.current && !submitting) onAction?.(action)
  }

  const rememberSecret = async (index: number, policy: "redact" | "allow") => {
    const save = policy === "redact" ? onRedactPermanently : onAllowSecretPermanently
    if (isInactive || !(isNotifyOnly ? onDismiss : onAction) || !save || savingPolicyRef.current || submitting) return
    savingPolicyRef.current = true
    setSavingPolicy(true)
    setPolicyErrors({})
    try {
      await save(index)
      if (isNotifyOnly) await onDismiss?.()
      else onAction?.(policy === "redact" ? "redact_once" : "allow_once")
    } catch (err) {
      setPolicyErrors({ [index]: typeof err === "string" ? err : "Could not save this secret's policy" })
    } finally {
      savingPolicyRef.current = false
      setSavingPolicy(false)
    }
  }

  const toggleReveal = async (index: number) => {
    if (revealed[index] !== undefined) {
      setRevealed((prev) => {
        const next = { ...prev }
        delete next[index]
        return next
      })
      return
    }
    if (isInactive || !onReveal) return
    try {
      const value = await onReveal(index)
      if (value === null) {
        setRevealError((prev) => ({ ...prev, [index]: "No longer available" }))
        return
      }
      setRevealError((prev) => {
        const next = { ...prev }
        delete next[index]
        return next
      })
      setRevealed((prev) => ({ ...prev, [index]: value }))
    } catch {
      setRevealError((prev) => ({ ...prev, [index]: "No longer available" }))
    }
  }

  const isCodingAgentTool = codingAgentInput !== undefined
  const requestType = isCodingAgentTool ? "tool" : getRequestType({
    server_name: serverName,
    is_model_request: isModelRequest,
    is_guardrail_request: isGuardrailRequest,
    is_free_tier_fallback: isFreeTierFallback,
    is_auto_router_request: isAutoRouterRequest,
    is_secret_scan_request: isSecretScanRequest,
    mcp_item: mcpItem,
  })
  const parsedArgs = isCodingAgentTool ? [] : parseArguments(argumentsPreview || "")
  const parsedInput = parseArguments(codingAgentInput || "")
  const rawArgs = isToolRequest(requestType) && !isCodingAgentTool ? rawArguments(argumentsPreview || "") : null
  const skillName = parsedArgs.find(({ key }) => key === "name" || key === "skill")?.value
  // One-shot approvals, and requests shown as a read-only preview (too large to edit here),
  // cannot be modified.
  const canEdit = !oneShotOnly && !requestPreview && requestType !== "marketplace" && requestType !== "resource" && requestType !== "guardrail" && requestType !== "free_tier_fallback" && requestType !== "secret_scan"
  // Each marketplace install is asked about, so no longer approval is offered.
  const allowOnceOnly = oneShotOnly || requestType === "marketplace"
  const { actions } = APPROVAL_TYPES[requestType]
  const allowLabel = "allow_once" in actions ? actions.allow_once : "Allow Once"
  const disabled = !onAction || submitting || savingPolicy

  return (
    <div className={className}>
      {/* Header */}
      <FirewallApprovalHeader requestType={requestType} notifyOnly={isNotifyOnly || isInactive} inactive={isInactive} />

      {isInactive && (
        <p role="status" className="text-xs text-muted-foreground py-3">
          {decisionAccepted
            ? "Your decision was accepted, but this window could not close. Dismiss it to continue reviewing any remaining approvals."
            : "This approval is no longer active. This window can no longer block or change the request. The request's final outcome is unknown here."}
        </p>
      )}
      {/* Details Grid */}
      <div className={requestType === "secret_scan" ? "flex min-h-0 flex-1 flex-col" : "flex-1 overflow-auto"}>
        <div className="shrink-0 grid grid-cols-[auto_1fr] gap-x-3 gap-y-1.5 text-xs">
          <span className="text-muted-foreground">Client:</span>
          <span className="font-medium truncate">{clientName}</span>

          {requestType === "guardrail" ? (
            <>
              <span className="text-muted-foreground">Direction:</span>
              <span className="font-medium capitalize">{guardrailDirection || "request"}</span>
              <span className="text-muted-foreground">Model:</span>
              <code className="font-mono bg-muted px-1 py-0.5 rounded truncate">{toolName}</code>
            </>
          ) : requestType === "marketplace" ? (
            <>
              {marketplaceListing ? (
                <>
                  <span className="text-muted-foreground">Name:</span>
                  <span className="font-medium">{marketplaceListing.name}</span>
                  {marketplaceListing.description && (
                    <>
                      <span className="text-muted-foreground">Description:</span>
                      <SectionedText text={marketplaceListing.description} label="Description" className="max-h-24" />
                    </>
                  )}
                  <span className="text-muted-foreground">Type:</span>
                  <span>{marketplaceListing.install_type === "mcp_server" ? "MCP Server" : "Skill"}</span>
                  {marketplaceListing.runs && (
                    <>
                      <span className="text-muted-foreground">Runs:</span>
                      <SectionedText text={marketplaceListing.runs} label="Runs" className="text-[11px] max-h-24 break-all" />
                    </>
                  )}
                  {(marketplaceListing.vendor || marketplaceListing.author) && (
                    <>
                      <span className="text-muted-foreground">{marketplaceListing.install_type === "mcp_server" ? "Vendor:" : "Author:"}</span>
                      <span>{marketplaceListing.vendor || marketplaceListing.author}</span>
                    </>
                  )}
                  {marketplaceListing.source_label && (
                    <>
                      <span className="text-muted-foreground">Source:</span>
                      <span>{marketplaceListing.source_label}</span>
                    </>
                  )}
                </>
              ) : null}
              <span className="text-muted-foreground">Tool:</span>
              <code className="font-mono bg-muted px-1 py-0.5 rounded truncate">
                {toolName}
              </code>
            </>
          ) : requestType === "skill" ? (
            <>
              <span className="text-muted-foreground">Skill:</span>
              <span className="truncate">{skillName ?? "Not named"}</span>
              <span className="text-muted-foreground">Tool:</span>
              <code className="font-mono bg-muted px-1 py-0.5 rounded truncate">
                {toolName}
              </code>
            </>
          ) : requestType === "model" ? (
            <>
              <span className="text-muted-foreground">Model:</span>
              <code className="font-mono bg-muted px-1 py-0.5 rounded truncate">
                {toolName}
              </code>
              <span className="text-muted-foreground">Provider:</span>
              <span className="truncate">{serverName}</span>
            </>
          ) : requestType === "auto_router" ? (
            <>
              <span className="text-muted-foreground">Mode:</span>
              <span className="font-medium">Auto Model Selection</span>
              {argumentsPreview && (
                <>
                  <span className="text-muted-foreground">Models:</span>
                  <SectionedText text={argumentsPreview} label="Candidate models" className="text-[11px] max-h-24" />
                </>
              )}
            </>
          ) : requestType === "secret_scan" ? (
            <>
              <span className="text-muted-foreground">LLM source:</span>
              <span className="truncate">{secretScanLlmSource || "Not selected yet"}</span>
            </>
          ) : (
            <>
              <span className="text-muted-foreground">{requestType === "resource" ? "Resource:" : requestType === "prompt" ? "Prompt:" : "Tool:"}</span>
              <code className={`font-mono bg-muted px-1 py-0.5 rounded ${isCodingAgentTool ? "break-words min-w-0" : "truncate"}`} title={toolName}>
                {toolName}
              </code>
              {!isCodingAgentTool && (
                <>
                  <span className="text-muted-foreground">Server:</span>
                  <span className="truncate" title={serverName}>{serverLabel ?? serverName}</span>
                </>
              )}
            </>
          )}

          {/* Marketplace source link */}
          {requestType === "marketplace" && marketplaceListing && isValidHttpUrl(marketplaceListing.homepage || marketplaceListing.source_repo || "") && (
            <>
              <span className="text-muted-foreground">Source:</span>
              <button
                className="text-blue-500 hover:text-blue-400 hover:underline text-left truncate font-mono text-[11px]"
                title={marketplaceListing.homepage || marketplaceListing.source_repo || ""}
                onClick={() => void openLink(marketplaceListing.homepage || marketplaceListing.source_repo || "").catch(console.error)}
              >
                {(marketplaceListing.homepage || marketplaceListing.source_repo || "").replace(/^https?:\/\//, "")}
              </button>
            </>
          )}

          {/* Arguments inline (non-guardrail, non-marketplace with listing) */}
          {requestType !== "guardrail" && requestType !== "secret_scan" && !(requestType === "marketplace" && marketplaceListing) && <PagedItems items={parsedArgs} label="Arguments">{({ key, value }) => (
            <span key={key} className="contents">
              <span className={isLongValue(value) ? "col-span-2 text-muted-foreground" : "text-muted-foreground"}>{key}:</span>
              {isLongValue(value) ? (
                <div className="col-span-2 min-w-0">
                  <SectionedText text={value} label={key} className="max-h-24 text-[11px] break-all bg-muted/50 rounded px-2 py-1" />
                </div>
              ) : (
                <span className="font-mono break-all">{value}</span>
              )}
            </span>
          )}</PagedItems>}
        </div>

        {/* Everything the agent wants to do: nothing of it may be cut off */}
        {isCodingAgentTool && (
          <div className="mt-2 space-y-2 text-xs" data-testid="coding-agent-input">
            {parsedInput.length === 0 && codingAgentInput && (
              <SectionedText label="Input" className="max-h-40 bg-muted/50 rounded px-2 py-1.5 text-[11px]" text={codingAgentInput} />
            )}
            <PagedItems items={parsedInput} label="Arguments">{({ key, value }) => (
              <div key={key}>
                <span className="text-muted-foreground">{key}:</span>
                <SectionedText label={key} className="mt-0.5 max-h-40 bg-muted/50 rounded px-2 py-1.5 text-[11px]" text={value} />
              </div>
            )}</PagedItems>
          </div>
        )}

        {rawArgs && !(requestType === "marketplace" && marketplaceListing) && (
          <div className="mt-2 text-xs">
            <span className="text-muted-foreground">Arguments:</span>
            <SectionedText text={rawArgs.text} label="Arguments" className="mt-0.5 max-h-40 text-[11px] break-all bg-muted/50 rounded px-2 py-1" />
            {rawArgs.shortened && (
              <p className="mt-1 text-amber-600 dark:text-amber-400">
                Shortened: this is only the beginning of the arguments.
              </p>
            )}
          </div>
        )}

        {/* Read-only preview of a request too large to edit */}
        {requestType === "model" && requestPreview && (
          <div className="mt-2 bg-muted/50 rounded px-2 py-1.5" data-testid="request-preview">
            <span className="text-[10px] font-semibold text-muted-foreground">
              {requestPreview.truncated
                ? `Request preview: first ${formatBytes(new TextEncoder().encode(requestPreview.text).length)} of ${formatBytes(requestPreview.total_bytes)} received so far (read-only)`
                : `Request (${formatBytes(requestPreview.total_bytes)}, read-only)`}
            </span>
            <SectionedText label="Request preview" className="mt-0.5 max-h-32 font-mono text-[10px] leading-relaxed" text={requestPreview.text} />
            <p className="mt-1 text-[10px] text-muted-foreground">
              This request is too large to edit here. Detected secrets in the preview are masked. It is still uploading and is held until you decide.
            </p>
          </div>
        )}

        {/* Flagged text context */}
        {requestType === "guardrail" && guardrailFlaggedText && (
          <div className="mt-2 bg-muted/50 rounded px-2 py-1.5">
            <span className="text-[10px] font-semibold text-muted-foreground">Flagged Content</span>
            <SectionedText label="Flagged content" className="mt-0.5 max-h-24 leading-relaxed" text={guardrailFlaggedText} />
          </div>
        )}

        {/* Safety verdicts - grouped by model */}
        {requestType === "guardrail" && guardrailVerdicts && guardrailVerdicts.length > 0 && (
          <div className="mt-2 space-y-2 max-h-48 overflow-auto">
            <PagedItems items={guardrailVerdicts} label="Verdicts">{(verdict) => (
              <div key={verdict.model_id} className="bg-muted/50 rounded px-2 py-1.5 text-xs space-y-1">
                <div className="flex items-center justify-between">
                  <span className="font-semibold">{verdict.model_label || verdict.model_id}</span>
                  <div className="flex items-center gap-1.5">
                    <span className="text-muted-foreground text-[10px]">{verdict.check_duration_ms}ms</span>
                    <span className={`px-1.5 py-0.5 rounded text-[10px] font-bold ${verdict.is_safe ? "bg-emerald-500 text-white" : "bg-red-500 text-white"}`}>
                      {verdict.is_safe ? "SAFE" : "UNSAFE"}
                    </span>
                  </div>
                </div>
                {verdict.flagged_categories.length > 0 && (
                  <div className="space-y-0.5 pl-1">
                    <PagedItems items={verdict.flagged_categories} label="Categories">{(cat, i) => (
                      <div key={i} className="flex items-center gap-1.5 text-[10px]">
                        <span className="text-red-500 font-medium">{formatCategory(cat.category)}</span>
                        <span className="text-muted-foreground">({cat.native_label})</span>
                        <span className="ml-auto font-mono">{formatConfidence(cat.confidence)}</span>
                      </div>
                    )}</PagedItems>
                  </div>
                )}
                {verdict.confidence !== null && (
                  <div className="text-[10px] text-muted-foreground">
                    Overall confidence: {formatConfidence(verdict.confidence)}
                  </div>
                )}
              </div>
            )}</PagedItems>

            {/* Actions required summary */}
            {guardrailActions && guardrailActions.length > 0 && (
              <div className="border-t border-border pt-1.5">
                <span className="text-[10px] font-semibold text-muted-foreground">Actions Required</span>
                <div className="space-y-0.5 mt-0.5">
                  <PagedItems items={guardrailActions} label="Actions">{(act, i) => (
                    <div key={i} className="flex items-center gap-1.5 text-[10px]">
                      <span className={`px-1 py-0.5 rounded font-bold ${act.action === "allow" ? "bg-emerald-500/20 text-emerald-600" : act.action === "block" ? "bg-red-600/20 text-red-600" : act.action === "ask" ? "bg-amber-500/20 text-amber-600" : "bg-blue-500/20 text-blue-600"}`}>
                        {categoryActionLabel(act.action).toUpperCase()}
                      </span>
                      <span className="font-medium">{formatCategory(act.category)}</span>
                      <span className="text-muted-foreground ml-auto">{act.model_id}</span>
                    </div>
                  )}</PagedItems>
                </div>
              </div>
            )}
          </div>
        )}

        {requestType === "secret_scan" && secretScanFindings && secretScanFindings.length > 0 && (
          <div className="mt-3 flex min-h-0 flex-1 flex-col gap-2">
            <PagedItems items={secretScanFindings} pageSize={1} label="Secrets">{(finding, i) => (
              <div key={i} className="flex min-h-0 flex-1 flex-col gap-3">
                <section className="shrink-0 rounded-md border bg-muted/50 p-3 text-xs space-y-2" aria-label="Detected secret">
                  <div className="flex items-center justify-between gap-2">
                    <h3 className="font-semibold">{finding.rule_description}</h3>
                    {onReveal && <button className="shrink-0 p-1 text-muted-foreground hover:text-foreground" onClick={() => { void toggleReveal(i) }} disabled={isInactive && revealed[i] === undefined} title={revealed[i] !== undefined ? "Hide secret" : "Reveal secret"} aria-label={revealed[i] !== undefined ? "Hide secret" : "Reveal secret"}>
                      {revealed[i] !== undefined ? <EyeOff className="h-4 w-4" /> : <Eye className="h-4 w-4" />}
                    </button>}
                  </div>
                  <pre aria-label="Secret preview" className="max-h-16 overflow-auto whitespace-pre-wrap break-all font-mono leading-relaxed select-text">{(revealed[i] ?? finding.matched_text).slice(0, 2048)}{(revealed[i] ?? finding.matched_text).length > 2048 && '…'}</pre>
                  {revealError[i] && <p className="text-destructive">{revealError[i]}</p>}
                  {policyErrors[i] && <p className="text-destructive" role="alert">{policyErrors[i]}</p>}
                </section>
                <SecretFindingDetails finding={finding} requestJson={secretScanRequestJson} revealed={revealed[i]} loadJwt={onDecodeJwt ? () => onDecodeJwt(i) : undefined} />
              </div>
            )}</PagedItems>
          </div>
        )}
      </div>

      {/* Notify-only: informational popup — Dismiss, with escalation options.
          The dropdown reuses the Ask actions: allow_1_hour = 1-hour scan
          bypass for this client, deny_always = per-client action set to Off. */}
      {isNotifyOnly || isInactive ? (
        <div className="flex gap-2 pt-3 mt-auto flex-shrink-0">
          <div className="flex flex-1">
            <Button
              className={`flex-1 h-10 font-bold ${isInactive ? "" : "rounded-r-none"}`}
              onClick={() => { if (isInactive || (!savingPolicyRef.current && !submitting)) onDismiss?.() }}
              disabled={!onDismiss || (!isInactive && (submitting || savingPolicy))}
            >
              {APPROVAL_TYPES.secret_notice.actions.dismiss}
            </Button>
            {!isInactive && <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <Button
                  className="h-10 px-2 rounded-l-none border-l border-background/30"
                  aria-label="More dismiss options"
                  disabled={(!onAction && !onAllowSecretPermanently) || submitting || savingPolicy}
                >
                  <ChevronDown className="h-4 w-4" />
                </Button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end">
                {isSecretScanRequest && onAllowSecretPermanently && (secretScanFindings ?? []).map((finding, i) => (
                  <DropdownMenuItem key={`dismiss-secret-${i}`} className="flex-col items-start" disabled={!onDismiss} onClick={() => rememberSecret(i, "allow")}>
                    <span>Always dismiss this secret</span>
                    {(secretScanFindings?.length ?? 0) > 1 && <span className="text-xs text-muted-foreground">{finding.matched_text}</span>}
                  </DropdownMenuItem>
                ))}
                <DropdownMenuItem disabled={!onAction} onClick={() => act("allow_1_hour")}>
                  {APPROVAL_TYPES.secret_notice.actions.allow_1_hour}
                </DropdownMenuItem>
                <DropdownMenuItem disabled={!onAction} onClick={() => act("deny_always")}>
                  Ignore Secrets for Client
                </DropdownMenuItem>
              </DropdownMenuContent>
            </DropdownMenu>}
          </div>
        </div>
      ) : (
      <div className="flex gap-2 pt-3 mt-auto flex-shrink-0">
        {/* Split button: Deny (main) + dropdown */}
        <div className="flex flex-1">
          <Button
            variant="destructive"
            className={`flex-1 h-10 font-bold ${oneShotOnly ? "" : "rounded-r-none"}`}
            onClick={() => act("deny")}
            disabled={disabled}
          >
            {APPROVAL_TYPES[requestType].actions.deny}
          </Button>
          {!oneShotOnly && (
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <Button
                  variant="destructive"
                  className="h-10 px-2 rounded-l-none border-l border-red-700"
                  disabled={disabled}
                >
                  <ChevronDown className="h-4 w-4" />
                </Button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="start">
                {!isModelRequest && !isGuardrailRequest && !isFreeTierFallback && !isSecretScanRequest && !isAutoRouterRequest && (
                  <DropdownMenuItem onClick={() => act("deny_session")}>
                    Deny for Session
                  </DropdownMenuItem>
                )}
                {isGuardrailRequest && (
                  <DropdownMenuItem onClick={() => act("deny_1_hour")}>
                    Deny for 1 Hour
                  </DropdownMenuItem>
                )}
                {isGuardrailRequest && (
                  <DropdownMenuItem onClick={() => act("block_categories")}>
                    Deny Categories Always
                  </DropdownMenuItem>
                )}
                {isGuardrailRequest && (
                  <DropdownMenuItem onClick={() => act("disable_client")}>
                    Disable Client
                  </DropdownMenuItem>
                )}
                {isSecretScanRequest && (
                  <DropdownMenuItem onClick={() => act("disable_client")}>
                    Disable Client
                  </DropdownMenuItem>
                )}
                {isSecretScanRequest && (
                  <DropdownMenuItem onClick={() => act("deny_always")}>
                    Disable Scan for Client
                  </DropdownMenuItem>
                )}
                {!isGuardrailRequest && !isSecretScanRequest && (
                  <DropdownMenuItem onClick={() => act("deny_always")}>
                    Deny Always
                  </DropdownMenuItem>
                )}
              </DropdownMenuContent>
            </DropdownMenu>
          )}
        </div>

        {isSecretScanRequest && (
          <div className="flex flex-1">
            <Button
              className="flex-1 h-10 rounded-r-none bg-yellow-600 hover:bg-yellow-700 dark:bg-[#807000] dark:hover:bg-[#6b5e00] text-white font-bold"
              onClick={() => act("redact_once")}
              disabled={disabled}
            >
              {APPROVAL_TYPES.secret_scan.actions.redact_once}
            </Button>
            {(
              <DropdownMenu>
                <DropdownMenuTrigger asChild>
                  <Button className="h-10 px-2 rounded-l-none border-l border-yellow-700 dark:border-[#6b5e00] bg-yellow-600 hover:bg-yellow-700 dark:bg-[#807000] dark:hover:bg-[#6b5e00] text-white" disabled={disabled} aria-label="More redaction options">
                    <ChevronDown className="h-4 w-4" />
                  </Button>
                </DropdownMenuTrigger>
                <DropdownMenuContent align="center">
                  <DropdownMenuItem onClick={() => act("replace_secrets")}>
                    Use placeholder
                  </DropdownMenuItem>
                  {onRedactPermanently && (secretScanFindings ?? []).map((finding, i) => (
                    <DropdownMenuItem key={i} className="flex-col items-start" onClick={() => rememberSecret(i, "redact")}>
                      <span>Always redact this secret</span>
                      {(secretScanFindings?.length ?? 0) > 1 && <span className="text-xs text-muted-foreground">{finding.rule_description} · {finding.matched_text}</span>}
                    </DropdownMenuItem>
                  ))}
                </DropdownMenuContent>
              </DropdownMenu>
            )}
          </div>
        )}

        {/* Edit button - hidden for marketplace */}
        {canEdit && (
          <Button
            className="h-10 px-3 bg-yellow-600 hover:bg-yellow-700 dark:bg-[#807000] dark:hover:bg-[#6b5e00] text-white font-bold"
            onClick={onEdit}
            disabled={disabled}
          >
            <Pencil className="h-3.5 w-3.5 mr-1" />
            Modify
          </Button>
        )}

        {/* Split button: Allow Once (main) + dropdown */}
        <div className="flex flex-1">
          <Button
            className={`flex-1 h-10 bg-emerald-600 hover:bg-emerald-700 text-white font-bold ${allowOnceOnly ? "" : "rounded-r-none"}`}
            onClick={() => act("allow_once")}
            disabled={disabled}
          >
            {allowLabel}
          </Button>
          {!allowOnceOnly && (
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <Button
                  className="h-10 px-2 rounded-l-none border-l border-emerald-700 bg-emerald-600 hover:bg-emerald-700 text-white"
                  aria-label="More allow options"
                  disabled={disabled}
                >
                  <ChevronDown className="h-4 w-4" />
                </Button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end">
                {isSecretScanRequest && onAllowSecretPermanently && (secretScanFindings ?? []).map((finding, i) => (
                  <DropdownMenuItem key={`allow-secret-${i}`} className="flex-col items-start" onClick={() => rememberSecret(i, "allow")}>
                    <span>Always allow this secret</span>
                    {(secretScanFindings?.length ?? 0) > 1 && <span className="text-xs text-muted-foreground">{finding.rule_description} · {finding.matched_text}</span>}
                  </DropdownMenuItem>
                ))}
                {!isModelRequest && !isGuardrailRequest && !isFreeTierFallback && !isSecretScanRequest && !isAutoRouterRequest && (
                  <DropdownMenuItem onClick={() => act("allow_session")}>
                    Allow for Session
                  </DropdownMenuItem>
                )}
                {(isModelRequest || isGuardrailRequest || isFreeTierFallback || isAutoRouterRequest) && (
                  <DropdownMenuItem onClick={() => act("allow_1_minute")}>
                    Allow for 1 Minute
                  </DropdownMenuItem>
                )}
                {(isModelRequest || isGuardrailRequest || isFreeTierFallback || isAutoRouterRequest || isSecretScanRequest) && (
                  <DropdownMenuItem onClick={() => act("allow_1_hour")}>
                    Allow for 1 Hour
                  </DropdownMenuItem>
                )}
                {isGuardrailRequest && (
                  <DropdownMenuItem onClick={() => act("allow_categories")}>
                    Allow Always for Categories
                  </DropdownMenuItem>
                )}
                {!isSecretScanRequest && (
                  <DropdownMenuItem onClick={() => act("allow_permanent")}>
                    {isGuardrailRequest ? "Allow All Always for Client" : "Allow Always"}
                  </DropdownMenuItem>
                )}
              </DropdownMenuContent>
            </DropdownMenu>
          )}
        </div>
      </div>
      )}
    </div>
  )
}
