import { phoneApp, thisDevice } from "@/lib/host"
import { useEffect, useState } from "react"
import { invoke } from "@tauri-apps/api/core"
import { toast } from "sonner"
import { Loader2, MonitorCheck, Pencil, Plus, Trash2 } from "lucide-react"
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog"
import { Badge } from "@/components/ui/Badge"
import { Button } from "@/components/ui/Button"
import { Switch } from "@/components/ui/Toggle"
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/Card"
import { ConnectionDot, ServerKindIcon, serverSubtitle } from "@/components/servers/server-status"
import { browserSession, isBrowserUi } from "@/browser/environment"
import { TAB_ICONS } from "@/constants/tab-icons"
import { serverConnection, useServerConnection } from "@/hooks/useServerConnection"
import { grantsLabel, statusLabel } from "@/lib/server-connection"
import type { RemoveServerParams, ServerEntry } from "@/types/tauri-commands"
import { errorMessage } from "@/utils/errors"
import { BackgroundServiceCard } from "./background-service-card"
import { RemoteControlSettings } from "./remote-control-settings"

interface ServersTabProps {
  onOpenNetworkSettings: () => void
}

export function ServersTab(props: ServersTabProps) {
  return isBrowserUi() ? <BrowserSession {...props} /> : <AppServers {...props} />
}

/** In a browser there is one server: the one this page came from. */
function BrowserSession({ onOpenNetworkSettings }: ServersTabProps) {
  const { status, serverName } = useServerConnection()
  return (
    <div className="space-y-6 max-w-2xl">
      <Card>
        <CardHeader className="pb-3">
          <CardTitle className="text-sm flex items-center gap-2">
            <TAB_ICONS.servers className="h-4 w-4" />
            {serverName}
          </CardTitle>
          <CardDescription>
            This page controls the server it came from. Use the LocalRouter app to switch between several servers.
          </CardDescription>
        </CardHeader>
        <CardContent className="flex items-center justify-between gap-4 text-sm">
          <span>
            LocalRouter {status?.version} · {grantsLabel(status?.grants ?? null)}
          </span>
          <Button variant="outline" onClick={() => browserSession.signOut()}>
            Sign out
          </Button>
        </CardContent>
      </Card>
      <RemoteControlSettings onOpenNetworkSettings={onOpenNetworkSettings} />
    </div>
  )
}

