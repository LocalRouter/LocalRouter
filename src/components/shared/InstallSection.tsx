import { useEffect, useRef, useState } from "react"
import { invoke } from "@tauri-apps/api/core"
import { Copy, Download, Loader2, Play, Terminal } from "lucide-react"
import { toast } from "sonner"
import { Badge } from "@/components/ui/Badge"
import { Button } from "@/components/ui/Button"
import { listenSafe } from "@/hooks/useTauriListener"
import type {
  EngineInstallFinishedEvent,
  EngineInstallOptionView,
  EngineInstallOutputEvent,
  EngineInstallParams,
  EngineStatus,
} from "@/types/tauri-commands"

const MAX_OUTPUT_LINES = 400

/** Install commands for one recipe, with Copy / Install and live output. */
export function InstallSection({
  status,
  onFinished,
}: {
  status: EngineStatus
  onFinished: () => void
}) {
  const [runId, setRunId] = useState<string | null>(null)
  const [output, setOutput] = useState<string[]>([])
  const [result, setResult] = useState<string | null>(null)
  const runIdRef = useRef<string | null>(null)
  const outputRef = useRef<HTMLPreElement>(null)

  // What a run says before the answer with its id is here. Over the network
  // a short run can be finished by then.
  const earlyRef = useRef<(() => void)[] | null>(null)
  const onFinishedRef = useRef(onFinished)
  useEffect(() => {
    onFinishedRef.current = onFinished
  }, [onFinished])

  useEffect(() => {
    const onLine = (p: EngineInstallOutputEvent) => {
      if (p.run_id !== runIdRef.current) return
      setOutput((prev) => {
        const next = [...prev, p.line]
        return next.length > MAX_OUTPUT_LINES ? next.slice(-MAX_OUTPUT_LINES) : next
      })
    }
    const onEnd = (p: EngineInstallFinishedEvent) => {
      if (p.run_id !== runIdRef.current) return
      runIdRef.current = null
      setRunId(null)
      if (p.cancelled) setResult("Cancelled.")
      else if (p.error) setResult(`Failed: ${p.error}`)
      else if (p.exit_code === 0) setResult("Finished successfully.")
      else setResult(`Exited with code ${p.exit_code ?? "unknown"}.`)
      onFinishedRef.current()
    }
    const inOrder = (handle: () => void) => {
      if (earlyRef.current) earlyRef.current.push(handle)
      else handle()
    }
    const out = listenSafe<EngineInstallOutputEvent>("engine-install-output", (e) => inOrder(() => onLine(e.payload)))
    const done = listenSafe<EngineInstallFinishedEvent>("engine-install-finished", (e) => inOrder(() => onEnd(e.payload)))
    return () => {
      out.cleanup()
      done.cleanup()
    }
  }, [])

  useEffect(() => {
    outputRef.current?.scrollTo({ top: outputRef.current.scrollHeight })
  }, [output])

  const runOption = async (option: EngineInstallOptionView) => {
    setOutput([option.kind === "download" ? (option.description ?? option.label) : `$ ${option.command}`])
    setResult(null)
    const early: (() => void)[] = []
    earlyRef.current = early
    try {
      const id = await invoke<string>("engine_install", {
        recipeId: status.recipe,
        optionId: option.id,
      } satisfies EngineInstallParams)
      runIdRef.current = id
      setRunId(id)
    } catch (err) {
      setResult(`Failed: ${err}`)
    }
    earlyRef.current = null
    early.forEach((handle) => handle())
  }

  const cancel = async () => {
    if (runId) await invoke("engine_install_cancel", { runId })
  }

  const copy = async (command: string) => {
    await navigator.clipboard.writeText(command)
    toast.success("Command copied")
  }

  const [primary, ...others] = [
    ...status.install.filter((o) => o.recommended),
    ...status.install.filter((o) => !o.recommended),
  ]
  const [showOthers, setShowOthers] = useState(false)

  const renderOption = (option: EngineInstallOptionView) => (
    <div key={option.id} className="min-w-0 space-y-2 rounded-md border p-3">
      <div className="flex flex-wrap items-center gap-2">
        <span className="text-sm font-medium">{option.label}</span>
        {option.recommended && <Badge variant="secondary">Recommended</Badge>}
        {option.kind === "command" && !option.program_found && (
          <Badge variant="outline" className="text-muted-foreground">
            {option.program} not found
          </Badge>
        )}
        {option.needs_sudo && (
          <Badge variant="outline" className="text-muted-foreground">
            Needs sudo: run in a terminal
          </Badge>
        )}
      </div>
      {option.kind === "download" ? (
        <div className="flex items-start gap-2">
          <p className="min-w-0 flex-1 break-words text-sm text-muted-foreground">
            {option.description}
          </p>
          <Button type="button" size="sm" onClick={() => runOption(option)} disabled={!!runId}>
            <Download className="mr-1 h-4 w-4" />
            Download
          </Button>
        </div>
      ) : (
        <div className="flex items-start gap-2">
          <pre className="min-w-0 flex-1 whitespace-pre-wrap break-all rounded bg-muted px-3 py-2 font-mono text-xs">
            {option.command}
          </pre>
          <Button type="button"
            variant="outline"
            size="sm"
            onClick={() => copy(option.command ?? "")}
            aria-label={`Copy ${option.label} command`}
          >
            <Copy className="h-4 w-4" />
          </Button>
          {option.runnable && (
            <Button type="button"
              size="sm"
              onClick={() => runOption(option)}
              disabled={!!runId}
              title={option.program_found ? undefined : `${option.program} was not found on PATH`}
            >
              <Play className="mr-1 h-4 w-4" />
              Install
            </Button>
          )}
        </div>
      )}
      {option.notes && <p className="text-xs text-muted-foreground">{option.notes}</p>}
    </div>
  )

  return (
    <div className="space-y-3">
      {primary && renderOption(primary)}
      {others.length > 0 && (
        <div className="space-y-2">
          <button
            type="button"
            className="text-xs text-muted-foreground underline-offset-2 hover:underline"
            onClick={() => setShowOthers((v) => !v)}
          >
            {showOthers ? "Hide other ways" : `Other ways (${others.length})`}
          </button>
          {showOthers && others.map(renderOption)}
        </div>
      )}
      {(output.length > 0 || runId) && (
        <div className="space-y-2">
          <div className="flex items-center gap-2 text-sm">
            <Terminal className="h-4 w-4" />
            {runId ? (
              <>
                <Loader2 className="h-4 w-4 animate-spin" /> Running…
                <Button type="button" variant="outline" size="sm" onClick={cancel}>
                  Cancel
                </Button>
              </>
            ) : (
              <span role="status" className="text-muted-foreground">{result}</span>
            )}
          </div>
          <pre
            ref={outputRef}
            className="max-h-64 overflow-y-auto overflow-x-hidden whitespace-pre-wrap break-all rounded bg-muted px-3 py-2 font-mono text-xs"
            aria-live="polite"
          >
            {output.join("\n")}
          </pre>
        </div>
      )}
    </div>
  )
}
