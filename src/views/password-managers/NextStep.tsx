import { useEffect, useRef, useState, type FormEvent } from "react"
import { invoke } from "@tauri-apps/api/core"
import { ExternalLink, Loader2 } from "lucide-react"
import { Button } from "@/components/ui/Button"
import type { PasswordManagerForm, PasswordManagerParams, PasswordManagerSignInStep } from "@/types/tauri-commands"
import { openLink } from "@/lib/open-link"
import { errorMessage } from "@/utils/errors"
import { givenValues, missingFields, startValues } from "@/utils/password-managers"
import { FormFields } from "./FormFields"

interface NextStepProps {
  /** The password manager. */
  id: string
  form: PasswordManagerForm
  label: string
  /** Send the answers, and get what is asked next. */
  send: (form: string, values: Record<string, string>) => Promise<PasswordManagerSignInStep>
  onDone: () => void
  /** It was cancelled, or it failed and has to be started again. */
  onEnded: (error: string | null) => void
}

/** What a sign-in asks for after its first form, such as a code, until it is done. */
export function NextStep({ id, form: first, label, send, onDone, onEnded }: NextStepProps) {
  const [form, setForm] = useState(first)
  const [step, setStep] = useState(0)
  const [values, setValues] = useState<Record<string, string>>({})
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const mounted = useRef(false)
  // It waits for an answer on the server, which ends with this page.
  const waiting = useRef(true)

  const cancel = () => {
    waiting.current = false
    invoke<void>("password_manager_cancel_sign_in", { id } satisfies PasswordManagerParams)
      .catch((error) => console.error("The sign-in could not be cancelled:", error))
  }
  const openPage = (url: string) => {
    openLink(url).catch((error) => setError(errorMessage(error)))
  }
  useEffect(() => {
    mounted.current = true
    return () => {
      mounted.current = false
      // In development, React takes it away and puts it back at once.
      setTimeout(() => { if (!mounted.current && waiting.current) cancel() })
    }
  }, [id])
  useEffect(() => { if (form.url) openPage(form.url) }, [form.url])

  const submit = async (event: FormEvent) => {
    event.preventDefault()
    setBusy(true)
    setError(null)
    try {
      const next = await send(form.id, givenValues(form.fields, values))
      if (next.step === "done") {
        waiting.current = false
        onDone()
        return
      }
      setForm(next)
      setStep(step + 1)
      setValues({})
      setBusy(false)
    } catch (error) {
      waiting.current = false
      onEnded(errorMessage(error))
    }
  }

  const missing = missingFields(form.fields, { ...startValues(form.fields), ...values })
  return (
    <form className="space-y-4" onSubmit={submit} aria-label={label}>
      <h3 className="text-sm font-medium">{form.title}</h3>
      {form.description && <p className="text-sm text-muted-foreground" role="status">{form.description}</p>}
      {form.url && (
        <Button type="button" variant="outline" onClick={() => openPage(form.url!)}>
          <ExternalLink className="h-4 w-4 mr-2" />
          Open the page
        </Button>
      )}
      <FormFields key={step} id={`step-${form.id}`} fields={form.fields} values={values} disabled={busy} onChange={setValues} />
      {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
      <div className="flex gap-2">
        <Button type="submit" disabled={busy || missing.length > 0}>
          {busy && <Loader2 className="h-4 w-4 mr-2 animate-spin" />}
          Continue
        </Button>
        <Button type="button" variant="ghost" disabled={busy} onClick={() => { cancel(); onEnded(null) }}>Cancel</Button>
      </div>
    </form>
  )
}
