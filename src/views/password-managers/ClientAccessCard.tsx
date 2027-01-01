import { useCallback, useEffect, useState } from "react"
import { invoke } from "@tauri-apps/api/core"
import { toast } from "sonner"
import { PermissionStateButton } from "@/components/permissions/PermissionStateButton"
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/Card"
import { listenSafe } from "@/hooks/useTauriListener"
import type { ClientInfo, PasswordManagerInfo, PasswordManagerWrites, PermissionState, SetClientMcpPermissionParams } from "@/types/tauri-commands"
import { errorMessage } from "@/utils/errors"

interface ClientAccessCardProps {
  manager: PasswordManagerInfo
  onOpenClient: (clientId: string) => void
}

const WRITES: Record<PasswordManagerWrites, string> = {
  nothing: "",
  new_items: " They can also add items. You are asked each time.",
  everything: " They can also add and change items. You are asked each time.",
}

/** Which clients get the tools. None has them by itself. */
export function ClientAccessCard({ manager, onOpenClient }: ClientAccessCardProps) {
  const [clients, setClients] = useState<ClientInfo[] | null>(null)
  const [saving, setSaving] = useState(false)

  const load = useCallback(async () => {
    try {
      setClients(await invoke<ClientInfo[]>("list_clients"))
    } catch (error) {
      console.error("Failed to load clients:", error)
    }
  }, [])
  useEffect(() => {
    void load()
    const listener = listenSafe("clients-changed", () => void load())
    return () => listener.cleanup()
  }, [load])

  const change = async (clientId: string, state: PermissionState) => {
    setSaving(true)
    try {
      await invoke<void>("set_client_mcp_permission", {
        clientId, level: "server", key: manager.id, state, clear: state === "off",
      } satisfies SetClientMcpPermissionParams)
      await load()
    } catch (error) {
      toast.error("The permission was not changed", { description: errorMessage(error) })
    } finally {
      setSaving(false)
    }
  }

  const can = (level: PasswordManagerWrites) => manager.tools.some((tool) => tool.writes === level)
  const writes = can("everything") ? "everything" : can("new_items") ? "new_items" : "nothing"

  return (
    <Card>
      <CardHeader>
        <CardTitle className="text-sm">Clients</CardTitle>
        <CardDescription>
          Only the clients you choose here can search the vault, also if they may use all MCP servers. With &quot;Ask&quot;, they can search, and you are asked before an item is read.{WRITES[writes]}
        </CardDescription>
      </CardHeader>
      <CardContent>
        {clients?.length === 0 && <p className="text-sm text-muted-foreground">There are no clients yet.</p>}
        <ul className="divide-y">
          {clients?.map((client) => {
            const mcpOnly = client.mcp_mode === "gateway" && client.llm_mode === "off"
            const used = client.mcp_permissions
            const state = used.servers[manager.id] ?? "off"
            return (
              <li key={client.client_id} className="flex items-center justify-between gap-3 py-2">
                <div className="min-w-0">
                  <button type="button" className="block max-w-full truncate text-left text-sm font-medium hover:underline" onClick={() => onOpenClient(client.client_id)}>
                    {client.name}
                  </button>
                  {client.mcp_mode === "off" && <p className="text-xs text-muted-foreground">Does not use MCP through LocalRouter</p>}
                  {mcpOnly && state !== "off" && (
                    <p className="text-xs text-amber-600 dark:text-amber-400">
                      Its model does not go through LocalRouter, so passwords only work in the arguments of MCP tools, not in files or commands it writes.
                    </p>
                  )}
                </div>
                <div className="shrink-0">
                  <PermissionStateButton size="sm" value={state} disabled={saving} onChange={(state) => void change(client.client_id, state)} />
                </div>
              </li>
            )
          })}
        </ul>
      </CardContent>
    </Card>
  )
}
