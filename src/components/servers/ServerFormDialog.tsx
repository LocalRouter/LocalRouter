import { thisDevice } from "@/lib/host"
import { useState, useSyncExternalStore, type FormEvent } from "react"
import { invoke } from "@tauri-apps/api/core"
import { toast } from "sonner"
import { AlertTriangle, CheckCircle2, Loader2, ShieldQuestion } from "lucide-react"
import { Alert, AlertDescription } from "@/components/ui/alert"
import { Button } from "@/components/ui/Button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { Input } from "@/components/ui/Input"
import { Label } from "@/components/ui/label"
import { serverConnection, useServerConnection } from "@/hooks/useServerConnection"
import { grantsLabel, type ServerFormTarget } from "@/lib/server-connection"
import { isUnencryptedRemote, ServerForm } from "@/lib/server-form"
import type { AddServerParams, ServerEntry, ServerProbe, TestServerParams, UpdateServerParams } from "@/types/tauri-commands"

function createForm(target: ServerFormTarget) {
  return new ServerForm(
    {
      test: (params) => invoke<ServerProbe>("test_server", { ...params } satisfies TestServerParams),
      add: (params) => invoke<ServerEntry>("add_server", { ...params } satisfies AddServerParams),
      update: (params) => invoke<void>("update_server", { ...params } satisfies UpdateServerParams),
    },
    target.mode === "edit" ? target.server : null,
  )
}

/** Adds or edits a server; opened through `serverConnection.openForm`. */
export function ServerFormDialog() {
  const { form: target } = useServerConnection()
  // Keeps the content in place while the dialog closes.
  const [form, setForm] = useState<ServerForm | null>(null)

  const [shownFor, setShownFor] = useState<typeof target>(null)
  // While rendering, so that the form of last time is never shown again. It
  // stays while the dialog closes.
  if (target && target !== shownFor) {
    setShownFor(target)
    setForm(createForm(target))
  }

  return (
    <Dialog open={target !== null} onOpenChange={(open) => !open && serverConnection.closeForm()}>
      <DialogContent>{form && <ServerFormContent form={form} />}</DialogContent>
    </Dialog>
  )
}

