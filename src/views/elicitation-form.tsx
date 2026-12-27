import { SectionedText } from "@/components/shared/SectionedText"
import { PagedItems } from "@/components/shared/PagedItems"
import { useState, useEffect } from "react"
import { invoke } from "@tauri-apps/api/core"
import type { CancelElicitationParams, ElicitationDetails, GetElicitationDetailsParams, SubmitElicitationResponseParams } from "@/types/tauri-commands"
import { useApprovalWindow } from "@/lib/approval-window"
import { LogicalSize } from "@tauri-apps/api/dpi"
import { Button } from "@/components/ui/Button"
import { APPROVAL_TYPES } from "@/constants/approval-types"
import { Input } from "@/components/ui/Input"
import { Switch } from "@/components/ui/Toggle"
import { MessageSquare } from "lucide-react"
import { formFields, givenAnswers, initialAnswers, requestEnded, requiredFields } from "@/utils/elicitation"

function SchemaField({ name, schema, required, value, onChange }: {
  name: string
  required?: boolean
  schema: Record<string, unknown>
  value: unknown
  onChange: (val: unknown) => void
}) {
  const [enumPage, setEnumPage] = useState(0)
  const title = `${(schema.title as string) || name}${required ? " *" : ""}`
  const description = schema.description as string | undefined

  if (schema.enum) {
    const options = schema.enum as string[]
    const start = Math.min(enumPage * 100, Math.max(0, Math.floor((options.length - 1) / 100) * 100))
    const visible = options.slice(start, start + 100)
    return (
      <div className="grid grid-cols-[auto_1fr] gap-x-3 items-center">
        <label className="text-xs text-muted-foreground">{title}:</label>
        <select
          className="h-7 px-2 text-xs rounded border border-border bg-background text-foreground font-mono focus:outline-none focus:ring-1 focus:ring-ring"
          value={(value as string) ?? ""}
          onChange={(e) => onChange(e.target.value)}
        >
          <option value="">Select...</option>
          {value && !visible.includes(value as string) ? <option value={value as string}>{String(value)}</option> : null}
          {visible.map((opt: string) => (
            <option key={opt} value={opt}>{opt}</option>
          ))}
        </select>
        {options.length > 100 && <div className="col-span-2 flex gap-2 text-[10px]">
          <button type="button" disabled={start === 0} onClick={() => setEnumPage(Math.max(0, enumPage - 1))}>Previous options</button>
          <span>{start + 1}–{Math.min(options.length, start + 100)} of {options.length}</span>
          <button type="button" disabled={start + 100 >= options.length} onClick={() => setEnumPage(enumPage + 1)}>Next options</button>
        </div>}
      </div>
    )
  }

  if (schema.type === "boolean") {
    return (
      <div className="grid grid-cols-[auto_1fr] gap-x-3 items-center">
        <label className="text-xs text-muted-foreground">{title}:</label>
        <Switch checked={!!value} onCheckedChange={onChange} />
      </div>
    )
  }

  if (schema.type === "number" || schema.type === "integer") {
    return (
      <div className="grid grid-cols-[auto_1fr] gap-x-3 items-center">
        <label className="text-xs text-muted-foreground">{title}:</label>
        <Input
          type="number"
          className="h-7 text-xs"
          value={(value as string) ?? ""}
          onChange={(e) => onChange(e.target.value ? Number(e.target.value) : null)}
          placeholder={description || name}
        />
      </div>
    )
  }

  // Default: string
  return (
    <div className="grid grid-cols-[auto_1fr] gap-x-3 items-center">
      <label className="text-xs text-muted-foreground">{title}:</label>
      <Input
        className="h-7 text-xs"
        value={(value as string) ?? ""}
        onChange={(e) => onChange(e.target.value)}
        placeholder={description || name}
      />
    </div>
  )
}

