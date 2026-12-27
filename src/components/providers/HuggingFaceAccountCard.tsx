import { useEffect, useState, useSyncExternalStore } from "react"
import { invoke } from "@tauri-apps/api/core"
import { openLink } from "@/lib/open-link"
import { toast } from "sonner"
import { SignInReturn } from "@/components/servers/SignInReturn"
import { MachineName } from "@/components/servers/ServerHostNotice"
import { ExternalLink, Eye, EyeOff, KeyRound, Loader2, LogIn, LogOut, UserCheck } from "lucide-react"
import { Badge } from "@/components/ui/Badge"
import { Button } from "@/components/ui/Button"
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/Card"
import { Input } from "@/components/ui/Input"
import { createHfAccountStore, SIGNED_OUT } from "@/utils/hf-account"
import type {
  HfAccount,
  HfSignInStart,
  HfSignInStatus,
  LocalModelsHfSetTokenParams,
  LocalModelsHfSignInFlowParams,
} from "@/types/tauri-commands"

const TOKENS_URL = "https://huggingface.co/settings/tokens"

const store = createHfAccountStore(
  {
    account: () => invoke<HfAccount>("local_models_hf_account"),
    startSignIn: () => invoke<HfSignInStart>("local_models_hf_sign_in"),
    pollSignIn: (flowId) =>
      invoke<HfSignInStatus>("local_models_hf_sign_in_poll", { flowId } satisfies LocalModelsHfSignInFlowParams),
    cancelSignIn: (flowId) =>
      invoke("local_models_hf_sign_in_cancel", { flowId } satisfies LocalModelsHfSignInFlowParams),
    openBrowser: openLink,
  },
  {
    onSignedIn: (account) =>
      toast.success(account.username ? `Signed in to Hugging Face as ${account.username}` : "Signed in to Hugging Face"),
    onError: (message) => toast.error(message),
  },
)

/** The account may change elsewhere: each card that opens asks for it again. */
function useHfAccount() {
  useEffect(() => void store.check(), [])
  return useSyncExternalStore(store.subscribe, store.get, store.get)
}

function formatExpiry(unixSecs: number): string {
  return new Date(unixSecs * 1000).toLocaleString()
}

interface HuggingFaceAccountCardProps {
  /** Why this provider needs an account. */
  description?: string
}

