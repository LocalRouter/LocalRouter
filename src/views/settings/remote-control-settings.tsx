import { useCallback, useEffect, useRef, useState, type FormEvent } from "react"
import { invoke } from "@tauri-apps/api/core"
import { toast } from "sonner"
import { KeyRound, Loader2, Plus, RadioTower, Trash2 } from "lucide-react"
import { CopyableCode } from "@/components/client/CopyableCode"
import { CopyButton } from "@/components/servers"
import { Alert, AlertDescription } from "@/components/ui/alert"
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
import { Button } from "@/components/ui/Button"
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/Card"
import { Checkbox } from "@/components/ui/checkbox"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { Input } from "@/components/ui/Input"
import { NetworkInterfacePicker } from "@/components/shared/NetworkInterfacePicker"
import { Label } from "@/components/ui/label"
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/Select"
import { Switch } from "@/components/ui/switch"
import { useServerConnection } from "@/hooks/useServerConnection"
import { listenSafe } from "@/hooks/useTauriListener"
import {
  controlDraft,
  draftDiffers,
  encryptionRequired,
  presetGrants,
  reachesOnlyItself,
  resolveControlDraft,
  type ControlDraft,
  type GrantPreset,
} from "@/lib/control-settings"
import { CONTROL_GRANTS, grantsLabel } from "@/lib/server-connection"
import type {
  ControlGrant,
  ControlSettings,
  ControlTlsMode,
  ControlTokenInfo,
  CreateControlTokenParams,
  CreatedControlToken,
  RevokeControlTokenParams,
  UpdateControlSettingsParams,
} from "@/types/tauri-commands"
import { errorMessage } from "@/utils/errors"
import { formatRelativeTime } from "@/views/push-relay/format"

