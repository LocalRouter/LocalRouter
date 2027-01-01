import { Input } from "@/components/ui/Input"
import { Label } from "@/components/ui/label"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/Select"
import type { PasswordManagerField } from "@/types/tauri-commands"

interface FormFieldsProps {
  /** Tells fields of the same key on one page apart. */
  id: string
  fields: PasswordManagerField[]
  values: Record<string, string>
  disabled?: boolean
  onChange: (values: Record<string, string>) => void
  onBlur?: () => void
}

/** The fields a password manager asks for; the server says which. */
export function FormFields({ id, fields, values, disabled, onChange, onBlur }: FormFieldsProps) {
  return (
    <div className="space-y-4">
      {fields.map((field) => {
        const inputId = `${id}-${field.key}`
        const set = (value: string) => onChange({ ...values, [field.key]: value })
        return (
          <div key={field.key} className="space-y-1.5">
            <Label htmlFor={inputId}>
              {field.label}
              {field.optional && field.choices.length === 0 && <span className="font-normal text-muted-foreground"> (optional)</span>}
            </Label>
            {field.choices.length > 0 ? (
              <Select value={values[field.key] ?? field.choices[0][0]} disabled={disabled} onValueChange={set}>
                <SelectTrigger id={inputId}><SelectValue /></SelectTrigger>
                <SelectContent>
                  {field.choices.map(([value, label]) => <SelectItem key={value} value={value}>{label}</SelectItem>)}
                </SelectContent>
              </Select>
            ) : (
              <Input
                id={inputId}
                type={field.secret ? "password" : "text"}
                autoComplete="off"
                spellCheck={false}
                placeholder={field.placeholder || undefined}
                value={values[field.key] ?? ""}
                disabled={disabled}
                onChange={(event) => set(event.target.value)}
                onBlur={onBlur}
              />
            )}
            {field.help && <p className="text-xs text-muted-foreground">{field.help}</p>}
          </div>
        )
      })}
    </div>
  )
}
