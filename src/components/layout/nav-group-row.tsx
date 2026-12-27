import * as React from "react"
import { ChevronDown, ChevronRight } from "lucide-react"
import { cn } from "@/lib/utils"

interface NavGroupRowProps extends Omit<React.HTMLAttributes<HTMLDivElement>, "onToggle"> {
  icon: React.ElementType
  label: string
  /** The group's own view is shown. */
  active: boolean
  /** The view of one of its children is shown. */
  childActive: boolean
  open: boolean
  /** False hides the arrow: there is nothing to expand. */
  expandable?: boolean
  /** Click, Enter or Space on the row. */
  onActivate: () => void
  /** The arrow. */
  onToggle: () => void
}

/** Whether a key press on the row, not on the arrow inside it, activates it. */
export function activatesRow(event: Pick<React.KeyboardEvent, "key" | "target" | "currentTarget">): boolean {
  return event.target === event.currentTarget && (event.key === "Enter" || event.key === " ")
}

/** A sidebar entry with children: the row opens its view, the arrow shows the children. */
export const NavGroupRow = React.forwardRef<HTMLDivElement, NavGroupRowProps>(
  ({ icon: Icon, label, active, childActive, open, expandable = true, onActivate, onToggle, ...props }, ref) => (
    <div
      {...props}
      ref={ref}
      role="button"
      tabIndex={0}
      aria-label={label}
      className={cn(
        "flex items-center rounded-md transition-colors h-8 w-full gap-2 whitespace-nowrap px-2 cursor-pointer",
        active
          ? "bg-accent text-accent-foreground"
          : childActive
            ? "text-accent-foreground"
            : "text-muted-foreground hover:bg-accent hover:text-accent-foreground"
      )}
      onClick={(e) => { props.onClick?.(e); onActivate() }}
      onKeyDown={(e) => {
        props.onKeyDown?.(e)
        if (!activatesRow(e)) return
        e.preventDefault()
        onActivate()
      }}
    >
      <Icon className="h-4 w-4 shrink-0" />
      <span className="truncate text-left text-sm flex-1">{label}</span>
      {expandable && (
        <button
          type="button"
          aria-label={`${open ? "Collapse" : "Expand"} ${label}`}
          aria-expanded={open}
          className="shrink-0 p-0.5 rounded hover:bg-accent-foreground/10"
          onClick={(e) => {
            e.stopPropagation()
            onToggle()
          }}
        >
          {open ? <ChevronDown className="h-3 w-3" /> : <ChevronRight className="h-3 w-3" />}
        </button>
      )}
    </div>
  )
)
NavGroupRow.displayName = "NavGroupRow"
