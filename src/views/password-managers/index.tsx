/**
 * Password managers as built-in MCP servers. What they can do and ask for
 * comes from the server (`lr-passwords`), so this page knows none of them.
 */
import { useCallback, useEffect, useState } from "react"
import { invoke } from "@tauri-apps/api/core"
import { ArrowLeft, ChevronRight, Loader2, Plus, Vault } from "lucide-react"
import { ServiceIcon } from "@/components/ServiceIcon"
import { Badge } from "@/components/ui/Badge"
import { Button } from "@/components/ui/Button"
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/Card"
import { listenSafe } from "@/hooks/useTauriListener"
import type { PasswordManagerInfo, PasswordManagerKind } from "@/types/tauri-commands"
import { errorMessage } from "@/utils/errors"
import { AddDialog } from "./AddDialog"
import { ManagerDetails } from "./ManagerDetails"

interface PasswordManagersViewProps {
  activeSubTab: string | null
  onTabChange: (view: string, subTab?: string | null) => void
}

export function PasswordManagersView({ activeSubTab, onTabChange }: PasswordManagersViewProps) {
  const [kinds, setKinds] = useState<PasswordManagerKind[]>([])
  const [managers, setManagers] = useState<PasswordManagerInfo[] | null>(null)
  const [adding, setAdding] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)

  const load = useCallback(async () => {
    try {
      setManagers(await invoke<PasswordManagerInfo[]>("list_password_managers"))
      setError(null)
    } catch (error) {
      setError(errorMessage(error))
    }
  }, [])
  const loadKinds = useCallback(async () => {
    try {
      setKinds(await invoke<PasswordManagerKind[]>("list_password_manager_kinds"))
    } catch (error) {
      setError(errorMessage(error))
    }
  }, [])
  useEffect(() => {
    void load()
    void loadKinds()
    const listeners = ["password-managers-changed", "config-changed"].map((event) => listenSafe(event, () => void load()))
    return () => listeners.forEach((listener) => listener.cleanup())
  }, [load, loadKinds])

  const open = (id: string | null) => onTabChange("password-managers", id)
  const selected = managers?.find((manager) => manager.id === activeSubTab)
  const selectedKind = kinds.find((kind) => kind.id === selected?.type)
  const addingKind = kinds.find((kind) => kind.id === adding)

  if (activeSubTab) {
    return (
      <div className="flex h-full min-h-0 max-w-3xl flex-col">
        <div className="flex-shrink-0 pb-2">
          <Button variant="ghost" size="sm" className="gap-1 -ml-2" onClick={() => open(null)}>
            <ArrowLeft className="h-3 w-3" />Back to password managers
          </Button>
        </div>
        <div className="min-h-0 flex-1 overflow-auto">
          {selected && selectedKind ? (
            <ManagerDetails
              key={selected.id}
              manager={selected}
              kind={selectedKind}
              onChanged={() => { void load(); void loadKinds() }}
              onRemoved={() => { open(null); void load() }}
              onOpenClient={(clientId) => onTabChange("clients", `${clientId}|mcp`)}
              onOpenKnownSecrets={() => onTabChange("secret-scanning", "known-secrets")}
            />
          ) : managers && kinds.length > 0 ? (
            <p className="text-sm text-muted-foreground">{selected ? "This version of LocalRouter does not know this password manager." : "This password manager is no longer set up."}</p>
          ) : (
            <p className="flex items-center gap-2 text-sm text-muted-foreground"><Loader2 className="h-4 w-4 animate-spin" />Loading…</p>
          )}
        </div>
      </div>
    )
  }

  return (
    <div className="h-full max-w-3xl space-y-4 overflow-auto pb-6">
      <div>
        <h1 className="flex items-center gap-2 text-2xl font-bold tracking-tight"><Vault className="h-6 w-6" />Password managers</h1>
        <p className="text-sm text-muted-foreground">
          Let clients find and use passwords of your vault without seeing them. They get a reference, and LocalRouter puts the password in where the reference is used.
        </p>
      </div>
      {error && <p role="alert" className="rounded-md border border-destructive/30 p-3 text-sm text-destructive">{error}</p>}

      {managers && managers.length > 0 && (
        <Card>
          <CardHeader><CardTitle className="text-sm">Connected</CardTitle></CardHeader>
          <CardContent>
            <ul className="divide-y">
              {managers.map((manager) => (
                <li key={manager.id}>
                  <button type="button" className="flex w-full items-center gap-3 rounded-md px-1 py-2 text-left hover:bg-muted/50" onClick={() => open(manager.id)}>
                    <ServiceIcon service={manager.type} size={22} />
                    <span className="min-w-0 flex-1 truncate text-sm font-medium">{manager.name}</span>
                    <Badge variant={manager.enabled && manager.unlocked ? "success" : "secondary"}>
                      {!manager.enabled ? "Off" : manager.unlocked ? "Unlocked" : "Locked"}
                    </Badge>
                    <ChevronRight className="h-4 w-4 text-muted-foreground" />
                  </button>
                </li>
              ))}
            </ul>
          </CardContent>
        </Card>
      )}

      <Card>
        <CardHeader>
          <CardTitle className="text-sm">{managers?.length ? "Connect another" : "Connect a password manager"}</CardTitle>
          <CardDescription>LocalRouter reads them through their official programs, or opens the file of the vault. What is read is not stored.</CardDescription>
        </CardHeader>
        <CardContent>
          <ul className="divide-y">
            {kinds.map((kind) => (
              <li key={kind.id} className="flex items-center gap-3 px-1 py-2">
                <ServiceIcon service={kind.id} size={22} />
                <div className="min-w-0 flex-1">
                  <p className="text-sm font-medium">{kind.name}</p>
                  <p className="text-xs text-muted-foreground">{kind.description}{!kind.installed && ` Needs the program "${kind.program}".`}</p>
                </div>
                <Button variant="outline" size="sm" aria-label={`Connect ${kind.name}`} onClick={() => setAdding(kind.id)}>
                  <Plus className="h-3.5 w-3.5 mr-1" />Connect
                </Button>
              </li>
            ))}
          </ul>
        </CardContent>
      </Card>

      {addingKind && (
        <AddDialog
          kind={addingKind}
          onCheck={() => void loadKinds()}
          onClose={() => setAdding(null)}
          onAdded={(manager) => { setAdding(null); void load(); open(manager.id) }}
        />
      )}
    </div>
  )
}
