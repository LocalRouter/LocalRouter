import { useEffect, useState, type FormEvent } from "react"
import { invoke } from "@tauri-apps/api/core"
import { toast } from "sonner"
import { Loader2, Trash2 } from "lucide-react"
import { ServiceIcon } from "@/components/ServiceIcon"
import { AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle } from "@/components/ui/alert-dialog"
import { Button } from "@/components/ui/Button"
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/Card"
import { Input } from "@/components/ui/Input"
import { Label } from "@/components/ui/label"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/Select"
import { Switch } from "@/components/ui/switch"
import type { PasswordManagerChanges, PasswordManagerInfo, PasswordManagerKind, PasswordManagerParams, UpdatePasswordManagerParams } from "@/types/tauri-commands"
import { errorMessage } from "@/utils/errors"
import { changesOf, lockAfter, lockChoices, lockValue, OWN_TIME, ownMinutes } from "@/utils/password-managers"
import { AccountCard } from "./AccountCard"
import { ClientAccessCard } from "./ClientAccessCard"
import { FormFields } from "./FormFields"

interface SettingProps {
  id: string
  label: string
  help?: string
  checked: boolean
  disabled?: boolean
  onChange: (checked: boolean) => void
}

function Setting({ id, label, help, checked, disabled, onChange }: SettingProps) {
  return (
    <div className="flex items-start justify-between gap-4">
      <div className="space-y-0.5">
        <Label htmlFor={id}>{label}</Label>
        {help && <p className="text-xs text-muted-foreground">{help}</p>}
      </div>
      <Switch id={id} checked={checked} disabled={disabled} onCheckedChange={onChange} />
    </div>
  )
}

interface ManagerDetailsProps {
  manager: PasswordManagerInfo
  kind: PasswordManagerKind
  onChanged: () => void
  onRemoved: () => void
  onOpenClient: (clientId: string) => void
  onOpenKnownSecrets: () => void
}