function ServerFormContent({ form }: { form: ServerForm }) {
  const state = useSyncExternalStore(form.subscribe, form.getSnapshot)
  const { values, step, busy, error, probe, offeredFingerprint, fingerprintChanged } = state
  const editing = form.server
  const local = editing?.kind === "local"

  const save = async () => {
    const saved = await form.save()
    if (saved === false) return
    serverConnection.closeForm()
    void serverConnection.refresh()
    if (typeof saved === "object") {
      toast.success(`${saved.name} added`, {
        action: { label: "Switch to it", onClick: () => void serverConnection.requestSwitch(saved) },
      })
    } else {
      toast.success("Server updated")
    }
  }

  const submit = (event: FormEvent) => {
    event.preventDefault()
    if (step === "fingerprint") void form.confirmFingerprint()
    else if (form.canSave) void save()
    else if (form.canTest && !local) void form.test()
  }

  if (step === "fingerprint") {
    return (
      <form onSubmit={submit} className="contents">
        <DialogHeader>
          <DialogTitle>Check the server’s certificate</DialogTitle>
          <DialogDescription>
            This server signed its own certificate, so nobody vouches for it yet. Your access token has not been sent.
          </DialogDescription>
        </DialogHeader>
        {fingerprintChanged && (
          <Alert variant="destructive">
            <AlertTriangle className="h-4 w-4" />
            <AlertDescription className="text-xs">
              This is not the certificate you trusted before. Continue only if it was replaced on the server; otherwise
              something may be intercepting the connection.
            </AlertDescription>
          </Alert>
        )}
        <div className="space-y-2">
          <p className="flex items-center gap-2 text-sm font-medium">
            <ShieldQuestion className="h-4 w-4" />
            SHA-256 fingerprint
          </p>
          <code className="block break-all rounded-md bg-muted p-3 font-mono text-xs" data-testid="offered-fingerprint">
            {offeredFingerprint}
          </code>
          <p className="text-xs text-muted-foreground">
            Compare it with the one shown on the server, under Settings &gt; Servers &gt; Remote control or in the
            server’s startup log. They must match exactly.
          </p>
        </div>
        <DialogFooter className="gap-2">
          <Button type="button" variant="outline" size="default" disabled={busy !== null} onClick={() => form.back()}>
            They differ, go back
          </Button>
          <Button type="submit" size="default" disabled={busy !== null}>
            {busy && <Loader2 className="mr-2 h-4 w-4 animate-spin" />}
            They match, continue
          </Button>
        </DialogFooter>
      </form>
    )
  }

  return (
    <form onSubmit={submit} className="contents">
      <DialogHeader>
        <DialogTitle>{editing ? `Edit ${editing.name}` : "Add server"}</DialogTitle>
        <DialogDescription>
          {local
            ? `This server runs on this ${thisDevice()}. The app reads its address and token by itself.`
            : "Control a LocalRouter server on another machine. Turn on remote control there and create a token first."}
        </DialogDescription>
      </DialogHeader>
      <div className="space-y-4">
        {!local && (
          <>
            <div className="space-y-2">
              <Label htmlFor="server-url">Address</Label>
              <Input
                id="server-url"
                value={values.url}
                placeholder="https://192.168.1.20:3625"
                autoFocus={!editing}
                autoCapitalize="none"
                autoCorrect="off"
                spellCheck={false}
                disabled={busy !== null}
                onChange={(event) => form.setValues({ url: event.target.value })}
              />
              {isUnencryptedRemote(values.url) && (
                <p className="text-xs text-destructive">
                  This address is not encrypted: anyone on the network could read the token. Use https:// instead.
                </p>
              )}
            </div>
            <div className="space-y-2">
              <Label htmlFor="server-token">Access token</Label>
              <Input
                id="server-token"
                type="password"
                autoComplete="off"
                value={values.token}
                placeholder={editing ? "Leave empty to keep the current token" : "Created on the server"}
                disabled={busy !== null}
                onChange={(event) => form.setValues({ token: event.target.value })}
              />
            </div>
          </>
        )}
        <div className="space-y-2">
          <Label htmlFor="server-name">Name</Label>
          <Input
            id="server-name"
            value={values.name}
            placeholder={editing ? undefined : "Uses the server’s own name when empty"}
            autoFocus={!!editing}
            disabled={busy !== null}
            onChange={(event) => form.setValues({ name: event.target.value })}
          />
        </div>
        {step === "verified" && probe && (
          <div role="status" className="flex items-start gap-2 rounded-md border border-green-600/30 bg-green-500/10 p-3 text-xs">
            <CheckCircle2 className="mt-px h-4 w-4 shrink-0 text-green-600 dark:text-green-500" />
            <div className="min-w-0">
              <p className="font-medium">Connected to {probe.name || values.url}</p>
              <p className="text-muted-foreground">
                LocalRouter {probe.version}
                {probe.os && ` · ${probe.os}`} · {grantsLabel(probe.grants)}
              </p>
            </div>
          </div>
        )}
        {error && (
          <p role="alert" className="break-words text-sm text-destructive">
            {error}
          </p>
        )}
      </div>
      <DialogFooter className="gap-2">
        <Button type="button" variant="outline" size="default" onClick={() => serverConnection.closeForm()}>
          Cancel
        </Button>
        {!local && step !== "verified" && (
          <Button
            type={form.canSave ? "button" : "submit"}
            variant={form.canSave ? "outline" : "default"}
            size="default"
            disabled={!form.canTest}
            onClick={form.canSave ? () => void form.test() : undefined}
          >
            {busy === "testing" && <Loader2 className="mr-2 h-4 w-4 animate-spin" />}
            {busy === "testing" ? "Connecting…" : "Test connection"}
          </Button>
        )}
        {(local || step === "verified" || form.canSave || busy === "saving") && (
          <Button type="submit" size="default" disabled={!form.canSave}>
            {busy === "saving" && <Loader2 className="mr-2 h-4 w-4 animate-spin" />}
            {editing ? "Save" : "Add server"}
          </Button>
        )}
      </DialogFooter>
    </form>
  )
}