/** Lets LocalRouter apps on other machines control the server shown here. */
export function RemoteControlSettings({ onOpenNetworkSettings }: { onOpenNetworkSettings: () => void }) {
  const { kind, serverName } = useServerConnection()
  const [settings, setSettings] = useState<ControlSettings | null>(null)
  const [loadError, setLoadError] = useState<string | null>(null)
  const [draft, setDraft] = useState<ControlDraft | null>(null)
  const [saving, setSaving] = useState(false)
  const [formError, setFormError] = useState<string | null>(null)
  /** A change that may cut this app off, waiting for confirmation. */
  const [pending, setPending] = useState<{ params: UpdateControlSettingsParams; resetDraft: boolean } | null>(null)
  const [creating, setCreating] = useState(false)
  const [revoking, setRevoking] = useState<ControlTokenInfo | null>(null)
  const latest = useRef<ControlSettings | null>(null)

  /** Takes new settings without discarding edits in progress. */
  const accept = useCallback((next: ControlSettings, resetDraft = false) => {
    const previous = latest.current
    latest.current = next
    setSettings(next)
    setLoadError(null)
    setDraft((current) =>
      !current || !previous || resetDraft || !draftDiffers(current, previous) ? controlDraft(next) : current,
    )
  }, [])

  const load = useCallback(async () => {
    try {
      accept(await invoke<ControlSettings>("get_control_settings"))
    } catch (error) {
      setLoadError(errorMessage(error))
    }
  }, [accept])

  useEffect(() => {
    void load()
    const listener = listenSafe("control-settings-changed", () => void load())
    return () => listener.cleanup()
  }, [load])

  const apply = async (params: UpdateControlSettingsParams, resetDraft: boolean) => {
    setSaving(true)
    setFormError(null)
    try {
      const next = await invoke<ControlSettings>("update_control_settings", { ...params } satisfies UpdateControlSettingsParams)
      accept(next, resetDraft)
      if (!next.error) toast.success("Remote control settings saved")
    } catch (error) {
      setFormError(errorMessage(error))
    } finally {
      setSaving(false)
    }
  }

  const requestApply = (params: UpdateControlSettingsParams, resetDraft: boolean) => {
    // Only the built-in server is reached without it.
    if (kind === "builtin") void apply(params, resetDraft)
    else setPending({ params, resetDraft })
  }

  const revoke = async (token: ControlTokenInfo) => {
    try {
      await invoke("revoke_control_token", { id: token.id } satisfies RevokeControlTokenParams)
      toast.success(`Token "${token.name}" revoked`)
    } catch (error) {
      toast.error("Failed to revoke the token", { description: errorMessage(error) })
    }
    void load()
  }

  if (!settings || !draft) {
    return (
      <Card>
        <CardHeader>
          <CardTitle className="text-sm flex items-center gap-2">
            <RadioTower className="h-4 w-4" />
            Remote control
          </CardTitle>
          <CardDescription>
            {loadError ? `These settings could not be loaded: ${loadError}` : "Loading…"}
          </CardDescription>
        </CardHeader>
      </Card>
    )
  }

  const mustEncrypt = encryptionRequired(draft)
  const changed = draftDiffers(draft, settings)
  const edit = (patch: Partial<ControlDraft>) => {
    setFormError(null)
    setDraft({ ...draft, ...patch })
  }

  const submit = (event: FormEvent) => {
    event.preventDefault()
    const result = resolveControlDraft(draft, settings)
    if ("error" in result) setFormError(result.error)
    else requestApply(result.params, true)
  }

  return (
    <Card>
      <CardHeader className="pb-3">
        <div className="flex items-start justify-between gap-4">
          <div className="space-y-1.5">
            <CardTitle className="text-sm flex items-center gap-2">
              <RadioTower className="h-4 w-4" />
              Remote control
            </CardTitle>
            <CardDescription>
              Let LocalRouter apps on other machines control {kind === "builtin" ? "this server" : serverName}.
              {settings.required && " This server has no window of its own, so remote control stays on."}
            </CardDescription>
          </div>
          <Switch
            aria-label="Allow remote control"
            checked={settings.enabled}
            disabled={saving || settings.required}
            onCheckedChange={(enabled) =>
              requestApply({ enabled, separate: settings.separate, hosts: settings.hosts, port: settings.port, tls: settings.tls }, false)
            }
          />
        </div>
      </CardHeader>
      <CardContent className="space-y-4">
        {settings.error && (
          <Alert variant="destructive">
            <AlertDescription className="text-xs">Remote control is not available. {settings.error}</AlertDescription>
          </Alert>
        )}

        {settings.enabled && settings.waiting.length > 0 && (
          <Alert>
            <AlertDescription className="text-xs">
              {settings.waiting.join(", ")} {settings.waiting.length === 1 ? "is" : "are"} not available at the moment.
              Remote control uses {settings.waiting.length === 1 ? "it" : "them"} as soon as the network is connected.
            </AlertDescription>
          </Alert>
        )}

        {settings.enabled && settings.urls.length > 0 && (
          <dl className="space-y-2 rounded-md border p-3 text-xs">
            {settings.urls.map((url) => (
              <div key={url} className="flex items-center gap-2">
                <dt className="w-24 shrink-0 text-muted-foreground">Address</dt>
                <dd className="min-w-0 flex-1 break-all font-mono">{url}</dd>
                <CopyButton value={url} label={`Copy ${url}`} className="h-6 px-1.5" />
              </div>
            ))}
            {settings.fingerprint && (
              <div className="flex items-start gap-2">
                <dt className="w-24 shrink-0 text-muted-foreground">Fingerprint</dt>
                <dd className="min-w-0 flex-1 break-all font-mono">{settings.fingerprint}</dd>
                <CopyButton value={settings.fingerprint} label="Copy fingerprint" className="h-6 px-1.5" />
              </div>
            )}
            <p className="text-muted-foreground">
              {settings.fingerprint
                ? "The connecting app shows a fingerprint once. Check that it is the one above."
                : "Only programs on the same machine can use this address."}
              {settings.fingerprint && " Browsers can open the address with /control/ at the end."}
            </p>
          </dl>
        )}

        <form onSubmit={submit} aria-busy={saving}>
          <fieldset disabled={saving} className="space-y-4">
            <RadioGroup
              aria-label="Port"
              value={draft.separate ? "separate" : "shared"}
              onValueChange={(value) => edit({ separate: value === "separate" })}
              className="gap-3"
            >
              <div className="flex items-start gap-2">
                <RadioGroupItem value="shared" id="control-shared" className="mt-0.5" />
                <div>
                  <Label htmlFor="control-shared">Same port as the server</Label>
                  <p className="text-xs text-muted-foreground">
                    Uses the port and network interfaces that apps use for models. Other machines need HTTPS and a token.
                  </p>
                </div>
              </div>
              <div className="flex items-start gap-2">
                <RadioGroupItem value="separate" id="control-separate" className="mt-0.5" />
                <div>
                  <Label htmlFor="control-separate">Its own port</Label>
                  <p className="text-xs text-muted-foreground">
                    Choose which network interfaces can control the server, apart from those that can use models.
                  </p>
                </div>
              </div>
            </RadioGroup>
            {!draft.separate && settings.enabled && !settings.separate && reachesOnlyItself(settings.urls) && (
              <Alert>
                <AlertDescription className="text-xs">
                  Other machines cannot connect yet, because the server accepts connections from its own machine only.{" "}
                  <button type="button" className="underline underline-offset-2" onClick={onOpenNetworkSettings}>
                    Choose its network interfaces
                  </button>
                </AlertDescription>
              </Alert>
            )}
            {draft.separate && <div className="grid gap-4 sm:grid-cols-2">
              <div className="sm:row-span-2">
                <NetworkInterfacePicker
                  hosts={draft.hosts}
                  onChange={(hosts) => edit({ hosts })}
                  help="Other machines connect through the ones you select. Tailscale limits it to your own devices, wherever they are."
                />
              </div>
              <div className="space-y-2">
                <Label htmlFor="control-port">Port</Label>
                <Input
                  id="control-port"
                  inputMode="numeric"
                  value={draft.port}
                  onChange={(event) => edit({ port: event.target.value })}
                />
              </div>
              <div className="space-y-2">
                <Label htmlFor="control-tls">Encryption</Label>
                <Select
                  value={mustEncrypt ? "self_signed" : draft.tls}
                  disabled={mustEncrypt || saving}
                  onValueChange={(tls) => edit({ tls: tls as ControlTlsMode })}
                >
                  <SelectTrigger id="control-tls">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    <SelectItem value="self_signed">HTTPS, self-signed certificate</SelectItem>
                    <SelectItem value="off">None</SelectItem>
                  </SelectContent>
                </Select>
                {mustEncrypt && (
                  <p className="text-xs text-muted-foreground">Always on when other machines can connect.</p>
                )}
              </div>
            </div>}
            {formError && (
              <p role="alert" className="break-words text-xs text-destructive">
                {formError}
              </p>
            )}
            {changed && (
              <div className="flex gap-2">
                <Button type="submit" disabled={saving}>
                  {saving ? "Saving…" : "Save"}
                </Button>
                <Button
                  type="button"
                  variant="outline"
                  onClick={() => {
                    setFormError(null)
                    setDraft(controlDraft(settings))
                  }}
                >
                  Reset
                </Button>
              </div>
            )}
          </fieldset>
        </form>

        <div className="space-y-2 border-t pt-4">
          <div className="flex items-center justify-between gap-4">
            <div>
              <p className="text-sm font-medium">Access tokens</p>
              <p className="text-xs text-muted-foreground">Create one for each app that connects.</p>
            </div>
            <Button variant="outline" onClick={() => setCreating(true)}>
              <Plus className="h-3 w-3 mr-1" />
              Create token
            </Button>
          </div>
          {settings.tokens.length === 0 ? (
            <p className="text-xs text-muted-foreground">No tokens yet. Nothing can connect without one.</p>
          ) : (
            <ul className="divide-y rounded-md border" aria-label="Access tokens">
              {settings.tokens.map((token) => (
                <li key={token.id} className="flex items-center gap-3 px-3 py-2">
                  <KeyRound className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
                  <div className="min-w-0 flex-1">
                    <p className="truncate text-sm">{token.name}</p>
                    <p className="text-xs text-muted-foreground">
                      {grantsLabel(token.grants)} · created {formatRelativeTime(token.created_at)} ·{" "}
                      {token.last_used_at ? `last used ${formatRelativeTime(token.last_used_at)}` : "never used"}
                    </p>
                  </div>
                  <Button variant="ghost" title="Revoke" aria-label={`Revoke ${token.name}`} onClick={() => setRevoking(token)}>
                    <Trash2 className="h-3 w-3" />
                  </Button>
                </li>
              ))}
            </ul>
          )}
        </div>
      </CardContent>

      <CreateTokenDialog open={creating} onOpenChange={setCreating} onCreated={load} />

      <AlertDialog open={revoking !== null} onOpenChange={(open) => !open && setRevoking(null)}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Revoke {revoking?.name}?</AlertDialogTitle>
            <AlertDialogDescription>
              Apps using this token lose access at once.
              {kind !== "builtin" && " If this app uses it, you need a new token to connect again."}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>Cancel</AlertDialogCancel>
            <AlertDialogAction
              className="bg-destructive text-destructive-foreground hover:bg-destructive/90"
              onClick={() => revoking && void revoke(revoking)}
            >
              Revoke
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>

      <AlertDialog open={pending !== null} onOpenChange={(open) => !open && setPending(null)}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Change how {serverName} is reached?</AlertDialogTitle>
            <AlertDialogDescription>
              This app is connected to {serverName} through remote control. The change may disconnect it, and you may
              have to edit the server’s address here or fix the settings on that machine.
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>Cancel</AlertDialogCancel>
            <AlertDialogAction onClick={() => pending && void apply(pending.params, pending.resetDraft)}>Change it</AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </Card>
  )
}

