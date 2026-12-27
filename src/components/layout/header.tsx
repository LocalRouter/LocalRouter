import { EllipsisVertical, Search, HelpCircle, Sun, Moon, Monitor, Github } from "lucide-react"
import { Button } from "@/components/ui/Button"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { useTheme } from "@/hooks/use-theme"
import { openLink } from "@/lib/open-link"
import { BugReportDialog } from "@/components/layout/BugReportDialog"
import { ServerSwitcher } from "@/components/servers"
import { useNarrow } from "@/hooks/use-narrow"

interface HeaderProps {
  onOpenCommandPalette: () => void
  onManageServers: () => void
}

const REPOSITORY = "https://github.com/LocalRouter/LocalRouter"
const HELP = "https://localrouter.ai/docs"

export function Header({ onOpenCommandPalette, onManageServers }: HeaderProps) {
  const { theme, effectiveTheme, setTheme } = useTheme()
  const narrow = useNarrow()

  return (
    <header className="flex h-12 shrink-0 items-center justify-between border-b px-2 md:px-4">
      {/* Left side - Title (could show breadcrumbs/view name) */}
      {narrow ? (
        <div className="min-w-0 max-w-64 flex-1">
          <ServerSwitcher expanded onManageServers={onManageServers} />
        </div>
      ) : (
        <div className="flex items-center gap-2">
          <h1 className="text-sm font-semibold">LocalRouter</h1>
        </div>
      )}

      {/* Right side - Search and actions */}
      <div className="flex shrink-0 items-center md:gap-2">
        {/* Search button */}
        <Button
          variant="outline"
          size="sm"
          onClick={onOpenCommandPalette}
          className="hidden w-64 justify-start text-muted-foreground sm:flex"
        >
          <Search className="mr-2 h-4 w-4" />
          <span className="text-sm">Search...</span>
          <kbd className="pointer-events-none ml-auto hidden select-none gap-1 rounded border bg-muted px-1.5 py-0.5 font-mono text-[10px] font-medium opacity-100 sm:flex">
            <span className="text-xs">⌘</span>K
          </kbd>
        </Button>

        {/* Mobile search */}
        <Button
          variant="ghost"
          size="icon"
          onClick={onOpenCommandPalette}
          className="sm:hidden"
        >
          <Search className="h-4 w-4" />
          <span className="sr-only">Search</span>
        </Button>

        {/* Theme toggle */}
        <DropdownMenu>
          <DropdownMenuTrigger asChild>
            <Button variant="ghost" size="icon">
              {effectiveTheme === "dark" ? (
                <Moon className="h-4 w-4" />
              ) : (
                <Sun className="h-4 w-4" />
              )}
              <span className="sr-only">Toggle theme</span>
            </Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end">
            <DropdownMenuItem onClick={() => setTheme("light")}>
              <Sun className="mr-2 h-4 w-4" />
              Light
              {theme === "light" && <span className="ml-auto">✓</span>}
            </DropdownMenuItem>
            <DropdownMenuItem onClick={() => setTheme("dark")}>
              <Moon className="mr-2 h-4 w-4" />
              Dark
              {theme === "dark" && <span className="ml-auto">✓</span>}
            </DropdownMenuItem>
            <DropdownMenuItem onClick={() => setTheme("system")}>
              <Monitor className="mr-2 h-4 w-4" />
              System
              {theme === "system" && <span className="ml-auto">✓</span>}
            </DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenu>

        {/* Bug Report */}
        <BugReportDialog />

        {narrow ? (
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button variant="ghost" size="icon">
                <EllipsisVertical className="h-4 w-4" />
                <span className="sr-only">Links</span>
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              <DropdownMenuItem onClick={() => openLink(REPOSITORY)}>
                <Github className="mr-2 h-4 w-4" />
                GitHub repository
              </DropdownMenuItem>
              <DropdownMenuItem onClick={() => openLink(HELP)}>
                <HelpCircle className="mr-2 h-4 w-4" />
                Help
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
        ) : (
          <>
            {/* GitHub */}
            <Button variant="ghost" size="icon" onClick={() => openLink(REPOSITORY)}>
              <Github className="h-4 w-4" />
              <span className="sr-only">GitHub repository</span>
            </Button>

            {/* Help */}
            <Button variant="ghost" size="icon" onClick={() => openLink(HELP)}>
              <HelpCircle className="h-4 w-4" />
              <span className="sr-only">Help</span>
            </Button>
          </>
        )}
      </div>
    </header>
  )
}
