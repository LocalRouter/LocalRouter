import { useState, type FormEvent } from "react"
import { invoke } from "@tauri-apps/api/core"
import { Loader2 } from "lucide-react"
import { Button } from "@/components/ui/Button"
import { Tabs, TabsList, TabsTrigger } from "@/components/ui/tabs"
import type { PasswordManagerForm, PasswordManagerKind, PasswordManagerSignInParams, PasswordManagerSignInStep } from "@/types/tauri-commands"
import { errorMessage } from "@/utils/errors"
import { givenValues, missingFields, startValues } from "@/utils/password-managers"
import { FormFields } from "./FormFields"
import { NextStep } from "./NextStep"

interface SignInProps {
  id: string
  kind: PasswordManagerKind
  onDone: () => void
}

/** Signing in, which may take several steps. Nothing typed here is kept. */
export function SignIn({ id, kind, onDone }: SignInProps) {
  const [chosen, setChosen] = useState(kind.sign_in[0]?.id)
  const [next, setNext] = useState<PasswordManagerForm | null>(null)
  const [values, setValues] = useState<Record<string, string>>({})
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const form = kind.sign_in.find((form) => form.id === chosen)
  if (!form) return null
  const label = `Sign in to ${kind.name}`
  const send = (form: string, values: Record<string, string>) =>
    invoke<PasswordManagerSignInStep>("password_manager_sign_in", { id, form, values } satisfies PasswordManagerSignInParams)

  const submit = async (event: FormEvent) => {
    event.preventDefault()
    setBusy(true)
    setError(null)
    try {
      const step = await send(form.id, givenValues(form.fields, values))
      setValues({})
      if (step.step === "done") onDone()
      else setNext(step)
    } catch (error) {
      setError(errorMessage(error))
    } finally {
      setBusy(false)
    }
  }

  if (next) {
    return <NextStep id={id} form={next} label={label} send={send} onDone={onDone} onEnded={(error) => { setNext(null); setError(error) }} />
  }
  const missing = missingFields(form.fields, { ...startValues(form.fields), ...values })
  return (
    <form className="space-y-4" onSubmit={submit} aria-label={label}>
      {kind.sign_in.length > 1 && (
        <Tabs value={chosen} onValueChange={(id) => { setChosen(id); setValues({}); setError(null) }}>
          <TabsList>
            {kind.sign_in.map((form) => <TabsTrigger key={form.id} value={form.id} disabled={busy}>{form.title}</TabsTrigger>)}
          </TabsList>
        </Tabs>
      )}
      {form.description && <p className="text-sm text-muted-foreground">{form.description}</p>}
      <FormFields key={form.id} id={`sign-in-${form.id}`} fields={form.fields} values={values} disabled={busy} onChange={setValues} />
      {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
      <Button type="submit" disabled={busy || missing.length > 0}>
        {busy && <Loader2 className="h-4 w-4 mr-2 animate-spin" />}
        {form.fields.length ? "Sign in" : form.title}
      </Button>
    </form>
  )
}
