import * as React from "react"
import { useBack } from "@/hooks/use-back"
import { cn } from "@/lib/utils"

/** Slides over the page from the left. Its content stays mounted while closed. */
export function Drawer({
  open,
  onClose,
  label,
  children,
}: {
  open: boolean
  onClose: () => void
  label: string
  children: React.ReactNode
}) {
  const panel = React.useRef<HTMLDivElement>(null)
  useBack(open, onClose)

  React.useEffect(() => {
    // React 18 does not know this attribute.
    panel.current?.toggleAttribute("inert", !open)
    if (!open) return
    panel.current?.focus()
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !event.defaultPrevented) onClose()
    }
    window.addEventListener("keydown", onKeyDown)
    return () => window.removeEventListener("keydown", onKeyDown)
  }, [open, onClose])

  return (
    <>
      <div
        aria-hidden
        onClick={onClose}
        className={cn(
          "absolute inset-0 z-40 bg-black/60 transition-opacity duration-200",
          !open && "pointer-events-none opacity-0",
        )}
      />
      <div
        ref={panel}
        role="region"
        aria-label={label}
        tabIndex={-1}
        className={cn(
          "absolute inset-y-0 left-0 z-40 w-72 max-w-[85%] outline-none transition-transform duration-200 ease-out",
          open ? "shadow-2xl" : "-translate-x-full",
        )}
      >
        {children}
      </div>
    </>
  )
}
