import { ChevronDown, Loader2 } from "lucide-react"
import { Logo } from "@/components/Logo"
import { useServerConnection } from "@/hooks/useServerConnection"
import { statusLabel } from "@/lib/server-connection"
import { ConnectionDot } from "./server-status"
import { ServerMenu } from "./ServerMenu"

/** The app's name with the server it controls; opens the list to switch to another one. */
export function ServerSwitcher({ expanded, onManageServers }: { expanded: boolean; onManageServers: () => void }) {
  const { status, servers, serverName, switchingTo, addingLocal } = useServerConnection()
  const busy = switchingTo !== null || addingLocal
  const targetName = servers.find((server) => server.id === switchingTo)?.name
  const label = busy ? `Connecting to ${targetName ?? "server"}…` : serverName

  return (
    <ServerMenu onManageServers={onManageServers} side={expanded ? "bottom" : "right"}>
      <button
        className="relative flex h-10 w-full items-center gap-1.5 whitespace-nowrap rounded-md px-1.5 transition-colors hover:bg-accent hover:text-accent-foreground data-[state=open]:bg-accent"
        title={busy ? label : `${serverName} · ${statusLabel(status)}`}
        aria-label={`Server: ${label}. ${busy ? "" : statusLabel(status)}`}
        aria-busy={busy}
      >
        {busy && !expanded ? (
          <Loader2 className="h-5 w-5 shrink-0 animate-spin text-muted-foreground" />
        ) : (
          <Logo className="h-5 w-5 shrink-0" />
        )}
        {expanded ? (
          <>
            <span className="min-w-0 flex-1 text-left">
              <span className="block truncate text-sm font-semibold leading-tight">LocalRouter</span>
              <span className="flex items-center gap-1.5 text-xs leading-tight text-muted-foreground">
                {busy ? (
                  <Loader2 className="h-3 w-3 shrink-0 animate-spin" />
                ) : (
                  <ConnectionDot status={status} className="h-1.5 w-1.5" />
                )}
                <span className="truncate">{label}</span>
              </span>
            </span>
            <ChevronDown className="h-4 w-4 shrink-0 text-muted-foreground" />
          </>
        ) : (
          !busy && <ConnectionDot status={status} className="absolute bottom-1.5 right-0.5 ring-2 ring-background" />
        )}
      </button>
    </ServerMenu>
  )
}
