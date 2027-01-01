/**
 * What a password manager asks the user for: to unlock it, whether one of its
 * passwords may be used, and whether something may be written to it. Without Tauri, so the website can show them too.
 */
import { useState, type FormEvent, type ReactNode } from "react"
import { ChevronDown, Fingerprint, Loader2 } from "lucide-react"
import { Button } from "@/components/ui/Button"
import { Input } from "@/components/ui/Input"
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from "@/components/ui/dropdown-menu"
import { ServiceIcon } from "@/components/ServiceIcon"
import { APPROVAL_TYPES } from "@/constants/approval-types"
import type { PasswordUnlockDetails, PasswordUseDetails, PasswordWriteDetails } from "@/types/tauri-commands"
import { SectionedText } from "./SectionedText"

function Header({ type, kind, inactive }: { type: "password_unlock" | "password_use" | "password_write"; kind: string; inactive?: boolean }) {
  const { title, description } = APPROVAL_TYPES[type]
  return (
    <div className="mb-3 flex-shrink-0">
      <div className="flex items-center gap-1 mb-0.5">
        <ServiceIcon service={kind} size={18} className="-ml-1" />
        <h1 className="text-sm font-bold">{title}</h1>
      </div>
      <p className="text-xs text-muted-foreground">{inactive ? "This approval is no longer active." : description}</p>
    </div>
  )
}

function Facts({ facts }: { facts: [label: string, value: ReactNode][] }) {
  return (
    <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1.5 text-xs flex-shrink-0">
      {facts.filter(([, value]) => value).map(([label, value]) => (
        <div key={label} className="contents">
          <dt className="text-muted-foreground">{label}:</dt>
          {/* A long value must not push what comes after it out of sight. */}
          <dd className="min-w-0 break-words font-medium line-clamp-3" title={typeof value === "string" ? value : undefined}>{value}</dd>
        </div>
      ))}
    </dl>
  )
}

interface PasswordUnlockCardProps {
  clientName: string
  details: PasswordUnlockDetails
  /** Without a password, through the password manager's own app. */
  onUnlock?: (password: string | null) => void
  onDeny?: () => void
  onDismiss?: () => void
  submitting?: boolean
  inactive?: boolean
  className?: string
}

export function PasswordUnlockCard({ clientName, details, onUnlock, onDeny, onDismiss, submitting, inactive, className }: PasswordUnlockCardProps) {
  const [password, setPassword] = useState("")
  const submit = (event: FormEvent) => {
    event.preventDefault()
    if (password && !submitting) onUnlock?.(password)
  }
  const { actions } = APPROVAL_TYPES.password_unlock
  return (
    <form className={className} onSubmit={submit}>
      <Header type="password_unlock" kind={details.kind} inactive={inactive} />
      <div className="flex-1 overflow-auto flex flex-col gap-3 min-h-0">
        <Facts facts={[
          ["Client", clientName],
          ["Vault", details.name],
          ["Account", details.account],
          ["Server", details.server],
        ]} />
        {!inactive && details.note && <p className="text-xs text-muted-foreground">{details.note}</p>}
        {!inactive && details.password && (
          <Input
            type="password"
            aria-label={details.password}
            placeholder={details.password}
            autoComplete="off"
            autoFocus
            value={password}
            disabled={submitting}
            onChange={(event) => setPassword(event.target.value)}
          />
        )}
        {!inactive && details.app && (
          <Button type="button" variant={details.password ? "outline" : "default"} disabled={!onUnlock || submitting} onClick={() => onUnlock?.(null)}>
            <Fingerprint className="h-4 w-4 mr-2" />
            Unlock with {details.app}
          </Button>
        )}
      </div>
      <div className="flex gap-2 pt-3 mt-auto flex-shrink-0">
        {inactive ? (
          <Button type="button" className="flex-1 h-10" onClick={onDismiss}>Dismiss</Button>
        ) : (
          <>
            <Button type="button" variant="destructive" className="flex-1 h-10 font-bold" disabled={!onDeny || submitting} onClick={onDeny}>
              {actions.deny}
            </Button>
            {details.password && (
              <Button type="submit" className="flex-1 h-10 bg-emerald-600 hover:bg-emerald-700 text-white font-bold" disabled={!onUnlock || submitting || !password}>
                {submitting && <Loader2 className="h-4 w-4 mr-2 animate-spin" />}
                {actions.submit}
              </Button>
            )}
          </>
        )}
      </div>
    </form>
  )
}

