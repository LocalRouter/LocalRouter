import { useEffect, useId, useState } from "react"
import { invoke } from "@tauri-apps/api/core"
import { Button } from "@/components/ui/Button"
import { Input } from "@/components/ui/Input"
import { useServerConnection } from "@/hooks/useServerConnection"
import { phoneApp } from "@/lib/host"
import { signInReturnPort } from "@/lib/sign-in"
import type { AwaitOAuthSignInParams, OAuthCallbackAnswer, OAuthRelayCallbackParams } from "@/types/tauri-commands"
import { errorMessage } from "@/utils/errors"

/**
 * Completes a browser sign-in when the server is on another machine. The
 * sign-in ends by sending the browser to a port of this machine: the app
 * listens there and passes the answer on. Where it cannot, the user pastes the
 * address the browser ended at.
 *
 * Render it as soon as the sign-in's address is known. Shows nothing when the
 * server is on this machine.
 */
export function SignInReturn({ authUrl }: { authUrl: string | null | undefined }) {
  const { sameMachine, serverName } = useServerConnection()
  // iOS stops this app, and with it its server, while the browser is open.
  const mayMissReturn = !sameMachine || phoneApp() === "ios"
  const needed = mayMissReturn && !!authUrl && signInReturnPort(authUrl) !== null
  const [listening, setListening] = useState<boolean | null>(null)
  const [address, setAddress] = useState("")
  const [sending, setSending] = useState(false)
  const [sent, setSent] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const inputId = useId()

  useEffect(() => {
    if (!needed || !authUrl) return
    let live = true
    setListening(null)
    setSent(false)
    setError(null)
    setAddress("")
    // The server on this phone already listens there.
    if (sameMachine) return
    invoke<boolean>("await_oauth_sign_in", { authUrl } satisfies AwaitOAuthSignInParams)
      .catch((e) => {
        console.error("Failed to prepare for the browser's return:", e)
        return false
      })
      .then((ready) => {
        if (live) setListening(ready)
      })
    return () => {
      live = false
    }
  }, [needed, authUrl, sameMachine])

  if (!needed) return null

  const submit = async () => {
    setSending(true)
    setError(null)
    try {
      const answer = await invoke<OAuthCallbackAnswer>("oauth_relay_callback", {
        callbackUrl: address.trim(),
      } satisfies OAuthRelayCallbackParams)
      if (answer.status < 400) setSent(true)
      else setError("The sign-in did not accept this address. Start it again and copy the whole address.")
    } catch (e) {
      setError(errorMessage(e, "The address could not be passed on"))
    } finally {
      setSending(false)
    }
  }

  return (
    <div className="space-y-2 rounded border bg-background p-3 text-left text-xs">
      <label htmlFor={inputId} className="block text-muted-foreground">
        {sameMachine
          ? "If your browser shows an error page after signing in, copy the address of that page and paste it here. iOS may have paused LocalRouter meanwhile:"
          : listening === false
          ? `LocalRouter runs on ${serverName}, so your browser cannot return to it by itself. After signing in it shows an error page. Paste the address of that page here:`
          : `If your browser shows an error page after signing in, paste the address of that page here to pass it on to ${serverName}:`}
      </label>
      <div className="flex gap-2">
        <Input
          id={inputId}
          value={address}
          onChange={(e) => setAddress(e.target.value)}
          onKeyDown={(e) => {
            if (e.key !== "Enter") return
            // It may be inside a form.
            e.preventDefault()
            if (address.trim() && !sending) void submit()
          }}
          placeholder="http://localhost:…"
          autoComplete="off"
          spellCheck={false}
          className="h-8 font-mono text-xs"
        />
        <Button type="button" size="sm" variant="secondary" disabled={!address.trim() || sending} onClick={submit}>
          Continue
        </Button>
      </div>
      {sent && <p className="text-muted-foreground">Passed on. Waiting for {serverName} to finish signing in…</p>}
      {error && <p role="alert" className="text-destructive">{error}</p>}
    </div>
  )
}
