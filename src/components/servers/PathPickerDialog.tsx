import { useCallback, useEffect, useRef, useState, useSyncExternalStore, type FormEvent } from "react"
import { invoke } from "@tauri-apps/api/core"
import { Check, CornerLeftUp, File, Folder, Home, Loader2 } from "lucide-react"
import { Button } from "@/components/ui/Button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { Input } from "@/components/ui/Input"
import { useServerConnection } from "@/hooks/useServerConnection"
import { matchesFilters, type PickPathOptions } from "@/lib/path-picker"
import { pathPicker } from "@/lib/pick-path"
import { formatBytes } from "@/components/providers/LocalModelsTab"
import { cn } from "@/lib/utils"
import type { DirListing, ListDirParams } from "@/types/tauri-commands"
import { errorMessage } from "@/utils/errors"

/** Browses the server's files for `pickPath` when it runs on another machine. */
export function PathPickerDialog() {
  const request = useSyncExternalStore(pathPicker.subscribe, pathPicker.getSnapshot)
  // Keeps the content in place while the dialog closes.
  const [options, setOptions] = useState<PickPathOptions | null>(null)
  const requestId = useRef(0)

  useEffect(() => {
    if (!request) return
    requestId.current++
    setOptions(request)
  }, [request])

  return (
    <Dialog open={request !== null} onOpenChange={(open) => !open && pathPicker.complete([])}>
      <DialogContent className="flex max-h-[85vh] max-w-xl flex-col">
        {options && <PathPickerContent key={requestId.current} options={options} />}
      </DialogContent>
    </Dialog>
  )
}

function PathPickerContent({ options }: { options: PickPathOptions }) {
  const { serverName } = useServerConnection()
  const [listing, setListing] = useState<DirListing | null>(null)
  const [pathInput, setPathInput] = useState(options.defaultPath ?? "")
  const [selected, setSelected] = useState<string[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | null>(null)
  const latest = useRef(0)

  /** Resolves to the listing, null when it failed, or "stale" when another load overtook it. */
  const load = useCallback(async (path: string | null): Promise<DirListing | null | "stale"> => {
    const id = ++latest.current
    setLoading(true)
    setError(null)
    try {
      const result = await invoke<DirListing>("list_dir", { path } satisfies ListDirParams)
      if (id !== latest.current) return "stale"
      setListing(result)
      setPathInput(result.path)
      setSelected([])
      return result
    } catch (err) {
      if (id !== latest.current) return "stale"
      setError(errorMessage(err))
      return null
    } finally {
      if (id === latest.current) setLoading(false)
    }
  }, [])

  useEffect(() => {
    const start = async () => {
      // A starting folder that no longer exists is not worth an error.
      if (!options.defaultPath || !(await load(options.defaultPath))) await load(null)
    }
    void start()
    return () => {
      latest.current++
    }
  }, [load, options.defaultPath])

  const goToTypedPath = (event: FormEvent) => {
    event.preventDefault()
    if (pathInput.trim()) void load(pathInput.trim())
  }

  const toggleFile = (path: string) => {
    setSelected((current) => {
      if (current.includes(path)) return current.filter((other) => other !== path)
      return options.multiple ? [...current, path] : [path]
    })
  }

  const chooseFolder = async () => {
    const typed = pathInput.trim()
    // A path typed but not opened yet is what the user means; check it first.
    const folder = typed && typed !== listing?.path ? await load(typed) : listing
    if (folder && folder !== "stale") pathPicker.complete([folder.path])
  }

  return (
    <>
      <DialogHeader>
        <DialogTitle>{options.title ?? `Choose a ${options.directory ? "folder" : "file"}`}</DialogTitle>
        <DialogDescription>
          Browsing the files of {serverName}.
          {!options.directory && options.filters?.length
            ? ` Files that can be chosen: ${options.filters.map((filter) => filter.name).join(", ")}.`
            : ""}
        </DialogDescription>
      </DialogHeader>

      <form onSubmit={goToTypedPath} className="flex gap-2">
        <Button type="button" variant="outline" size="icon" className="shrink-0" title="Home folder" aria-label="Home folder" onClick={() => void load(null)}>
          <Home className="h-4 w-4" />
        </Button>
        <Button
          type="button"
          variant="outline"
          size="icon"
          className="shrink-0"
          title="Parent folder"
          aria-label="Parent folder"
          disabled={!listing?.parent}
          onClick={() => void load(listing?.parent ?? null)}
        >
          <CornerLeftUp className="h-4 w-4" />
        </Button>
        <Input
          aria-label="Folder path"
          value={pathInput}
          autoCapitalize="none"
          autoCorrect="off"
          spellCheck={false}
          onChange={(event) => setPathInput(event.target.value)}
          className="font-mono text-xs"
        />
        <Button type="submit" variant="outline" size="default" disabled={!pathInput.trim()}>
          Go
        </Button>
      </form>

      {error && (
        <p role="alert" className="break-words text-sm text-destructive">
          {error}
        </p>
      )}

      <div className="relative h-72 min-h-0 overflow-y-auto rounded-md border" aria-busy={loading}>
        {loading && (
          <div className="absolute inset-0 flex items-center justify-center bg-background/60">
            <Loader2 className="h-5 w-5 animate-spin text-muted-foreground" />
          </div>
        )}
        <ul className="p-1" aria-label="Files and folders">
          {listing?.entries.map((entry) => {
            const selectable = !options.directory && matchesFilters(entry.name, options.filters)
            const isSelected = selected.includes(entry.path)
            return (
              <li key={entry.path}>
                <button
                  type="button"
                  disabled={!entry.is_dir && !selectable}
                  aria-pressed={entry.is_dir ? undefined : isSelected}
                  onClick={() => (entry.is_dir ? void load(entry.path) : toggleFile(entry.path))}
                  onDoubleClick={() => {
                    if (!entry.is_dir && !options.multiple) pathPicker.complete([entry.path])
                  }}
                  className={cn(
                    "flex w-full items-center gap-2 rounded-sm px-2 py-1 text-left text-sm hover:bg-accent disabled:pointer-events-none disabled:opacity-40",
                    isSelected && "bg-accent text-accent-foreground",
                  )}
                >
                  {entry.is_dir ? (
                    <Folder className="h-4 w-4 shrink-0 text-muted-foreground" />
                  ) : (
                    <File className="h-4 w-4 shrink-0 text-muted-foreground" />
                  )}
                  <span className="min-w-0 flex-1 truncate">{entry.name}</span>
                  {!entry.is_dir && entry.size !== null && (
                    <span className="shrink-0 text-xs text-muted-foreground">{formatBytes(entry.size)}</span>
                  )}
                  {isSelected && <Check className="h-4 w-4 shrink-0" />}
                </button>
              </li>
            )
          })}
          {listing && listing.entries.length === 0 && !loading && (
            <li className="px-2 py-1 text-sm text-muted-foreground">This folder is empty</li>
          )}
        </ul>
      </div>

      <DialogFooter className="gap-2">
        <Button type="button" variant="outline" size="default" onClick={() => pathPicker.complete([])}>
          Cancel
        </Button>
        {options.directory ? (
          <Button type="button" size="default" disabled={loading || (!listing && !pathInput.trim())} onClick={() => void chooseFolder()}>
            Choose this folder
          </Button>
        ) : (
          <Button type="button" size="default" disabled={loading || selected.length === 0} onClick={() => pathPicker.complete(selected)}>
            Choose {options.multiple ? "files" : "file"}
          </Button>
        )}
      </DialogFooter>
    </>
  )
}
