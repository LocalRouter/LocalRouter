import { Loader2, Server } from "lucide-react"
import { Button } from "@/components/ui/Button"
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/Card"
import { serverConnection, useServerConnection } from "@/hooks/useServerConnection"
import type { ServiceTask } from "@/lib/server-connection"
import type { BackgroundService } from "@/types/tauri-commands"

const TASK_LABEL: Record<ServiceTask, string> = {
  install: "Installing…",
  remove: "Removing…",
  restart: "Starting…",
}

function describe(service: BackgroundService): string {
  if (!service.installed) return service.unavailable ?? "Not installed. The gateway stops when you quit this app."
  if (!service.running) return "Installed, but it is not running."
  return `Running · LocalRouter ${service.version}`
}

/** Moves this computer's server out of the app, so it runs without it. */
export function BackgroundServiceCard() {
  const { service, serviceTask, switchingTo } = useServerConnection()
  if (!service) return null
  const busy = serviceTask !== null || switchingTo !== null

  return (
    <Card>
      <CardHeader className="pb-3">
        <CardTitle className="text-sm flex items-center gap-2">
          <Server className="h-4 w-4" />
          Background service
        </CardTitle>
        <CardDescription>Keeps this computer’s gateway running without this app, from the time you log in.</CardDescription>
      </CardHeader>
      <CardContent className="flex items-center justify-between gap-4 text-sm">
        <span role="status" className="min-w-0 text-muted-foreground">
          {describe(service)}
        </span>
        <div className="flex shrink-0 items-center gap-2">
          {serviceTask && (
            <span className="flex items-center gap-1 text-xs text-muted-foreground">
              <Loader2 className="h-3 w-3 animate-spin" />
              {TASK_LABEL[serviceTask]}
            </span>
          )}
          {service.installed ? (
            <>
              {!service.running && service.unavailable === null && (
                <Button variant="outline" disabled={busy} onClick={() => void serverConnection.restartService()}>
                  Start
                </Button>
              )}
              <Button variant="outline" disabled={busy} onClick={() => serverConnection.openServiceDialog("remove")}>
                Remove service
              </Button>
            </>
          ) : (
            service.unavailable === null && (
              <Button variant="outline" disabled={busy} onClick={() => serverConnection.openServiceDialog("install")}>
                Install as background service
              </Button>
            )
          )}
        </div>
      </CardContent>
    </Card>
  )
}
