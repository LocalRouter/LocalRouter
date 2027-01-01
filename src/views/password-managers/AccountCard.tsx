import { useCallback, useEffect, useState, type FormEvent } from "react"
import { invoke } from "@tauri-apps/api/core"
import { Fingerprint, Loader2, Lock, LogOut } from "lucide-react"
import { Button } from "@/components/ui/Button"
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/Card"
import { Input } from "@/components/ui/Input"
import { listenSafe } from "@/hooks/useTauriListener"
import type { ContinuePasswordManagerUnlockParams, PasswordManagerForm, PasswordManagerInfo, PasswordManagerKind, PasswordManagerParams, PasswordManagerSignInStep, PasswordManagerStatus, UnlockPasswordManagerParams } from "@/types/tauri-commands"
import { errorMessage } from "@/utils/errors"
import { statusText } from "@/utils/password-managers"
import { InstallHelp } from "./InstallHelp"
import { NextStep } from "./NextStep"
import { SignIn } from "./SignIn"

interface AccountCardProps {
  manager: PasswordManagerInfo
  kind: PasswordManagerKind
  onCheckInstalled: () => void
}

/** Who is signed in, and the lock. */
export function AccountCard({ manager, kind, onCheckInstalled }: AccountCardProps) {
  const { id } = manager
  const [status, setStatus] = useState<PasswordManagerStatus | null>(null)
  const [password, setPassword] = useState("")
  const [busy, setBusy] = useState<"app" | "password" | "lock" | "sign_out" | null>(null)
  const [error, setError] = useState<string | null>(null)
  /** What it asks for after the password, such as a code. */
  const [more, setMore] = useState<PasswordManagerForm | null>(null)

  const load = useCallback(async () => {
    try {
      setStatus(await invoke<PasswordManagerStatus>("get_password_manager_status", { id } satisfies PasswordManagerParams))
    } catch (error) {
      setError(errorMessage(error))
    }
  }, [id])
  useEffect(() => {
    void load()
    const listener = listenSafe("password-managers-changed", () => void load())
    return () => listener.cleanup()
  }, [load, manager.enabled, manager.lock, manager.options])
  const unlocked = status?.state === "unlocked"
  useEffect(() => {
    if (!unlocked) return
    const timer = setInterval(() => void load(), 30_000)
    return () => clearInterval(timer)
  }, [unlocked, load])

  const run = async (what: NonNullable<typeof busy>, work: () => Promise<void>) => {
    setBusy(what)
    setError(null)
    try {
      await work()
      setPassword("")
    } catch (error) {
      setError(errorMessage(error))
    } finally {
      setBusy(null)
      void load()
    }
  }
  const unlock = (password: string | null) =>
    run(password === null ? "app" : "password", async () => {
      const next = await invoke<PasswordManagerSignInStep | null>("unlock_password_manager", { id, password } satisfies UnlockPasswordManagerParams)
      // Older servers answer nothing.
      if (next?.step === "form") setMore(next)
    })
  const ended = (error: string | null) => {
    setMore(null)
    setError(error)
    void load()
  }
  const submit = (event: FormEvent) => {
    event.preventDefault()
    if (password) void unlock(password)
  }

  const state = status?.state
  const signedIn = state === "locked" || state === "unlocked"
  return (
    <Card>
      <CardHeader>
        <CardTitle className="text-sm">Account</CardTitle>
      </CardHeader>
      <CardContent className="space-y-4">
        {!status && !error && <p className="flex items-center gap-2 text-sm text-muted-foreground"><Loader2 className="h-4 w-4 animate-spin" />Loading…</p>}
        {status && (
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div className="min-w-0" role="status">
              <p className="text-sm font-medium">{statusText(status)}</p>
              {signedIn && (
                <p className="text-xs text-muted-foreground break-all">
                  {[status.account.name, status.account.server].filter(Boolean).join(" · ")}
                </p>
              )}
              {status.problem && <p className="text-sm text-destructive break-words">{status.problem}</p>}
            </div>
            <div className="flex gap-2">
              {unlocked && (
                <Button variant="outline" size="sm" disabled={busy !== null} onClick={() => void run("lock", () => invoke<void>("lock_password_manager", { id } satisfies PasswordManagerParams))}>
                  <Lock className="h-3.5 w-3.5 mr-1.5" />Lock now
                </Button>
              )}
              {signedIn && kind.sign_in.length > 0 && (
                <Button variant="ghost" size="sm" disabled={busy !== null} onClick={() => void run("sign_out", () => invoke<void>("password_manager_sign_out", { id } satisfies PasswordManagerParams))}>
                  <LogOut className="h-3.5 w-3.5 mr-1.5" />Sign out
                </Button>
              )}
            </div>
          </div>
        )}
        {state === "not_installed" && <InstallHelp kind={kind} onCheck={() => { onCheckInstalled(); void load() }} />}
        {state === "signed_out" && manager.enabled && <SignIn id={id} kind={kind} onDone={() => void load()} />}
        {state === "locked" && manager.enabled && more && (
          <NextStep
            id={id}
            form={more}
            label={`Unlock ${manager.name}`}
            send={(form, values) => invoke<PasswordManagerSignInStep>("continue_password_manager_unlock", { id, form, values } satisfies ContinuePasswordManagerUnlockParams)}
            onDone={() => ended(null)}
            onEnded={ended}
          />
        )}
        {status?.state === "locked" && manager.enabled && !more && (
          <form className="flex flex-wrap items-center gap-2" onSubmit={submit}>
            {status.app && kind.app_unlock && (
              <Button type="button" variant="outline" disabled={busy !== null} onClick={() => void unlock(null)}>
                {busy === "app" ? <Loader2 className="h-4 w-4 mr-2 animate-spin" /> : <Fingerprint className="h-4 w-4 mr-2" />}
                Unlock with {kind.app_unlock}
              </Button>
            )}
            {status.password && (
              <>
                <Input
                  type="password"
                  className="w-60"
                  aria-label={status.password}
                  placeholder={status.password}
                  autoComplete="off"
                  value={password}
                  disabled={busy !== null}
                  onChange={(event) => setPassword(event.target.value)}
                />
                <Button type="submit" disabled={busy !== null || !password}>
                  {busy === "password" && <Loader2 className="h-4 w-4 mr-2 animate-spin" />}Unlock
                </Button>
              </>
            )}
          </form>
        )}
        {error && <p role="alert" className="text-sm text-destructive break-words">{error}</p>}
      </CardContent>
    </Card>
  )
}
