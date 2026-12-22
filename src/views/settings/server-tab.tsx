import { gatewayPortExplanation } from '@/utils/gateway-connection'
import { listenSafe } from '@/hooks/useTauriListener'
import { useState, useEffect } from "react"
import { invoke } from "@tauri-apps/api/core"
import { toast } from "sonner"
import { ServerHostNotice } from "@/components/servers/ServerHostNotice"
import { Copy, RotateCcw, Server } from "lucide-react"
import { Button } from "@/components/ui/Button"
import { Card, CardContent, CardHeader, CardTitle, CardDescription } from "@/components/ui/Card"
import { Checkbox } from "@/components/ui/checkbox"
import { Input } from "@/components/ui/Input"
import { Label } from "@/components/ui/label"
import { Alert, AlertDescription } from "@/components/ui/alert"
import { GatewayTlsSettings } from "./gateway-tls-settings"
import type {
  NetworkInterface,
  ServerConfigInfo,
  SetMaxCodingSessionsParams,
  UpdateServerConfigParams,
} from "@/types/tauri-commands"

type ServerConfig = ServerConfigInfo

const MIB = 1024 * 1024
const MIN_BODY_LIMIT_MIB = 1
const MAX_BODY_LIMIT_MIB = 256
// Bounds of server.large_body_* (validated again by the backend).
const MIN_LARGE_THRESHOLD_MIB = 1
const MAX_LARGE_THRESHOLD_MIB = 256
const MIN_LARGE_BUDGET_MIB = 16
const MAX_LARGE_BUDGET_MIB = 8192
const MAX_LARGE_WAIT_SECS = 60

interface LargeBodyEdit {
  thresholdMib: number
  budgetMib: number
  waitSecs: number
}

function largeBodyEdit(config: ServerConfigInfo): LargeBodyEdit {
  return {
    thresholdMib: Math.round(config.large_body_threshold_bytes / MIB),
    budgetMib: Math.round(config.large_body_budget_bytes / MIB),
    waitSecs: config.large_body_wait_ms / 1000,
  }
}

interface ServerTabProps {
  hideResourceLimits?: boolean
}

