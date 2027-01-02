import { useState } from "react"
import { invoke } from "@tauri-apps/api/core"
import { toast } from "sonner"
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/Card"
import { Label } from "@/components/ui/label"
import LegacySelect from "@/components/ui/Select"
import { Switch } from "@/components/ui/switch"
import type { McpServerInfo, UpdateMcpServerParams } from "@/types/tauri-commands"

type RunningServer = Pick<McpServerInfo, "id" | "share_connection" | "sleep_after_minutes">

const DEFAULT_MINUTES = 5
const MINUTES = [1, 5, 15, 30, 60, 240]

function duration(minutes: number): string {
  if (minutes % 60 === 0) return minutes === 60 ? "1 hour" : `${minutes / 60} hours`
  return minutes === 1 ? "1 minute" : `${minutes} minutes`
}

/** How many copies of an MCP server run, and when. */
export function McpServerRunningCard({ server, local, onSaved }: {
  server: RunningServer
  /** It is a program on the server's machine, not a connection to another one. */
  local: boolean
  onSaved: () => Promise<void> | void
}) {
  const [saving, setSaving] = useState(false)
  const sleeps = server.sleep_after_minutes !== null
  const minutes = server.sleep_after_minutes ?? DEFAULT_MINUTES
  const choices = MINUTES.includes(minutes) ? MINUTES : [...MINUTES, minutes].sort((a, b) => a - b)

  const save = async (updates: Partial<RunningServer>) => {
    setSaving(true)
    try {
      await invoke<void>("update_mcp_server", { serverId: server.id, updates } satisfies UpdateMcpServerParams)
      await onSaved()
    } catch (error) {
      toast.error(`Not saved: ${error}`)
    } finally {
      setSaving(false)
    }
  }

  return (
    <Card>
      <CardHeader className="pb-3">
        <CardTitle className="text-sm">{local ? "Running" : "Connection"}</CardTitle>
        <CardDescription>
          {local
            ? "Every client session starts its own copy of this server, unless you change it here"
            : "Every client session opens its own connection to this server, unless you change it here"}
        </CardDescription>
      </CardHeader>
      <CardContent className="space-y-4">
        <div className="flex items-start justify-between gap-4">
          <div>
            <Label htmlFor="mcp-share">{local ? "One copy for all clients" : "One connection for all clients"}</Label>
            <p className="mt-1 text-xs text-muted-foreground">
              Saves memory. Leave it off if the server remembers things for each client: they would mix. The server
              cannot ask a client for input, and it does not learn in which folder a client works.
            </p>
          </div>
          <Switch
            id="mcp-share"
            checked={server.share_connection}
            disabled={saving}
            onCheckedChange={(share_connection) => void save({ share_connection })}
          />
        </div>
        <div className="flex items-start justify-between gap-4">
          <div>
            <Label htmlFor="mcp-sleep">Sleep until used</Label>
            <p className="mt-1 text-xs text-muted-foreground">
              {local ? "The server starts once to read its tools, then stops." : "LocalRouter connects once to read the tools, then disconnects."}{" "}
              It starts again when a tool is used. What it keeps in memory is lost each time it stops.
            </p>
          </div>
          <Switch
            id="mcp-sleep"
            checked={sleeps}
            disabled={saving}
            onCheckedChange={(on) => void save({ sleep_after_minutes: on ? DEFAULT_MINUTES : null })}
          />
        </div>
        {sleeps && (
          <div>
            <Label htmlFor="mcp-sleep-after">Stop after this long without use</Label>
            <LegacySelect
              id="mcp-sleep-after"
              className="mt-2"
              value={String(minutes)}
              disabled={saving}
              onChange={(event) => void save({ sleep_after_minutes: Number(event.target.value) })}
            >
              {choices.map((choice) => (
                <option key={choice} value={String(choice)}>{duration(choice)}</option>
              ))}
            </LegacySelect>
          </div>
        )}
      </CardContent>
    </Card>
  )
}
