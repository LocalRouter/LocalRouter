import { useEffect, useState } from "react"
import { AlertTriangle, ChevronDown, Loader2, Power, RefreshCw } from "lucide-react"
import { Button } from "@/components/ui/Button"
import { isBrowserUi } from "@/browser/environment"
import { serverConnection, useServerConnection } from "@/hooks/useServerConnection"
import { connectionProblem } from "@/lib/server-connection"
import { cn } from "@/lib/utils"
import { ServerMenu } from "./ServerMenu"

/** Long enough that an ordinary start or a brief hiccup shows nothing. */
const SHOW_CONNECTING_AFTER_MS = 800

/**
 * Explains why the server is not connected. It only needs the desktop app
 * itself, so it shows even when every command to the server fails.
 */
export function ConnectionBanner({ onManageServers }: { onManageServers: () => void }) {
  const { status, current, switchingTo, turning } = useServerConnection()
  const problem = connectionProblem(status)
  const connecting = status?.state === "connecting"
  const [waited, setWaited] = useState(false)

  useEffect(() => {
    setWaited(false)
    if (!connecting) return
    const timer = setTimeout(() => setWaited(true), SHOW_CONNECTING_AFTER_MS)
    return () => clearTimeout(timer)
  }, [connecting])

  if (!status || !problem || (connecting && !waited)) return null
  const isError = problem.tone === "error"

  return (
    <div
      role={isError ? "alert" : "status"}
      className={cn(
        "flex shrink-0 flex-wrap items-start gap-x-4 gap-y-2 border-b px-4 py-2.5 text-sm",
        isError
          ? "border-destructive/50 bg-destructive/10 text-destructive"
          : problem.tone === "off"
          ? "bg-muted text-foreground"
          : "border-yellow-600/50 bg-yellow-500/10 text-yellow-900 dark:text-yellow-500",
      )}
    >
      {isError ? (
        <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0" />
      ) : problem.tone === "off" ? (
        <Power className="mt-0.5 h-4 w-4 shrink-0" />
      ) : (
        <Loader2 className="mt-0.5 h-4 w-4 shrink-0 animate-spin" />
      )}
      <div className="min-w-0 flex-1 basis-64 space-y-0.5">
        <p className="font-medium">{problem.title}</p>
        <p className="text-xs">{problem.description}</p>
        {problem.detail && <p className="break-words text-xs opacity-80">{problem.detail}</p>}
      </div>
      <div className="flex shrink-0 items-center gap-2 text-foreground">
        {problem.canEditToken && current && (
          <Button variant="outline" onClick={() => serverConnection.openForm({ mode: "edit", server: current })}>
            Enter new token
          </Button>
        )}
        <Button
          variant="outline"
          disabled={switchingTo !== null || turning !== null}
          onClick={() =>
            void (problem.tone === "off"
              ? serverConnection.setEnabled({ id: status.server_id, name: status.server_name }, true)
              : serverConnection.requestSwitch({ id: status.server_id }))
          }
        >
          {problem.tone !== "off" && (
            <RefreshCw className={cn("mr-1.5 h-3 w-3", switchingTo === status.server_id && "animate-spin")} />
          )}
          {problem.retryLabel}
        </Button>
        {!isBrowserUi() && <ServerMenu onManageServers={onManageServers} align="end">
          <Button variant="outline" disabled={switchingTo !== null}>
            Switch server
            <ChevronDown className="ml-1.5 h-3 w-3" />
          </Button>
        </ServerMenu>}
      </div>
    </div>
  )
}
