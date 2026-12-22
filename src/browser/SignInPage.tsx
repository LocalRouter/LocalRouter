import { useState, type FormEvent } from "react"
import { Loader2 } from "lucide-react"
import { Logo } from "@/components/Logo"
import { Button } from "@/components/ui/Button"
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/Card"
import { Checkbox } from "@/components/ui/checkbox"
import { Input } from "@/components/ui/Input"
import { Label } from "@/components/ui/label"

interface SignInPageProps {
  notice: string | null
  /** Rejects with the reason when the token does not work. */
  onSubmit: (token: string, remember: boolean) => Promise<void>
}

/** Asks for the access token of the server this page came from. */
export function SignInPage({ notice, onSubmit }: SignInPageProps) {
  const [token, setToken] = useState("")
  const [remember, setRemember] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(notice)

  const submit = async (event: FormEvent) => {
    event.preventDefault()
    setBusy(true)
    setError(null)
    try {
      await onSubmit(token.trim(), remember)
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e))
      setBusy(false)
    }
  }

  return (
    <main className="flex min-h-screen items-center justify-center bg-background p-4 text-foreground">
      <Card className="w-full max-w-sm">
        <CardHeader>
          <Logo className="mb-2 h-10 w-10" />
          <CardTitle className="text-lg">LocalRouter</CardTitle>
          <CardDescription>Enter an access token to control the server at {location.host}.</CardDescription>
        </CardHeader>
        <CardContent>
          <form onSubmit={submit} className="space-y-4">
            <div className="space-y-1.5">
              <Label htmlFor="access-token">Access token</Label>
              <Input
                id="access-token"
                type="password"
                value={token}
                onChange={(e) => setToken(e.target.value)}
                placeholder="lrc-…"
                autoComplete="current-password"
                autoFocus
              />
              <p className="text-xs text-muted-foreground">
                Create one on the server with <code>localrouterd token create &lt;name&gt;</code>, or in the LocalRouter
                app under Settings → Servers.
              </p>
            </div>
            <div className="flex items-center gap-2">
              <Checkbox id="remember" checked={remember} onCheckedChange={(checked) => setRemember(checked === true)} />
              <Label htmlFor="remember" className="text-sm font-normal">
                Keep me signed in on this browser
              </Label>
            </div>
            {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
            <Button type="submit" className="w-full" disabled={busy || !token.trim()}>
              {busy && <Loader2 className="mr-2 h-4 w-4 animate-spin" />}
              Continue
            </Button>
          </form>
        </CardContent>
      </Card>
    </main>
  )
}