export function ServerTab({ hideResourceLimits }: ServerTabProps = {}) {
  const [config, setConfig] = useState<ServerConfig>({
    host: "127.0.0.1",
    listen_hosts: ["127.0.0.1"],
    tls: { mode: "off" },
    port: 3625,
    start_error: null,
    enable_cors: true,
    max_request_body_bytes: 16 * MIB,
    large_body_threshold_bytes: 8 * MIB,
    large_body_budget_bytes: 512 * MIB,
    large_body_wait_ms: 3000,
  })
  const [editConfig, setEditConfig] = useState<ServerConfig>(config)
  const [isUpdating, setIsUpdating] = useState(false)
  const [networkSaved, setNetworkSaved] = useState(false)
  const [isRestarting, setIsRestarting] = useState(false)
  const [networkInterfaces, setNetworkInterfaces] = useState<NetworkInterface[]>([])
  const [executablePath, setExecutablePath] = useState<string>("")
  const [maxCodingSessions, setMaxCodingSessions] = useState<number>(10)
  const [editMaxCodingSessions, setEditMaxCodingSessions] = useState<number>(10)
  const [editBodyLimitMib, setEditBodyLimitMib] = useState<number>(16)
  const [editLargeBody, setEditLargeBody] = useState<LargeBodyEdit>({
    thresholdMib: 8,
    budgetMib: 512,
    waitSecs: 3,
  })
  useEffect(() => {
    loadConfig()
    loadNetworkInterfaces()
    loadExecutablePath()
    loadMaxCodingSessions()
    const listeners = ['server-status-changed', 'config-changed'].map(event => listenSafe(event, () => { void invoke<ServerConfig>('get_server_config').then(setConfig).catch(console.error) }))
    window.addEventListener("focus", loadNetworkInterfaces)
    return () => {
      listeners.forEach(l => l.cleanup())
      window.removeEventListener("focus", loadNetworkInterfaces)
    }
  }, [])

  const selectedHosts = editConfig.listen_hosts
  const hostsChanged =
    selectedHosts.length !== config.listen_hosts.length ||
    selectedHosts.some(host => !config.listen_hosts.includes(host))
  const tlsChanged = JSON.stringify(editConfig.tls) !== JSON.stringify(config.tls)
  const hasUnsavedChanges = hostsChanged || tlsChanged || editConfig.port !== config.port
  const hasLocalHttp = selectedHosts.includes("127.0.0.1") || selectedHosts.includes("0.0.0.0")
  const canSave = selectedHosts.length > 0 && (
    editConfig.tls.mode === "off" ||
    (hasLocalHttp && Boolean(editConfig.tls.certificate_path.trim() && editConfig.tls.private_key_path.trim()))
  )

  const setInterfaceSelected = (ip: string, checked: boolean) => {
    setEditConfig(current => {
      const hosts = current.listen_hosts
      if (!checked) return { ...current, listen_hosts: hosts.filter(host => host !== ip) }
      if (ip === "0.0.0.0") return { ...current, listen_hosts: [ip] }
      return {
        ...current,
        listen_hosts: [...hosts.filter(host => host !== "0.0.0.0" && host !== "::"), ip],
      }
    })
  }

  const loadConfig = async () => {
    try {
      const serverConfig = await invoke<ServerConfig>("get_server_config")
      setConfig(serverConfig)
      setEditConfig(serverConfig)
      setEditBodyLimitMib(Math.round(serverConfig.max_request_body_bytes / MIB))
      setEditLargeBody(largeBodyEdit(serverConfig))
      return serverConfig
    } catch (error) {
      console.error("Failed to load server config:", error)
      return null
    }
  }

  // Reload after saving a request limit without discarding unsaved host or
  // port edits in the form above.
  const reloadLimits = async () => {
    const serverConfig = await invoke<ServerConfig>("get_server_config")
    setConfig(serverConfig)
    setEditBodyLimitMib(Math.round(serverConfig.max_request_body_bytes / MIB))
    setEditLargeBody(largeBodyEdit(serverConfig))
  }

  const loadNetworkInterfaces = async () => {
    try {
      const interfaces = await invoke<NetworkInterface[]>("get_network_interfaces")
      setNetworkInterfaces(interfaces)
    } catch (error) {
      console.error("Failed to load network interfaces:", error)
    }
  }

  const loadExecutablePath = async () => {
    try {
      const path = await invoke<string>("get_executable_path")
      setExecutablePath(path)
    } catch (error) {
      console.error("Failed to load executable path:", error)
    }
  }

  const loadMaxCodingSessions = async () => {
    try {
      const max = await invoke<number>("get_max_coding_sessions")
      setMaxCodingSessions(max)
      setEditMaxCodingSessions(max)
    } catch (error) {
      console.error("Failed to load max coding sessions:", error)
    }
  }

  const saveMaxCodingSessions = async () => {
    try {
      await invoke("set_max_coding_sessions", { maxSessions: editMaxCodingSessions } satisfies SetMaxCodingSessionsParams)
      setMaxCodingSessions(editMaxCodingSessions)
      toast.success("Max coding sessions updated")
    } catch (error: any) {
      toast.error(`Failed to update: ${error.message || error}`)
    }
  }

  const bodyLimitMib = Math.round(config.max_request_body_bytes / MIB)
  const bodyLimitValid =
    Number.isInteger(editBodyLimitMib) &&
    editBodyLimitMib >= MIN_BODY_LIMIT_MIB &&
    editBodyLimitMib <= MAX_BODY_LIMIT_MIB

  const saveBodyLimit = async () => {
    try {
      await invoke("update_server_config", {
        maxRequestBodyBytes: editBodyLimitMib * MIB,
      } satisfies UpdateServerConfigParams)
      await reloadLimits()
      toast.success("Request body limit updated")
    } catch (error: any) {
      toast.error(`Failed to update: ${error.message || error}`)
    }
  }

  const largeBody = largeBodyEdit(config)
  const largeBodyChanged =
    editLargeBody.thresholdMib !== largeBody.thresholdMib ||
    editLargeBody.budgetMib !== largeBody.budgetMib ||
    editLargeBody.waitSecs !== largeBody.waitSecs
  const largeBodyValid =
    Number.isInteger(editLargeBody.thresholdMib) &&
    editLargeBody.thresholdMib >= MIN_LARGE_THRESHOLD_MIB &&
    editLargeBody.thresholdMib <= MAX_LARGE_THRESHOLD_MIB &&
    Number.isInteger(editLargeBody.budgetMib) &&
    editLargeBody.budgetMib >= MIN_LARGE_BUDGET_MIB &&
    editLargeBody.budgetMib <= MAX_LARGE_BUDGET_MIB &&
    editLargeBody.budgetMib >= editLargeBody.thresholdMib &&
    Number.isFinite(editLargeBody.waitSecs) &&
    editLargeBody.waitSecs >= 0 &&
    editLargeBody.waitSecs <= MAX_LARGE_WAIT_SECS

  const saveLargeBody = async () => {
    try {
      await invoke("update_server_config", {
        largeBodyThresholdBytes: editLargeBody.thresholdMib * MIB,
        largeBodyBudgetBytes: editLargeBody.budgetMib * MIB,
        largeBodyWaitMs: Math.round(editLargeBody.waitSecs * 1000),
      } satisfies UpdateServerConfigParams)
      await reloadLimits()
      toast.success("Large request settings updated")
    } catch (error: any) {
      toast.error(`Failed to update: ${error.message || error}`)
    }
  }

  const updateConfig = async (e: React.FormEvent) => {
    e.preventDefault()
    if (!canSave || !hasUnsavedChanges || isUpdating) return
    setNetworkSaved(false)
    setIsUpdating(true)

    try {
      await invoke("update_server_config", {
        listenHosts: hostsChanged ? selectedHosts : undefined,
        port: editConfig.port,
        tls: tlsChanged ? editConfig.tls : undefined,
      } satisfies UpdateServerConfigParams)

      const saved = await invoke<ServerConfig>("get_server_config")
      setConfig(saved)
      setEditConfig(saved)
      setNetworkSaved(true)
    } catch (error: any) {
      console.error("Failed to update server config:", error)
      toast.error(`Failed to update: ${error.message || error}`)
    } finally {
      setIsUpdating(false)
    }
  }

  const restartServer = async () => {
    setIsRestarting(true)

    try {
      await invoke("restart_server")
      await new Promise((resolve) => setTimeout(resolve, 1500))
      const restarted = await invoke<ServerConfig>("get_server_config")
      setConfig(restarted)
      if (restarted.start_error) toast.error(restarted.start_error)
      else toast.success("Server restarted successfully")
    } catch (error: any) {
      console.error("Failed to restart server:", error)
      toast.error(`Failed to restart: ${error.message || error}`)
    } finally {
      setIsRestarting(false)
    }
  }

  const copyToClipboard = (text: string) => {
    navigator.clipboard.writeText(text)
    toast.success("Copied to clipboard")
  }

  const endpointUrl = (scheme: "http" | "https", host: string) => {
    const urlHost = host.includes(":") ? `[${host}]` : host
    return `${scheme}://${urlHost}:${config.actual_port ?? config.port}`
  }
  const serverUrls = config.tls.mode === "off"
    ? config.listen_hosts.map(host => endpointUrl("http", host))
    : [
        ...(config.tls.allow_remote_http ? config.listen_hosts : ["127.0.0.1"]).map(host => endpointUrl("http", host)),
        ...(config.tls.hostname ? [config.tls.hostname] : config.listen_hosts.map(host => host === "0.0.0.0" ? "127.0.0.1" : host))
          .map(host => endpointUrl("https", host)),
      ]
  const unavailableHosts = selectedHosts.filter(host => !networkInterfaces.some(iface => iface.ip === host))

  return (
    <div className="space-y-6">
      <ServerHostNotice>
        {(server) => (
          <>
            These are the addresses and network interfaces of {server}. <code>127.0.0.1</code> and <code>localhost</code>{" "}
            reach it only from that machine.
          </>
        )}
      </ServerHostNotice>
      {gatewayPortExplanation(config) && <p className="text-sm text-muted-foreground">{gatewayPortExplanation(config)}</p>}
      {/* Server Status */}
      <Card>
        <CardHeader className="pb-3">
          <CardTitle className="text-sm flex items-center gap-2">
            <Server className="h-4 w-4" />
            Server Status
          </CardTitle>
        </CardHeader>
        <CardContent className="space-y-4">
          <div className="flex items-center justify-between">
            <div className="space-y-1">
              <p className="text-xs text-muted-foreground">OpenAI & MCP Endpoints</p>
              {serverUrls.map(url => (
                <div key={url} className="flex items-center gap-2">
                  <code className="text-sm font-mono bg-muted px-2 py-1 rounded">{url}</code>
                  <Button variant="ghost" size="sm" aria-label={`Copy ${url}`} onClick={() => copyToClipboard(url)}>
                    <Copy className="h-3 w-3" />
                  </Button>
                </div>
              ))}
            </div>
            <Button
              variant="outline"
              size="sm"
              onClick={restartServer}
              disabled={isRestarting}
            >
              <RotateCcw className="h-3 w-3 mr-1" />
              {isRestarting ? "Restarting..." : "Restart"}
            </Button>
          </div>

          {config.start_error && (
            <Alert variant="destructive">
              <AlertDescription className="text-xs">
                The server is not running. {config.start_error}
              </AlertDescription>
            </Alert>
          )}
        </CardContent>
      </Card>

      {/* MCP Client Connection Instructions */}
      <Card>
        <CardHeader className="pb-3">
          <CardTitle className="text-sm">External MCP Client Connection</CardTitle>
          <CardDescription>
            Connect external MCP clients (Claude Desktop, Cursor, VS Code) to LocalRouter
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          {/* HTTP/SSE Connection */}
          <div className="p-3 bg-muted rounded-lg space-y-2">
            <p className="text-xs font-medium">HTTP/SSE Endpoint</p>
            {serverUrls.map(url => <code key={url} className="text-xs font-mono block">{url}</code>)}
            <p className="text-xs text-muted-foreground">
              Include <code className="bg-background px-1 rounded">Authorization: Bearer &lt;client_secret&gt;</code> header
            </p>
          </div>

          {/* STDIO Connection */}
          <div className="p-3 bg-blue-500/10 border border-blue-500/20 rounded-lg space-y-2">
            <p className="text-xs font-medium">STDIO Bridge (Recommended)</p>
            <p className="text-xs text-muted-foreground">
              Most MCP clients use STDIO transport. Configure with:
            </p>
            <pre className="text-xs font-mono bg-background p-2 rounded overflow-x-auto">
{`{
  "mcpServers": {
    "localrouter": {
      "command": "${executablePath || "/path/to/localrouter"}",
      "args": ["--mcp-bridge", "--client-id", "your_client_id"],
      "env": {
        "LOCALROUTER_CLIENT_SECRET": "your_secret_here"
      }
    }
  }
}`}
            </pre>
          </div>
        </CardContent>
      </Card>

      {/* Server Configuration */}
      <Card>
        <CardHeader className="pb-3">
          <CardTitle className="text-sm">Network Settings</CardTitle>
        </CardHeader>
        <CardContent>
          <form onSubmit={updateConfig} aria-busy={isUpdating}>
            <fieldset disabled={isUpdating} className="space-y-4">
              <div className="grid gap-4 sm:grid-cols-2">
                <fieldset className="space-y-2" aria-describedby="network-interfaces-help">
                  <legend className="text-sm font-medium">Network Interfaces</legend>
                  {networkInterfaces.map(iface => (
                    <label key={iface.ip} className="flex items-center gap-2 text-sm">
                      <Checkbox checked={selectedHosts.includes(iface.ip)} onCheckedChange={checked => setInterfaceSelected(iface.ip, checked === true)} />
                      {iface.name} ({iface.ip})
                    </label>
                  ))}
                  {unavailableHosts.map(ip => (
                    <label key={ip} className="flex items-center gap-2 text-sm">
                      <Checkbox checked onCheckedChange={checked => setInterfaceSelected(ip, checked === true)} />
                      {ip} (not listed)
                    </label>
                  ))}
                  <p id="network-interfaces-help" className="text-xs text-muted-foreground">
                    Select one or more addresses. For Tailscale, select the address shown by <code>tailscale ip -4</code>. All Interfaces selects every IPv4 interface.
                  </p>
                  {selectedHosts.length === 0 && (
                    <p className="text-xs text-destructive">Select at least one network interface.</p>
                  )}
                </fieldset>

                <div className="space-y-2">
                  <Label htmlFor="port">Port</Label>
                  <Input
                    id="port"
                    type="number"
                    value={editConfig.port}
                    onChange={(e) =>
                      setEditConfig({ ...editConfig, port: parseInt(e.target.value) })
                    }
                  />
                </div>
              </div>

              <GatewayTlsSettings
                tls={editConfig.tls}
                listenHosts={selectedHosts}
                onChange={tls => setEditConfig(current => ({ ...current, tls }))}
              />
              {editConfig.tls.mode === "pem" && !hasLocalHttp && (
                <p className="text-xs text-destructive">Select Loopback to keep local desktop connections available.</p>
              )}

              <div className="p-3 bg-blue-500/10 border border-blue-500/20 rounded-lg">
                <p className="text-xs text-blue-600 dark:text-blue-400">
                  <strong>CORS:</strong> Cross-Origin Resource Sharing is enabled by default.
                </p>
              </div>

              {(isUpdating || hasUnsavedChanges) && (
                <div className="flex gap-2">
                  <Button type="submit" size="sm" disabled={isUpdating || !canSave}>
                    {isUpdating ? "Saving…" : "Save & Restart"}
                  </Button>
                  <Button type="button" variant="outline" size="sm" onClick={() => setEditConfig(config)}>
                    Reset
                  </Button>
                </div>
              )}
              <p role="status" className="text-xs text-muted-foreground empty:hidden">
                {networkSaved && !hasUnsavedChanges ? "Network settings saved." : ""}
              </p>
            </fieldset>
          </form>
        </CardContent>
      </Card>

      {/* Request Limits */}
      <Card>
        <CardHeader className="pb-3">
          <CardTitle className="text-sm">Request Limits</CardTitle>
          <CardDescription>
            Largest request the API accepts on its JSON endpoints (chat, completions, responses, messages, embeddings)
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          <div className="grid gap-4 sm:grid-cols-2">
            <div className="space-y-2">
              <Label htmlFor="max-request-body">Max Request Body (MiB)</Label>
              <Input
                id="max-request-body"
                type="number"
                min={MIN_BODY_LIMIT_MIB}
                max={MAX_BODY_LIMIT_MIB}
                value={editBodyLimitMib}
                onChange={(e) => setEditBodyLimitMib(parseInt(e.target.value) || 0)}
              />
              <p className="text-xs text-muted-foreground">
                Between {MIN_BODY_LIMIT_MIB} and {MAX_BODY_LIMIT_MIB} MiB; applies to the next request without a restart.
                Larger requests are refused with HTTP 413. Requests are held in memory while they are processed.
                Audio, image edit and file uploads keep their own limits.
              </p>
            </div>
          </div>

          {editBodyLimitMib !== bodyLimitMib && (
            <div className="flex gap-2">
              <Button size="sm" onClick={saveBodyLimit} disabled={!bodyLimitValid}>
                Save
              </Button>
              <Button
                variant="outline"
                size="sm"
                onClick={() => setEditBodyLimitMib(bodyLimitMib)}
              >
                Reset
              </Button>
            </div>
          )}
        </CardContent>
      </Card>

      {/* Large Request Memory */}
      <Card>
        <CardHeader className="pb-3">
          <CardTitle className="text-sm">Large Request Memory</CardTitle>
          <CardDescription>
            How much memory large requests may hold at once; requests above the threshold wait for room
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          <div className="grid gap-4 sm:grid-cols-3">
            <div className="space-y-2">
              <Label htmlFor="large-body-threshold">Large Request Threshold (MiB)</Label>
              <Input
                id="large-body-threshold"
                type="number"
                min={MIN_LARGE_THRESHOLD_MIB}
                max={MAX_LARGE_THRESHOLD_MIB}
                value={editLargeBody.thresholdMib}
                onChange={(e) =>
                  setEditLargeBody({ ...editLargeBody, thresholdMib: parseInt(e.target.value) || 0 })
                }
              />
            </div>
            <div className="space-y-2">
              <Label htmlFor="large-body-budget">Memory Budget (MiB)</Label>
              <Input
                id="large-body-budget"
                type="number"
                min={MIN_LARGE_BUDGET_MIB}
                max={MAX_LARGE_BUDGET_MIB}
                value={editLargeBody.budgetMib}
                onChange={(e) =>
                  setEditLargeBody({ ...editLargeBody, budgetMib: parseInt(e.target.value) || 0 })
                }
              />
            </div>
            <div className="space-y-2">
              <Label htmlFor="large-body-wait">Wait for Room (seconds)</Label>
              <Input
                id="large-body-wait"
                type="number"
                min={0}
                max={MAX_LARGE_WAIT_SECS}
                step={0.1}
                value={editLargeBody.waitSecs}
                onChange={(e) =>
                  setEditLargeBody({ ...editLargeBody, waitSecs: parseFloat(e.target.value) || 0 })
                }
              />
            </div>
          </div>
          <p className="text-xs text-muted-foreground">
            Requests larger than the threshold ({MIN_LARGE_THRESHOLD_MIB}–{MAX_LARGE_THRESHOLD_MIB} MiB) reserve
            their size in the memory budget ({MIN_LARGE_BUDGET_MIB}–{MAX_LARGE_BUDGET_MIB} MiB, at least the
            threshold) until their response ends. A request that finds no room within the wait
            (0–{MAX_LARGE_WAIT_SECS} s) is refused with HTTP 503 and asked to retry. A request larger than the
            whole budget runs alone. Applies to the next request without a restart.
          </p>

          {largeBodyChanged && (
            <div className="flex gap-2">
              <Button size="sm" onClick={saveLargeBody} disabled={!largeBodyValid}>
                Save
              </Button>
              <Button
                variant="outline"
                size="sm"
                onClick={() => setEditLargeBody(largeBody)}
              >
                Reset
              </Button>
            </div>
          )}
        </CardContent>
      </Card>

      {/* Resource Limits */}
      {!hideResourceLimits && (
      <Card>
        <CardHeader className="pb-3">
          <CardTitle className="text-sm">Resource Limits</CardTitle>
          <CardDescription>
            Control resource usage for server features
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          <div className="grid gap-4 sm:grid-cols-2">
            <div className="space-y-2">
              <Label htmlFor="max-coding-sessions">Max Concurrent Coding Agent Sessions</Label>
              <Input
                id="max-coding-sessions"
                type="number"
                min={0}
                value={editMaxCodingSessions}
                onChange={(e) => setEditMaxCodingSessions(parseInt(e.target.value) || 0)}
              />
              <p className="text-xs text-muted-foreground">
                Maximum number of coding agent sessions running at the same time. Set to 0 for unlimited.
              </p>
            </div>
          </div>

          {editMaxCodingSessions !== maxCodingSessions && (
            <div className="flex gap-2">
              <Button size="sm" onClick={saveMaxCodingSessions}>
                Save
              </Button>
              <Button
                variant="outline"
                size="sm"
                onClick={() => setEditMaxCodingSessions(maxCodingSessions)}
              >
                Reset
              </Button>
            </div>
          )}
        </CardContent>
      </Card>
      )}

    </div>
  )
}
