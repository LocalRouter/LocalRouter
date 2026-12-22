import { Monitor, Server } from "lucide-react"
import { cn } from "@/lib/utils"
import { statusTone, type StatusTone } from "@/lib/server-connection"
import type { ConnectionStatus, ServerKind } from "@/types/tauri-commands"

const TONE_CLASS: Record<StatusTone, string> = {
  ok: "bg-green-500",
  pending: "bg-yellow-500 animate-pulse",
  error: "bg-red-500",
  unknown: "bg-gray-400",
}

export function ConnectionDot({ status, className }: { status: ConnectionStatus | null; className?: string }) {
  return <span aria-hidden className={cn("h-2 w-2 shrink-0 rounded-full", TONE_CLASS[statusTone(status)], className)} />
}

/** The computer in front of the user for the built-in server, a server otherwise. */
export function ServerKindIcon({ kind, className }: { kind: ServerKind; className?: string }) {
  const Icon = kind === "builtin" ? Monitor : Server
  return <Icon className={className} />
}

/** One line telling a server apart from others: its address, or where it runs. */
export function serverSubtitle(server: { kind: ServerKind; url: string | null }): string {
  if (server.kind === "builtin") return "Runs inside this app"
  if (server.kind === "local") return server.url ? `On this computer · ${server.url}` : "On this computer"
  return server.url ?? ""
}
