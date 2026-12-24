import type { ReactNode } from "react"
import { Server } from "lucide-react"
import { phoneApp } from "@/lib/host"
import { useServerConnection } from "@/hooks/useServerConnection"
import { cn } from "@/lib/utils"

/**
 * Says that what follows happens on the server's machine, when that is not the
 * one this window is on.
 */
export function ServerHostNotice({
  children,
  className,
}: {
  /** What exactly applies there, given the server's name. */
  children: (serverName: string) => ReactNode
  className?: string
}) {
  const { sameMachine, serverName } = useServerConnection()
  if (sameMachine) return null
  return (
    <div
      role="note"
      className={cn(
        "flex items-start gap-2 rounded-md border border-blue-500/20 bg-blue-500/10 p-2.5 text-xs text-blue-700 dark:text-blue-400",
        className,
      )}
    >
      <Server className="mt-px h-3.5 w-3.5 shrink-0" />
      <div className="min-w-0">{children(serverName)}</div>
    </div>
  )
}

/** Names the server's machine inside a sentence: `local` when it is this one. */
export function MachineName({ local, remote }: { local: string; remote?: (serverName: string) => string }) {
  const { sameMachine, serverName } = useServerConnection()
  if (!sameMachine) return <>{remote ? remote(serverName) : serverName}</>
  return <>{phoneApp() ? local.replace(/machine|computer/, "phone") : local}</>
}
