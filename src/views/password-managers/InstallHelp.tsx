import { useCallback, useEffect, useState } from "react"
import { invoke } from "@tauri-apps/api/core"
import { ExternalLink, RefreshCw } from "lucide-react"
import { MachineName } from "@/components/servers/ServerHostNotice"
import { InstallSection } from "@/components/shared/InstallSection"
import { Button } from "@/components/ui/Button"
import { openLink } from "@/lib/open-link"
import type { EngineStatus, EngineStatusParams, PasswordManagerKind } from "@/types/tauri-commands"
import { errorMessage } from "@/utils/errors"

/** Installs the program a password manager needs. */
export function InstallHelp({ kind, onCheck }: { kind: PasswordManagerKind; onCheck: () => void }) {
  const [status, setStatus] = useState<EngineStatus | null>(null)
  const [error, setError] = useState<string | null>(null)
  const { program } = kind

  const load = useCallback(async (refresh: boolean) => {
    setError(null)
    try {
      setStatus(await invoke<EngineStatus>("engine_status", { recipeId: program, refresh } satisfies EngineStatusParams))
    } catch (error) {
      setError(errorMessage(error))
    }
  }, [program])
  useEffect(() => { void load(false) }, [load])
  const check = useCallback(() => void load(true).then(onCheck), [load, onCheck])

  return (
    <div className="space-y-3 rounded-md border border-amber-500/40 p-3 text-sm">
      <p>
        {kind.name} needs its official program <code className="text-xs">{program}</code> on <MachineName local="this computer" />.
      </p>
      {status?.unsupported_reason && <p>{status.unsupported_reason}</p>}
      {status && <InstallSection status={status} onFinished={check} />}
      {error && <p role="alert" className="text-destructive break-words">{error}</p>}
      <div className="flex flex-wrap gap-2">
        {status && (
          <Button type="button" variant="outline" size="sm" onClick={() => void openLink(status.docs_url)}>
            <ExternalLink className="h-3.5 w-3.5 mr-1.5" />Instructions
          </Button>
        )}
        <Button type="button" variant="outline" size="sm" onClick={check}>
          <RefreshCw className="h-3.5 w-3.5 mr-1.5" />Check again
        </Button>
      </div>
    </div>
  )
}
