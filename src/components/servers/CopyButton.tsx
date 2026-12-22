import { useState } from "react"
import { toast } from "sonner"
import { Check, Copy } from "lucide-react"
import { Button, type ButtonProps } from "@/components/ui/Button"

/** Copies `value`. With children it is a labelled button, otherwise an icon. */
export function CopyButton({
  value,
  label,
  children,
  ...props
}: { value: string; /** What is copied, for the tooltip. */ label: string } & Omit<ButtonProps, "value" | "onClick">) {
  const [copied, setCopied] = useState(false)

  const copy = async () => {
    try {
      await navigator.clipboard.writeText(value)
      setCopied(true)
      setTimeout(() => setCopied(false), 2000)
      toast.success("Copied to clipboard")
    } catch {
      toast.error("Failed to copy")
    }
  }

  const Icon = copied ? Check : Copy
  return (
    <Button type="button" variant="ghost" size="sm" title={label} aria-label={label} onClick={() => void copy()} {...props}>
      <Icon className={children ? "mr-1 h-3 w-3" : "h-3 w-3"} />
      {children}
    </Button>
  )
}
