import { useState, type FormEvent } from "react"
import { invoke } from "@tauri-apps/api/core"
import { ExternalLink, Loader2, RefreshCw } from "lucide-react"
import { Button } from "@/components/ui/Button"
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog"
import { Input } from "@/components/ui/Input"
import { Label } from "@/components/ui/label"
import type { CreatePasswordManagerParams, PasswordManagerInfo, PasswordManagerKind } from "@/types/tauri-commands"
import { openLink } from "@/lib/open-link"
import { errorMessage } from "@/utils/errors"
import { missingFields, startValues } from "@/utils/password-managers"
import { FormFields } from "./FormFields"

/** How to get the program a password manager needs. */
export function InstallHelp({ kind, onCheck }: { kind: PasswordManagerKind; onCheck: () => void }) {
  return (
    <div className="space-y-3 rounded-md border border-amber-500/40 p-3 text-sm">
      <p>
        {kind.name} needs its official program <code className="text-xs">{kind.program}</code> on the computer LocalRouter runs on. {kind.install}
      </p>
      <div className="flex flex-wrap gap-2">
        <Button type="button" variant="outline" size="sm" onClick={() => void openLink(kind.install_url)}>
          <ExternalLink className="h-3.5 w-3.5 mr-1.5" />Instructions
        </Button>
        <Button type="button" variant="outline" size="sm" onClick={onCheck}>
          <RefreshCw className="h-3.5 w-3.5 mr-1.5" />Check again
        </Button>
      </div>
    </div>
  )
}

interface AddDialogProps {
  kind: PasswordManagerKind
  onCheck: () => void
  onClose: () => void
  onAdded: (manager: PasswordManagerInfo) => void
}

export function AddDialog({ kind, onCheck, onClose, onAdded }: AddDialogProps) {
  const [name, setName] = useState(kind.name)
  const [options, setOptions] = useState(() => startValues(kind.options))
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  // The program may also be somewhere else, as an option says.
  const needsProgram = !kind.installed && !options.program?.trim()

  const submit = async (event: FormEvent) => {
    event.preventDefault()
    setBusy(true)
    setError(null)
    try {
      onAdded(await invoke<PasswordManagerInfo>("create_password_manager", {
        kind: kind.id, name, options,
      } satisfies CreatePasswordManagerParams))
    } catch (error) {
      setError(errorMessage(error))
      setBusy(false)
    }
  }

  return (
    <Dialog open onOpenChange={(open) => { if (!open && !busy) onClose() }}>
      <DialogContent>
        <form className="space-y-4" onSubmit={submit}>
          <DialogHeader>
            <DialogTitle>Connect {kind.name}</DialogTitle>
            <DialogDescription>{kind.description} You sign in, or unlock it, in the next step.</DialogDescription>
          </DialogHeader>
          {needsProgram && <InstallHelp kind={kind} onCheck={onCheck} />}
          <div className="space-y-1.5">
            <Label htmlFor="password-manager-name">Name</Label>
            <Input id="password-manager-name" value={name} disabled={busy} onChange={(event) => setName(event.target.value)} />
            <p className="text-xs text-muted-foreground">Clients see it in the names of the tools.</p>
          </div>
          <FormFields id="add" fields={kind.options} values={options} disabled={busy} onChange={setOptions} />
          {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
          <DialogFooter>
            <Button type="button" variant="ghost" disabled={busy} onClick={onClose}>Cancel</Button>
            <Button type="submit" disabled={busy || needsProgram || !name.trim() || missingFields(kind.options, options).length > 0}>
              {busy && <Loader2 className="h-4 w-4 mr-2 animate-spin" />}Connect
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