export function ManagerDetails({ manager, kind, onChanged, onRemoved, onOpenClient, onOpenKnownSecrets }: ManagerDetailsProps) {
  const [draft, setDraft] = useState<PasswordManagerChanges>(() => changesOf(manager))
  const [saving, setSaving] = useState(false)
  /** The minutes being typed, while that is chosen. */
  const [ownTime, setOwnTime] = useState<string | null>(null)
  const [removing, setRemoving] = useState(false)
  const [askRemove, setAskRemove] = useState(false)
  useEffect(() => setDraft(changesOf(manager)), [manager])

  const save = async (changes: PasswordManagerChanges) => {
    setDraft(changes)
    setSaving(true)
    try {
      await invoke<PasswordManagerInfo>("update_password_manager", { id: manager.id, changes } satisfies UpdatePasswordManagerParams)
    } catch (error) {
      toast.error("The setting was not saved", { description: errorMessage(error) })
      setDraft(changesOf(manager))
    } finally {
      setSaving(false)
      onChanged()
    }
  }
  const saveSetup = () => {
    if (JSON.stringify(draft) !== JSON.stringify(changesOf(manager))) void save(draft)
  }
  const remove = async () => {
    setRemoving(true)
    try {
      await invoke<void>("delete_password_manager", { id: manager.id } satisfies PasswordManagerParams)
      onRemoved()
    } catch (error) {
      toast.error(`${manager.name} was not removed`, { description: errorMessage(error) })
      setRemoving(false)
      setAskRemove(false)
    }
  }

  const { lock } = draft
  const setLock = (changes: Partial<typeof lock>) => void save({ ...draft, lock: { ...lock, ...changes } })
  const saveOwnTime = (event: FormEvent) => {
    event.preventDefault()
    const minutes = ownMinutes(ownTime ?? "")
    if (minutes === null) return
    setOwnTime(null)
    setLock({ after: { minutes } })
  }
  const never = lock.after === "never"
  const locksByItself = !never && lock.after !== "restart"
  return (
    <div className="space-y-4 pb-6">
      <header className="flex items-center justify-between gap-4">
        <div className="flex min-w-0 items-center gap-3">
          <ServiceIcon service={manager.type} size={32} />
          <div className="min-w-0">
            <h2 className="truncate text-xl font-bold">{manager.name}</h2>
            <p className="text-sm text-muted-foreground">Password manager · tools start with <code className="text-xs">{manager.slug}__</code></p>
          </div>
        </div>
        <Switch aria-label={`Use ${manager.name}`} checked={draft.enabled} disabled={saving} onCheckedChange={(enabled) => void save({ ...draft, enabled })} />
      </header>

      <AccountCard manager={manager} kind={kind} onCheckInstalled={onChanged} />
      <ClientAccessCard manager={manager} onOpenClient={onOpenClient} />

      <Card>
        <CardHeader><CardTitle className="text-sm">Lock the vault</CardTitle></CardHeader>
        <CardContent className="space-y-4">
          <div className="space-y-1.5">
            <Label htmlFor="lock-after">When to lock it</Label>
            <Select value={ownTime === null ? lockValue(lock.after) : OWN_TIME} disabled={saving} onValueChange={(value) => {
              if (value === OWN_TIME) return setOwnTime("")
              setOwnTime(null)
              setLock({ after: lockAfter(value) })
            }}>
              <SelectTrigger id="lock-after" className="max-w-xs"><SelectValue /></SelectTrigger>
              <SelectContent>
                {lockChoices(lock.after).map(([value, label]) => <SelectItem key={value} value={value}>{label}</SelectItem>)}
              </SelectContent>
            </Select>
            {ownTime !== null && (
              <form className="flex items-center gap-2" onSubmit={saveOwnTime}>
                <Input type="number" min={1} max={1440} className="w-24" aria-label="Minutes" autoFocus value={ownTime} disabled={saving} onChange={(event) => setOwnTime(event.target.value)} />
                <span className="text-sm">minutes</span>
                <Button type="submit" size="sm" variant="outline" disabled={saving || ownMinutes(ownTime) === null}>Set</Button>
              </form>
            )}
            <p className="text-xs text-muted-foreground">
              {never
                ? "It stays unlocked after a restart too. What is needed for that is kept in the credential store of the system."
                : lock.after === "restart"
                ? "Once unlocked, it stays so until LocalRouter restarts or you lock it here."
                : "Counted from the last use. Until then, clients with access can read items without anyone unlocking it again."}
            </p>
            {kind.lock_note && <p className="text-xs text-amber-600 dark:text-amber-400">{kind.lock_note}</p>}
          </div>
          {locksByItself && (
            <>
              <Setting id="lock-screen" label="When the screen is locked" checked={lock.on_screen_lock} disabled={saving} onChange={(on_screen_lock) => setLock({ on_screen_lock })} />
              <Setting id="lock-sleep" label="When the computer sleeps" checked={lock.on_sleep} disabled={saving} onChange={(on_sleep) => setLock({ on_sleep })} />
              <Setting id="lock-idle" label="When the computer was not used for 5 minutes" checked={lock.on_idle} disabled={saving} onChange={(on_idle) => setLock({ on_idle })} />
            </>
          )}
        </CardContent>
      </Card>

      <Card>
        <CardHeader><CardTitle className="text-sm">Protection</CardTitle></CardHeader>
        <CardContent className="space-y-4">
          <p className="text-sm text-muted-foreground">
            Clients and models only ever get a reference in place of a password. LocalRouter puts the password in when the model uses the reference, such as in a file it writes, a command, or a tool of another MCP server. Every password that was read once stays redacted for good.{" "}
            <button type="button" className="underline hover:text-foreground" onClick={onOpenKnownSecrets}>See what is always redacted</button>
          </p>
          <Setting
            id="protect-all"
            label="Redact every password of this vault"
            help="Also those that no client has read, for example when one is in a file the model sees. They are added the next time the vault is unlocked. LocalRouter keeps a keyed fingerprint of each, not the password."
            checked={draft.protect_all}
            disabled={saving}
            onChange={(protect_all) => void save({ ...draft, protect_all })}
          />
          <Setting
            id="ask-before-use"
            label="Ask before a password is used"
            help="You are asked each time before the password replaces its reference. Useful for models that read content of others, which could tell them to send a reference somewhere."
            checked={draft.ask_before_use}
            disabled={saving}
            onChange={(ask_before_use) => void save({ ...draft, ask_before_use })}
          />
        </CardContent>
      </Card>

      <Card>
        <CardHeader><CardTitle className="text-sm">Setup</CardTitle></CardHeader>
        <CardContent className="space-y-4">
          <div className="space-y-1.5">
            <Label htmlFor="manager-name">Name</Label>
            <Input id="manager-name" value={draft.name} disabled={saving} onChange={(event) => setDraft({ ...draft, name: event.target.value })} />
          </div>
          <FormFields id="setup" fields={kind.options} values={draft.options} disabled={saving} onChange={(options) => setDraft({ ...draft, options })} />
          <div className="flex flex-wrap justify-between gap-2">
            <Button size="sm" disabled={saving || !draft.name.trim() || JSON.stringify(draft) === JSON.stringify(changesOf(manager))} onClick={saveSetup}>
              {saving && <Loader2 className="h-4 w-4 mr-2 animate-spin" />}Save
            </Button>
            <Button variant="outline" size="sm" className="text-destructive" disabled={saving} onClick={() => setAskRemove(true)}>
              <Trash2 className="h-4 w-4 mr-2" />Remove
            </Button>
          </div>
        </CardContent>
      </Card>

      <AlertDialog open={askRemove} onOpenChange={(open) => { if (!removing) setAskRemove(open) }}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Remove {manager.name}?</AlertDialogTitle>
            <AlertDialogDescription>
              Clients can no longer use it, and a sign-in of its own is signed out. Nothing changes in the vault. Passwords that were read stay redacted: they may still be in files and conversations.
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel disabled={removing}>Cancel</AlertDialogCancel>
            <AlertDialogAction className="bg-destructive text-destructive-foreground hover:bg-destructive/90" disabled={removing} onClick={(event) => { event.preventDefault(); void remove() }}>
              {removing && <Loader2 className="h-4 w-4 mr-2 animate-spin" />}Remove
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </div>
  )
}