interface PasswordUseCardProps {
  clientName: string
  details: PasswordUseDetails
  /** The tool it is for; empty if the model wrote it into its answer. */
  toolName: string
  /** Where the password goes, with its reference in its place. */
  context?: string | null
  onAction?: (action: "deny" | "allow_once" | "allow_1_hour" | "allow_session") => void
  onDismiss?: () => void
  submitting?: boolean
  inactive?: boolean
  className?: string
}

export function PasswordUseCard({ clientName, details, toolName, context, onAction, onDismiss, submitting, inactive, className }: PasswordUseCardProps) {
  const disabled = !onAction || submitting
  const { actions } = APPROVAL_TYPES.password_use
  return (
    <div className={className}>
      <Header type="password_use" kind={details.kind} inactive={inactive} />
      <div className="flex-1 overflow-auto flex flex-col gap-2 min-h-0">
        <Facts facts={[
          ["Client", clientName],
          ["Item", `${details.item} · ${details.field}`],
          ["From", details.name],
          ["For", toolName ? <code className="font-mono bg-muted px-1 py-0.5 rounded">{toolName}</code> : "What the model wrote"],
        ]} />
        {context && <SectionedText label="Where it goes" className="text-[11px] bg-muted/50 rounded px-2 py-1.5 min-h-[3rem] leading-relaxed" text={context} />}
      </div>
      <div className="flex gap-2 pt-3 mt-auto flex-shrink-0">
        {inactive ? (
          <Button className="flex-1 h-10" onClick={onDismiss}>Dismiss</Button>
        ) : (
          <>
            <Button variant="destructive" className="flex-1 h-10 font-bold" disabled={disabled} onClick={() => onAction?.("deny")}>
              {actions.deny}
            </Button>
            <div className="flex flex-1">
              <Button className="flex-1 h-10 rounded-r-none bg-emerald-600 hover:bg-emerald-700 text-white font-bold" disabled={disabled} onClick={() => onAction?.("allow_once")}>
                {actions.allow_once}
              </Button>
              <DropdownMenu>
                <DropdownMenuTrigger asChild>
                  <Button className="h-10 px-2 rounded-l-none border-l border-emerald-700 bg-emerald-600 hover:bg-emerald-700 text-white" aria-label="More allow options" disabled={disabled}>
                    <ChevronDown className="h-4 w-4" />
                  </Button>
                </DropdownMenuTrigger>
                <DropdownMenuContent align="end">
                  <DropdownMenuItem onClick={() => onAction?.("allow_1_hour")}>Allow this item for 1 hour</DropdownMenuItem>
                  <DropdownMenuItem onClick={() => onAction?.("allow_session")}>Allow this item until LocalRouter restarts</DropdownMenuItem>
                </DropdownMenuContent>
              </DropdownMenu>
            </div>
          </>
        )}
      </div>
    </div>
  )
}

interface PasswordWriteCardProps {
  clientName: string
  details: PasswordWriteDetails
  onAction?: (action: "deny" | "allow_once") => void
  onDismiss?: () => void
  submitting?: boolean
  inactive?: boolean
  className?: string
}

const PASSWORD_SOURCES = {
  generated: "A new random one, which the client does not see",
  given: "From the client",
}

export function PasswordWriteCard({ clientName, details, onAction, onDismiss, submitting, inactive, className }: PasswordWriteCardProps) {
  const disabled = !onAction || submitting
  const { actions } = APPROVAL_TYPES.password_write
  const { new: isNew, note, item, password, file } = details
  return (
    <div className={className}>
      <Header type="password_write" kind={details.kind} inactive={inactive} />
      <div className="flex-1 overflow-auto min-h-0">
        <Facts facts={[
          ["Client", clientName],
          ["Vault", details.name],
          [details.delete ? "Delete" : !isNew ? "Change" : note ? "New note" : "New login", item],
          ["Password", password && PASSWORD_SOURCES[password]],
          [note ? "Text" : "Notes", file
            ? <>The content of <code className="font-mono bg-muted px-1 py-0.5 rounded break-all">{file}</code></>
            : details.notes && "From the client"],
          ["New name", details.renamed],
          ["User name", details.username],
          ["Address", details.url],
        ]} />
      </div>
      <div className="flex gap-2 pt-3 mt-auto flex-shrink-0">
        {inactive ? (
          <Button className="flex-1 h-10" onClick={onDismiss}>Dismiss</Button>
        ) : (
          <>
            <Button variant="destructive" className="flex-1 h-10 font-bold" disabled={disabled} onClick={() => onAction?.("deny")}>
              {actions.deny}
            </Button>
            <Button className="flex-1 h-10 bg-emerald-600 hover:bg-emerald-700 text-white font-bold" disabled={disabled} onClick={() => onAction?.("allow_once")}>
              {actions.allow_once}
            </Button>
          </>
        )}
      </div>
    </div>
  )
}
