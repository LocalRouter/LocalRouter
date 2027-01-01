import { useEffect, useRef, useState, type FormEvent } from "react"
import { invoke } from "@tauri-apps/api/core"
import { ExternalLink, Loader2 } from "lucide-react"
import { Button } from "@/components/ui/Button"
import { Tabs, TabsList, TabsTrigger } from "@/components/ui/tabs"
import type {
  PasswordManagerForm,
  PasswordManagerKind,
  PasswordManagerParams,
  PasswordManagerSignInParams,
  PasswordManagerSignInStep,
} from "@/types/tauri-commands"
import { openLink } from "@/lib/open-link"
import { errorMessage } from "@/utils/errors"
import { missingFields, startValues } from "@/utils/password-managers"
import { FormFields } from "./FormFields"

interface SignInProps {
  id: string
  kind: PasswordManagerKind
  onDone: () => void
}

/** Signing in, which may take several steps. Nothing typed here is kept. */
export function SignIn({ id, kind, onDone }: SignInProps) {
  const [first, setFirst] = useState(kind.sign_in[0]?.id)
  const [step, setStep] = useState<PasswordManagerForm | null>(null)
  const [values, setValues] = useState<Record<string, string>>({})
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  // A sign-in that waits for a code ends with the page.
  const waiting = useRef(false)

  const cancel = () => {
    waiting.current = false
    invoke<void>("password_manager_cancel_sign_in", { id } satisfies PasswordManagerParams)
      .catch((error) => console.error("The sign-in could not be cancelled:", error))
  }
  useEffect(() => () => { if (waiting.current) cancel() }, [id])

  const openPage = (url: string) => {
    openLink(url).catch((error) => setError(errorMessage(error)))
  }

  const form = step ?? kind.sign_in.find((form) => form.id === first)
  if (!form) return null

  const submit = async (event: FormEvent) => {
    event.preventDefault()
    setBusy(true)
    setError(null)
    try {
      const filled = { ...startValues(form.fields), ...values }
      const given = form.fields.filter((field) => filled[field.key]).map((field) => [field.key, filled[field.key]])
      const next = await invoke<PasswordManagerSignInStep>("password_manager_sign_in", {
        id, form: form.id, values: Object.fromEntries(given),
      } satisfies PasswordManagerSignInParams)
      waiting.current = next.step === "form"
      setValues({})
      setStep(next.step === "form" ? next : null)
      if (next.step === "done") onDone()
      // Not again for a sign-in that still waits for the same page.
      else if (next.url && next.url !== step?.url) openPage(next.url)
    } catch (error) {
      setError(errorMessage(error))
      // A later step that failed has ended the sign-in.
      if (step) {
        waiting.current = false
        setStep(null)
        setValues({})
      }
    } finally {
      setBusy(false)
    }
  }

  const missing = missingFields(form.fields, { ...startValues(form.fields), ...values })
  return (
    <form className="space-y-4" onSubmit={submit} aria-label={`Sign in to ${kind.name}`}>
      {step ? (
        <h3 className="text-sm font-medium">{step.title}</h3>
      ) : kind.sign_in.length > 1 && (
        <Tabs value={first} onValueChange={(id) => { setFirst(id); setValues({}); setError(null) }}>
          <TabsList>
            {kind.sign_in.map((form) => <TabsTrigger key={form.id} value={form.id} disabled={busy}>{form.title}</TabsTrigger>)}
          </TabsList>
        </Tabs>
      )}
      {form.description && <p className="text-sm text-muted-foreground">{form.description}</p>}
      {form.url && (
        <Button type="button" variant="outline" onClick={() => openPage(form.url!)}>
          <ExternalLink className="h-4 w-4 mr-2" />
          Open the page
        </Button>
      )}
      <FormFields key={form.id} id={`sign-in-${form.id}`} fields={form.fields} values={values} disabled={busy} onChange={setValues} />
      {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
      <div className="flex gap-2">
        <Button type="submit" disabled={busy || missing.length > 0}>
          {busy && <Loader2 className="h-4 w-4 mr-2 animate-spin" />}
          {step ? "Continue" : form.fields.length ? "Sign in" : form.title}
        </Button>
        {step && <Button type="button" variant="ghost" disabled={busy} onClick={() => { cancel(); setStep(null); setValues({}) }}>Cancel</Button>}
      </div>
    </form>
  )
}
