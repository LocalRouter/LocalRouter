import type { ReactNode } from "react"
import { Check, Loader2, LogOut, MonitorCheck, Plus, Settings } from "lucide-react"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { browserSession, isBrowserUi } from "@/browser/environment"
import { thisDevice } from "@/lib/host"
import { serverConnection, useServerConnection } from "@/hooks/useServerConnection"
import { grantsLabel, statusLabel } from "@/lib/server-connection"
import { ServerKindIcon, serverSubtitle } from "./server-status"

interface ServerMenuProps {
  /** The trigger; must accept a ref. */
  children: ReactNode
  onManageServers: () => void
  side?: "right" | "bottom"
  align?: "start" | "end"
}

/** Lists the servers that are on; picking one switches to it. */
export function ServerMenu({ children, onManageServers, side = "bottom", align = "start" }: ServerMenuProps) {
  const { status, servers, currentId, detected, switchingTo, addingLocal, serviceTask } = useServerConnection()
  const busy = switchingTo !== null || serviceTask !== null

  return (
    // Not modal: items open dialogs, which must not inherit the menu's locks.
    <DropdownMenu
      modal={false}
      onOpenChange={(open) => {
        if (!open) return
        void serverConnection.refreshServers()
        void serverConnection.detectLocal()
      }}
    >
      <DropdownMenuTrigger asChild>{children}</DropdownMenuTrigger>
      <DropdownMenuContent side={side} align={align} className="w-72">
        <DropdownMenuLabel className="text-xs font-normal text-muted-foreground">
          {status ? `${statusLabel(status)}${status.state === "connected" ? ` · ${grantsLabel(status.grants)}` : ""}` : "Servers"}
        </DropdownMenuLabel>
        {servers.filter((server) => server.enabled).map((server) => (
          <DropdownMenuItem
            key={server.id}
            disabled={busy}
            onSelect={() => {
              if (server.id !== currentId) void serverConnection.requestSwitch(server)
            }}
          >
            <ServerKindIcon kind={server.kind} className="mr-2 h-4 w-4 shrink-0 text-muted-foreground" />
            <div className="min-w-0 flex-1">
              <div className="truncate">{server.name}</div>
              <div className="truncate text-xs text-muted-foreground">{serverSubtitle(server)}</div>
            </div>
            {switchingTo === server.id ? (
              <Loader2 className="ml-2 h-4 w-4 shrink-0 animate-spin" />
            ) : (
              server.id === currentId && <Check className="ml-2 h-4 w-4 shrink-0" aria-label="Current server" />
            )}
          </DropdownMenuItem>
        ))}
        {detected && !detected.added_id && (
          <DropdownMenuItem
            disabled={addingLocal || busy}
            onSelect={() => void serverConnection.connectToDetected()}
          >
            <MonitorCheck className="mr-2 h-4 w-4 shrink-0 text-muted-foreground" />
            <div className="min-w-0 flex-1">
              <div>Connect to the server running on this {thisDevice()}</div>
              <div className="truncate text-xs text-muted-foreground">
                {detected.url} · LocalRouter {detected.version}
              </div>
            </div>
          </DropdownMenuItem>
        )}
        <DropdownMenuSeparator />
        {isBrowserUi() ? (
          <DropdownMenuItem onSelect={() => browserSession.signOut()}>
            <LogOut className="mr-2 h-4 w-4" />
            Sign out
          </DropdownMenuItem>
        ) : (
          <>
            <DropdownMenuItem onSelect={() => serverConnection.openForm({ mode: "add" })}>
              <Plus className="mr-2 h-4 w-4" />
              Add server…
            </DropdownMenuItem>
            <DropdownMenuItem onSelect={onManageServers}>
              <Settings className="mr-2 h-4 w-4" />
              Manage servers…
            </DropdownMenuItem>
          </>
        )}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}