const PRESETS: { id: GrantPreset; label: string; description: string }[] = [
  { id: "full", label: "Full control", description: "Everything this window can do" },
  { id: "read-only", label: "Read-only", description: "See settings, traffic and usage; change nothing" },
  { id: "custom", label: "Custom", description: "Choose what the token allows" },
]

function CreateTokenDialog({
  open,
  onOpenChange,
  onCreated,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  onCreated: () => Promise<void>
}) {
  const [name, setName] = useState("")
  const [preset, setPreset] = useState<GrantPreset>("full")
  const [custom, setCustom] = useState<ControlGrant[]>(["read"])
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [token, setToken] = useState<string | null>(null)

  useEffect(() => {
    if (!open) return
    setName("")
    setPreset("full")
    setCustom(["read"])
    setError(null)
    setToken(null)
  }, [open])

  const create = async (event: FormEvent) => {
    event.preventDefault()
    if (!name.trim() || busy) return
    setBusy(true)
    setError(null)
    try {
      const created = await invoke<CreatedControlToken>("create_control_token", {
        name: name.trim(),
        grants: presetGrants(preset, custom),
      } satisfies CreateControlTokenParams)
      setToken(created.token)
      void onCreated()
    } catch (err) {
      setError(errorMessage(err))
    } finally {
      setBusy(false)
    }
  }

  return (
    <Dialog open={open} onOpenChange={(next) => !busy && onOpenChange(next)}>
      {/* A stray click must not close it while the token is shown. */}
      <DialogContent onInteractOutside={(event) => token !== null && event.preventDefault()}>
        {token !== null ? (
          <>
            <DialogHeader>
              <DialogTitle>Copy the token now</DialogTitle>
              <DialogDescription>
                It is shown only once. Enter it in the other app, together with the address.
              </DialogDescription>
            </DialogHeader>
            <CopyableCode value={token} />
            <DialogFooter>
              <Button size="default" onClick={() => onOpenChange(false)}>
                Done
              </Button>
            </DialogFooter>
          </>
        ) : (
          <form onSubmit={(event) => void create(event)} className="contents">
            <DialogHeader>
              <DialogTitle>Create access token</DialogTitle>
              <DialogDescription>Whoever holds the token can do what it allows. Treat it like a password.</DialogDescription>
            </DialogHeader>
            <div className="space-y-4">
              <div className="space-y-2">
                <Label htmlFor="control-token-name">Name</Label>
                <Input
                  id="control-token-name"
                  value={name}
                  autoFocus
                  placeholder="Laptop"
                  onChange={(event) => setName(event.target.value)}
                />
              </div>
              <RadioGroup value={preset} onValueChange={(value) => setPreset(value as GrantPreset)} aria-label="Access">
                {PRESETS.map((option) => (
                  <label key={option.id} className="flex cursor-pointer items-start gap-2 text-sm">
                    <RadioGroupItem value={option.id} className="mt-0.5" />
                    <span>
                      {option.label}
                      <span className="block text-xs text-muted-foreground">{option.description}</span>
                    </span>
                  </label>
                ))}
              </RadioGroup>
              {preset === "custom" && (
                <div className="space-y-2 rounded-md border p-3">
                  {CONTROL_GRANTS.map((grant) => (
                    <label key={grant.id} className="flex items-start gap-2 text-sm">
                      <Checkbox
                        className="mt-0.5"
                        disabled={grant.id === "read"}
                        checked={grant.id === "read" || custom.includes(grant.id)}
                        onCheckedChange={(checked) =>
                          setCustom((current) =>
                            checked === true ? [...current, grant.id] : current.filter((id) => id !== grant.id),
                          )
                        }
                      />
                      <span>
                        {grant.label}
                        <span className="block text-xs text-muted-foreground">{grant.description}</span>
                      </span>
                    </label>
                  ))}
                </div>
              )}
              {error && (
                <p role="alert" className="break-words text-sm text-destructive">
                  {error}
                </p>
              )}
            </div>
            <DialogFooter className="gap-2">
              <Button type="button" variant="outline" size="default" disabled={busy} onClick={() => onOpenChange(false)}>
                Cancel
              </Button>
              <Button type="submit" size="default" disabled={busy || !name.trim()}>
                {busy && <Loader2 className="mr-2 h-4 w-4 animate-spin" />}
                Create token
              </Button>
            </DialogFooter>
          </form>
        )}
      </DialogContent>
    </Dialog>
  )
}