function AppServers({ onOpenNetworkSettings }: ServersTabProps) {
  const { status, servers, currentId, detected, switchingTo, turning, addingLocal, service, serviceTask } = useServerConnection()
  const busy = switchingTo !== null || turning !== null || serviceTask !== null
  // There the app stays connected to all of them, for their notifications.
  const canTurnOff = phoneApp() === "android"
  const [removing, setRemoving] = useState<ServerEntry | null>(null)

  useEffect(() => {
    void serverConnection.refreshServers()
    void serverConnection.detectLocal()
    void serverConnection.refreshService()
  }, [])

  const removeServer = async (server: ServerEntry) => {
    try {
      await invoke("remove_server", { id: server.id } satisfies RemoveServerParams)
      toast.success(`${server.name} removed`)
    } catch (error) {
      toast.error(`Failed to remove ${server.name}`, { description: errorMessage(error) })
    }
    void serverConnection.refresh()
  }

  return (
    <div className="space-y-6 max-w-2xl">
      <Card>
        <CardHeader className="pb-3">
          <div className="flex items-start justify-between gap-4">
            <div className="space-y-1.5">
              <CardTitle className="text-sm flex items-center gap-2">
                <TAB_ICONS.servers className="h-4 w-4" />
                Servers
              </CardTitle>
              <CardDescription>
                This app controls one LocalRouter server at a time: the one built into it, or one running elsewhere.
                {canTurnOff &&
                  " It stays connected to every server that is on, to notify you of its status and of requests that need your approval. A server that is off is left alone."}
              </CardDescription>
            </div>
            <Button variant="outline" onClick={() => serverConnection.openForm({ mode: "add" })}>
              <Plus className="h-3 w-3 mr-1" />
              Add server
            </Button>
          </div>
        </CardHeader>
        <CardContent>
          {servers.length === 0 && <p className="text-sm text-muted-foreground">The list of servers could not be loaded.</p>}
          <ul className="divide-y" aria-label="Servers">
            {servers.map((server) => {
              const isCurrent = server.id === currentId
              return (
                <li key={server.id} className="flex items-center gap-3 py-2.5 first:pt-0 last:pb-0">
                  <ServerKindIcon kind={server.kind} className="h-4 w-4 shrink-0 text-muted-foreground" />
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-2">
                      <span className="truncate text-sm font-medium">{server.name}</span>
                      {isCurrent && (
                        <Badge variant="outline" className="shrink-0 gap-1.5 text-[10px] px-1.5 py-0">
                          <ConnectionDot status={status} className="h-1.5 w-1.5" />
                          {statusLabel(status)}
                        </Badge>
                      )}
                    </div>
                    <p className="truncate text-xs text-muted-foreground">
                      {serverSubtitle(server)}
                      {isCurrent && status?.version && ` · LocalRouter ${status.version}`}
                      {isCurrent && status?.grants && ` · ${grantsLabel(status.grants)}`}
                    </p>
                  </div>
                  <div className="flex shrink-0 items-center gap-1">
                    {canTurnOff && (
                      <Switch
                        className="mr-1"
                        checked={server.enabled}
                        disabled={busy}
                        aria-label={`${server.name} is on`}
                        onCheckedChange={(enabled) => void serverConnection.setEnabled(server, enabled)}
                      />
                    )}
                    {!isCurrent && (
                      <Button
                        variant="outline"
                        disabled={busy}
                        onClick={() => void serverConnection.requestSwitch(server)}
                      >
                        {switchingTo === server.id && <Loader2 className="h-3 w-3 mr-1 animate-spin" />}
                        {switchingTo === server.id ? "Connecting…" : "Switch"}
                      </Button>
                    )}
                    {server.kind !== "builtin" && (
                      <>
                        <Button
                          variant="ghost"
                          title="Edit"
                          aria-label={`Edit ${server.name}`}
                          onClick={() => serverConnection.openForm({ mode: "edit", server })}
                        >
                          <Pencil className="h-3 w-3" />
                        </Button>
                        {/* The background service has its own way to be removed. */}
                        {!(server.kind === "local" && service?.installed) && (
                          <Button
                            variant="ghost"
                            title={isCurrent ? "Switch to another server before removing this one" : "Remove"}
                            aria-label={`Remove ${server.name}`}
                            disabled={isCurrent}
                            onClick={() => setRemoving(server)}
                          >
                            <Trash2 className="h-3 w-3" />
                          </Button>
                        )}
                      </>
                    )}
                  </div>
                </li>
              )
            })}
          </ul>
          {detected && !detected.added_id && (
            <div className="mt-3 flex items-center gap-3 rounded-md border border-dashed p-3">
              <MonitorCheck className="h-4 w-4 shrink-0 text-muted-foreground" />
              <div className="min-w-0 flex-1">
                <p className="text-sm">A LocalRouter server is running on this {thisDevice()}</p>
                <p className="truncate text-xs text-muted-foreground">
                  {detected.url} · LocalRouter {detected.version} · process {detected.pid}
                </p>
              </div>
              <Button
                variant="outline"
                disabled={addingLocal || busy}
                onClick={() => void serverConnection.connectToDetected()}
              >
                {addingLocal && <Loader2 className="h-3 w-3 mr-1 animate-spin" />}
                Connect
              </Button>
            </div>
          )}
        </CardContent>
      </Card>

      <BackgroundServiceCard />

      <RemoteControlSettings onOpenNetworkSettings={onOpenNetworkSettings} />

      <AlertDialog open={removing !== null} onOpenChange={(open) => !open && setRemoving(null)}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Remove {removing?.name}?</AlertDialogTitle>
            <AlertDialogDescription>
              This app forgets the server’s address and access token. The server itself keeps running and is not changed.
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>Cancel</AlertDialogCancel>
            <AlertDialogAction
              className="bg-destructive text-destructive-foreground hover:bg-destructive/90"
              onClick={() => removing && void removeServer(removing)}
            >
              Remove
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </div>
  )
}