/** Hugging Face sign-in: browser OAuth or a pasted access token. */
export function HuggingFaceAccountCard({ description }: HuggingFaceAccountCardProps) {
  const { account, checkFailed, signIn } = useHfAccount()
  const [showToken, setShowToken] = useState(false)
  const [tokenVisible, setTokenVisible] = useState(false)
  const [token, setToken] = useState("")
  const [saving, setSaving] = useState(false)
  const [checking, setChecking] = useState(false)

  const checkAgain = async () => {
    setChecking(true)
    await store.check()
    setChecking(false)
  }

  const saveToken = async () => {
    setSaving(true)
    try {
      const acct = await invoke<HfAccount>("local_models_hf_set_token", {
        token: token.trim(),
      } satisfies LocalModelsHfSetTokenParams)
      store.publish(acct)
      setToken("")
      setShowToken(false)
      toast.success(acct.username ? `Token saved for ${acct.username}` : "Token saved")
    } catch (err) {
      toast.error(`${err}`)
    } finally {
      setSaving(false)
    }
  }

  const signOut = async () => {
    try {
      await invoke("local_models_hf_sign_out")
      store.publish(SIGNED_OUT)
      toast.success("Signed out of Hugging Face")
    } catch (err) {
      toast.error(`Could not sign out: ${err}`)
    }
  }

  return (
    <Card>
      <CardHeader>
        <CardTitle className="text-base">Hugging Face account</CardTitle>
        <CardDescription>
          {description ??
            "Optional. Needed for gated models (Llama, Gemma, …) and raises download rate limits. Shared by all Local Embedded providers."}
        </CardDescription>
      </CardHeader>
      <CardContent className="space-y-3">
        {checkFailed && (
          <div role="alert" className="flex flex-wrap items-center gap-2 text-sm text-destructive">
            <span>Could not check the account.</span>
            <Button variant="outline" size="sm" onClick={checkAgain} disabled={checking}>
              {checking && <Loader2 className="mr-1 h-4 w-4 animate-spin" />}
              Try again
            </Button>
          </div>
        )}
        {account === null ? !checkFailed && (
          <div className="flex items-center gap-2 text-sm text-muted-foreground">
            <Loader2 className="h-4 w-4 animate-spin" /> Checking…
          </div>
        ) : account.signed_in ? (
          <div className="flex flex-wrap items-center gap-2 text-sm">
            <UserCheck className="h-4 w-4 text-green-600" />
            <span>
              Signed in{account.username ? <> as <span className="font-medium">{account.username}</span></> : null}
            </span>
            <Badge variant="secondary">
              {account.method === "oauth" ? "Hugging Face sign-in" : "Access token"}
            </Badge>
            {account.method === "oauth" && account.expires_at != null && (
              <span className="text-xs text-muted-foreground">
                renews after {formatExpiry(account.expires_at)}
              </span>
            )}
            <Button variant="outline" size="sm" className="ml-auto" onClick={signOut}>
              <LogOut className="mr-1 h-4 w-4" />
              Sign out
            </Button>
          </div>
        ) : (
          <div className="space-y-3">
            <div className="flex flex-wrap items-center gap-2">
              {signIn ? (
                <>
                  <span className="flex items-center gap-2 text-sm text-muted-foreground">
                    <Loader2 className="h-4 w-4 animate-spin" />
                    Finish signing in in your browser…
                  </span>
                  <Button variant="outline" size="sm" onClick={() => void store.cancelSignIn()}>
                    Cancel
                  </Button>
                </>
              ) : (
                <>
                  <Button size="sm" onClick={() => void store.signIn()}>
                    <LogIn className="mr-1 h-4 w-4" />
                    Sign in with Hugging Face
                  </Button>
                  <Button variant="outline" size="sm" onClick={() => setShowToken((v) => !v)}>
                    <KeyRound className="mr-1 h-4 w-4" />
                    Use an access token
                  </Button>
                </>
              )}
            </div>
            {signIn && <SignInReturn authUrl={signIn.auth_url} />}
            {showToken && !signIn && (
              <div className="space-y-2">
                <div className="flex items-center gap-2">
                  <div className="relative flex-1">
                    <Input
                      type={tokenVisible ? "text" : "password"}
                      placeholder="hf_…"
                      value={token}
                      autoComplete="off"
                      spellCheck={false}
                      onChange={(e) => setToken(e.target.value)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter" && token.trim()) saveToken()
                      }}
                      aria-label="Hugging Face access token"
                    />
                    <button
                      type="button"
                      className="absolute right-2 top-1/2 -translate-y-1/2 text-muted-foreground"
                      onClick={() => setTokenVisible((v) => !v)}
                      aria-label={tokenVisible ? "Hide token" : "Show token"}
                    >
                      {tokenVisible ? <EyeOff className="h-4 w-4" /> : <Eye className="h-4 w-4" />}
                    </button>
                  </div>
                  <Button size="sm" onClick={saveToken} disabled={!token.trim() || saving}>
                    {saving && <Loader2 className="mr-1 h-4 w-4 animate-spin" />}
                    Save
                  </Button>
                </div>
                <p className="text-xs text-muted-foreground">
                  Create a fine-grained token with read access to public gated repositories at{" "}
                  <button
                    type="button"
                    className="inline-flex items-center gap-1 underline-offset-2 hover:underline"
                    onClick={() => openLink(TOKENS_URL)}
                  >
                    huggingface.co/settings/tokens <ExternalLink className="h-3 w-3" />
                  </button>
                  . The token is stored in <MachineName local="your system keychain" remote={(name) => `the keychain of ${name}`} />.
                </p>
              </div>
            )}
          </div>
        )}
      </CardContent>
    </Card>
  )
}
