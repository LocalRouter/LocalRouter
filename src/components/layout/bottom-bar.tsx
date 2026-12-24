import type { ElementType } from "react"
import { LayoutDashboard, Menu, Users } from "lucide-react"
import { McpIcon, ProvidersIcon } from "@/components/icons/category-icons"
import { cn } from "@/lib/utils"
import type { View } from "./sidebar"

const ITEMS: { view: View; icon: ElementType; label: string }[] = [
  { view: "dashboard", icon: LayoutDashboard, label: "Dashboard" },
  { view: "clients", icon: Users, label: "Clients" },
  { view: "resources", icon: ProvidersIcon, label: "LLMs" },
  { view: "mcp-servers", icon: McpIcon, label: "MCPs" },
]

/** The main views within reach of a thumb. The rest is in the menu. */
export function BottomBar({
  activeView,
  onViewChange,
  onOpenMenu,
}: {
  activeView: View
  onViewChange: (view: View) => void
  onOpenMenu: () => void
}) {
  const inMenu = !ITEMS.some((item) => item.view === activeView)
  return (
    // Makes room while the keyboard is open.
    <nav aria-label="Views" className="flex h-14 shrink-0 border-t bg-background [@media(max-height:480px)]:hidden">
      {ITEMS.map(({ view, icon, label }) => (
        <BarButton key={view} icon={icon} label={label} active={view === activeView} onClick={() => onViewChange(view)} />
      ))}
      <BarButton icon={Menu} label="More" active={inMenu} onClick={onOpenMenu} />
    </nav>
  )
}

function BarButton({
  icon: Icon,
  label,
  active,
  onClick,
}: {
  icon: ElementType
  label: string
  active: boolean
  onClick: () => void
}) {
  return (
    <button
      onClick={onClick}
      aria-current={active ? "page" : undefined}
      className={cn(
        "flex min-w-0 flex-1 flex-col items-center justify-center gap-0.5 text-[11px]",
        active ? "font-medium text-foreground" : "text-muted-foreground",
      )}
    >
      <Icon className="h-5 w-5" />
      {label}
    </button>
  )
}