export function ElicitationForm() {
  const approvalWindow = useApprovalWindow()
  const [details, setDetails] = useState<ElicitationDetails | null>(null)
  const [loading, setLoading] = useState(true)
  const [submitting, setSubmitting] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [submitError, setSubmitError] = useState<string | null>(null)
  const [formData, setFormData] = useState<Record<string, unknown>>({})
  const [buttonsReady, setButtonsReady] = useState(false)

  useEffect(() => {
    const loadDetails = async () => {
      try {
        const label = approvalWindow.label
        const requestId = label.replace("elicitation-form-", "")

        const result = await invoke<ElicitationDetails>("get_elicitation_details", { requestId } satisfies GetElicitationDetailsParams)
        setDetails(result)

        setFormData(initialAnswers(result.schema))

        // Calculate height based on number of fields
        const fieldCount = formFields(result.schema).length
        const height = Math.min(500, 220 + fieldCount * 40)

        // Resize and show window
        await approvalWindow.setSize(new LogicalSize(400, height))
        await approvalWindow.center()
        await approvalWindow.present()
      } catch (err) {
        console.error("Failed to load elicitation details:", err)
        setError(typeof err === "string" ? err : "Failed to load elicitation details")
        await approvalWindow.present().catch(() => {})
      } finally {
        setLoading(false)
      }
    }

    loadDetails()
  }, [])

  // Delay buttons until window is focused
  useEffect(() => {
    if (loading || !details || buttonsReady) return
    let timer: ReturnType<typeof setTimeout> | null = null

    const startTimer = () => {
      if (timer) clearTimeout(timer)
      timer = setTimeout(() => setButtonsReady(true), 500)
    }
    approvalWindow.isFocused().then((focused) => {
      if (focused) startTimer()
    })

    const unlistenPromise = approvalWindow.onFocusChanged(({ payload: focused }) => {
      if (focused) startTimer()
    })

    return () => {
      if (timer) clearTimeout(timer)
      unlistenPromise.then(fn => { try { fn() } catch {} }).catch(() => {})
    }
  }, [loading, details, buttonsReady])

  const handleSubmit = async () => {
    if (!details) return
    setSubmitting(true)
    setSubmitError(null)
    try {
      await invoke("submit_elicitation_response", {
        requestId: details.request_id,
        data: givenAnswers(details.schema, formData),
      } satisfies SubmitElicitationResponseParams)
      await approvalWindow.close()
    } catch (err) {
      console.error("Failed to submit elicitation:", err)
      setSubmitError(typeof err === "string" ? err : "Failed to submit response")
      setSubmitting(false)
    }
  }

  const handleCancel = async () => {
    if (!details) return
    setSubmitting(true)
    setSubmitError(null)
    try {
      await invoke("cancel_elicitation", { requestId: details.request_id } satisfies CancelElicitationParams)
      await approvalWindow.close()
    } catch (err) {
      console.error("Failed to cancel elicitation:", err)
      setSubmitError(typeof err === "string" ? err : "Failed to cancel")
      setSubmitting(false)
    }
  }

  if (loading) {
    return (
      <div className="flex items-center justify-center h-full bg-background p-4">
        <div className="text-muted-foreground text-sm">Loading...</div>
      </div>
    )
  }

  if (error || !details) {
    return (
      <div className="flex flex-col h-full bg-background p-4">
        <p className="text-sm text-destructive text-center">{error || "Request not found"}</p>
        <Button className="mt-4" onClick={() => void approvalWindow.close()}>Dismiss</Button>
      </div>
    )
  }

  const propertyEntries = formFields(details.schema)
  const required = requiredFields(details.schema)
  const disabled = !buttonsReady || submitting
  const ended = submitError !== null && requestEnded(submitError)

  return (
    <div className="flex flex-col h-full bg-background overflow-hidden">
      <div className="flex flex-col flex-1 p-4 overflow-hidden">
        {/* Header */}
        <div className="mb-3 flex-shrink-0">
          <div className="flex items-center gap-2 mb-0.5">
            <MessageSquare className="h-5 w-5 text-purple-500" />
            <h1 className="text-sm font-bold">{APPROVAL_TYPES.elicitation.title}</h1>
          </div>
          <p className="text-xs text-muted-foreground">
            Server <span className="font-medium text-foreground">{details.server_id}</span> is requesting user input
          </p>
        </div>

        {/* Message */}
        {details.message && (
          <SectionedText text={details.message} label="Input request" className="mb-3 max-h-24" />
        )}

        {submitError && (
          <p role="alert" className="mb-2 max-h-24 flex-shrink-0 overflow-auto break-words text-xs text-destructive">
            {ended ? "This request is no longer waiting for an answer." : submitError}
          </p>
        )}

        {/* Form Fields */}
        <div className="flex-1 overflow-auto">
          <div className="space-y-2">
            <PagedItems items={propertyEntries} label="Fields">{([key, propSchema]) => (
              <SchemaField
                key={key}
                name={key}
                required={required.has(key)}
                schema={propSchema}
                value={formData[key]}
                onChange={(val) => setFormData(prev => ({ ...prev, [key]: val }))}
              />
            )}</PagedItems>
            {propertyEntries.length === 0 && details.schema?.type === "string" && (
              <SchemaField
                name="value"
                schema={details.schema as Record<string, unknown>}
                value={formData.value}
                onChange={(val) => setFormData(prev => ({ ...prev, value: val }))}
              />
            )}
          </div>
        </div>

        {/* Action Buttons - matching firewall pattern */}
        {ended ? (
          <Button className="mt-3 h-10 flex-shrink-0" onClick={() => void approvalWindow.close()}>Dismiss</Button>
        ) : (
        <div className="flex gap-2 pt-3 mt-auto flex-shrink-0">
          <Button
            variant="destructive"
            className="flex-1 h-10 font-bold"
            onClick={handleCancel}
            disabled={disabled}
          >
            {APPROVAL_TYPES.elicitation.actions.cancel}
          </Button>
          <Button
            className="flex-1 h-10 bg-emerald-600 hover:bg-emerald-700 text-white font-bold"
            onClick={handleSubmit}
            disabled={disabled}
          >
            {APPROVAL_TYPES.elicitation.actions.submit}
          </Button>
        </div>
        )}
      </div>
    </div>
  )
}
