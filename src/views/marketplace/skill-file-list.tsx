import { useState } from "react"
import { invoke } from "@tauri-apps/api/core"
import { ChevronDown, ChevronRight, FileText } from "lucide-react"
import { cn } from "@/lib/utils"
import type { MarketplacePreviewSkillFileParams, SkillFilePreview, SkillListing } from "@/types/tauri-commands"

type FileContent = SkillFilePreview | { error: string } | "loading"

/** The content of one file, or why it is not shown. */
export function SkillFileContent({ file }: { file: FileContent }) {
  if (file !== "loading" && "error" in file) {
    return <p role="alert" className="mx-3 mb-1 px-3 py-2 text-xs text-destructive break-words">{file.error}</p>
  }
  return (
    <>
      <pre className="mx-3 mb-1 px-3 py-2 text-[10px] leading-relaxed bg-muted/30 rounded border border-border/50 overflow-x-auto max-h-48 whitespace-pre-wrap break-words">
        {file === "loading" ? "Loading..." : file.content || "(empty file)"}
      </pre>
      {file !== "loading" && file.truncated && (
        <p className="mx-3 mb-1 text-xs text-muted-foreground">The file is longer: only its start is shown.</p>
      )}
    </>
  )
}

/** The files of a skill in the marketplace, to read before installing it. */
export function SkillFileList({ skill }: { skill: SkillListing }) {
  const [expanded, setExpanded] = useState<Record<string, FileContent>>({})

  const toggle = async (path: string) => {
    if (path in expanded) {
      setExpanded(({ [path]: _closed, ...rest }) => rest)
      return
    }
    // A file closed meanwhile stays closed.
    const show = (content: FileContent) => setExpanded(prev => (path in prev ? { ...prev, [path]: content } : prev))
    setExpanded(prev => ({ ...prev, [path]: "loading" }))
    try {
      show(await invoke<SkillFilePreview>("marketplace_preview_skill_file", {
        sourceUrl: skill.skill_md_url, skillName: skill.name, path,
      } satisfies MarketplacePreviewSkillFileParams))
    } catch (error) {
      show({ error: String(error) })
    }
  }

  return (
    <div className="rounded-md border border-border/50 bg-muted/20 py-1 max-h-64 overflow-y-auto">
      {["SKILL.md", ...skill.files.map(file => file.path)].map(path => {
        const content = expanded[path]
        const isSkillMd = path === "SKILL.md"
        return (
          <div key={path}>
            <button
              className="w-full flex items-center gap-1.5 py-1 px-3 text-xs hover:bg-muted/50 transition-colors text-left"
              aria-expanded={!!content}
              onClick={() => void toggle(path)}
            >
              {content
                ? <ChevronDown className="h-3 w-3 shrink-0 text-muted-foreground" />
                : <ChevronRight className="h-3 w-3 shrink-0 text-muted-foreground" />}
              <FileText className={cn("h-3.5 w-3.5 shrink-0", isSkillMd ? "text-amber-500" : "text-muted-foreground")} />
              <span className="truncate" title={path}>{path}</span>
              {isSkillMd && (
                <span className="text-[9px] px-1 py-0.5 rounded bg-amber-500/10 text-amber-800 dark:text-amber-400 font-medium uppercase ml-1">Definition</span>
              )}
            </button>
            {content && <SkillFileContent file={content} />}
          </div>
        )
      })}
    </div>
  )
}
