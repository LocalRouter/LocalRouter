/** The answers of an elicitation form. */

export type FieldSchema = Record<string, unknown>
type FormSchema = { properties?: unknown; required?: unknown } | null | undefined

export function formFields(schema: FormSchema): [string, FieldSchema][] {
  return Object.entries((schema?.properties ?? {}) as Record<string, FieldSchema>)
}

export function requiredFields(schema: FormSchema): Set<string> {
  return new Set(Array.isArray(schema?.required) ? (schema.required as string[]) : [])
}

/** What the form shows before anything is entered. A switch shows "off". */
export function initialAnswers(schema: FormSchema): Record<string, unknown> {
  const answers: Record<string, unknown> = {}
  for (const [name, field] of formFields(schema)) {
    if (field.default !== undefined) answers[name] = field.default
    else if (field.type === "boolean") answers[name] = false
  }
  return answers
}

/** The answers without the fields that were left empty. */
export function givenAnswers(schema: FormSchema, answers: Record<string, unknown>): Record<string, unknown> {
  const required = requiredFields(schema)
  return Object.fromEntries(Object.entries(answers).filter(([name, value]) =>
    value !== null && value !== undefined && (value !== "" || required.has(name))))
}

/** Whether the server refused an answer because nobody waits for it any more. */
export function requestEnded(error: string): boolean {
  return /request \S+ not found/i.test(error)
}
