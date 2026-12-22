import { ChevronsUpDown, Loader2 } from "lucide-react"
import { useServerConnection } from "@/hooks/useServerConnection"
import { statusLabel } from "@/lib/server-connection"
import { cn } from "@/lib/utils"
import { ConnectionDot, ServerKindIcon } from "./server-status"
import { ServerMenu } from "./ServerMenu"

/** Shows which server the app controls and switches to another one. */
export function ServerSwitcher({ expanded, onManageServers }: { expanded: boolean; onManageServers: () => void }) {
  const { status, servers, kind, serverName, switchingTo, addingLocal } = useServerConnection()
  const busy = switchingTo !== null || addingLocal
  const targetName = servers.find((server) => server.id === switchingTo)?.name
  const label = busy ? `Connecting to ${targetName ?? "server"}…` : serverName

  return (
    <ServerMenu onManageServers={onManageServers} side={expanded ? "bottom" : "right"}>
      <button
        className={cn(
          "relative flex h-8 items-center rounded-md text-muted-foreground transition-colors hover:bg-accent hover:text-accent-foreground data-[state=open]:bg-accent",
          expanded ? "w-full gap-2 px-2" : "w-8 justify-center",
        )}
        title={busy ? label : `${serverName} · ${statusLabel(status)}`}
        aria-label={`Server: ${label}. ${busy ? "" : statusLabel(status)}`}
        aria-busy={busy}
      >
        {busy ? (
          <Loader2 className="h-4 w-4 shrink-0 animate-spin" />
        ) : (
          <ServerKindIcon kind={kind} className="h-4 w-4 shrink-0" />
        )}
        {expanded ? (
          <>
            <span className="flex-1 truncate text-left text-sm">{label}</span>
            {!busy && <ConnectionDot status={status} />}
            <ChevronsUpDown className="h-3 w-3 shrink-0" />
          </>
        ) : (
          !busy && <ConnectionDot status={status} className="absolute bottom-1 right-1 ring-2 ring-background" />
        )}
      </button>
    </ServerMenu>
  )
}
