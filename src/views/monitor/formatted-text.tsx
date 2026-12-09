import { useState } from 'react'
import ReactMarkdown from 'react-markdown'
import remarkGfm from 'remark-gfm'
import { JsonTree } from '@/components/shared/JsonTree'
import { SectionedText, TEXT_SECTION_SIZE } from '@/components/shared/SectionedText'
import { markdownLinkComponents } from '@/components/shared/MarkdownLink'

export const MARKDOWN_STYLES =
  'text-xs leading-relaxed break-words [&_p]:my-1 [&_ul]:list-disc [&_ul]:ml-4 [&_ol]:list-decimal [&_ol]:ml-4 [&_li]:my-0.5 ' +
  '[&_code]:bg-muted [&_code]:px-1 [&_code]:py-0.5 [&_code]:rounded [&_code]:text-[11px] ' +
  '[&_pre]:bg-muted [&_pre]:p-2 [&_pre]:rounded [&_pre]:overflow-auto [&_pre>code]:bg-transparent [&_pre>code]:p-0 ' +
  '[&_h1]:font-bold [&_h1]:text-sm [&_h2]:font-bold [&_h3]:font-semibold [&_h1]:mt-2 [&_h2]:mt-2 [&_h3]:mt-1.5 ' +
  '[&_a]:text-primary [&_a]:underline [&_blockquote]:border-l-2 [&_blockquote]:border-border [&_blockquote]:pl-2 [&_blockquote]:text-muted-foreground ' +
  '[&_table]:border-collapse [&_th]:border [&_th]:border-border [&_th]:px-1.5 [&_td]:border [&_td]:border-border [&_td]:px-1.5'

/** Auto-detect the format of a text blob so we can render it appropriately. */
export function detectFormat(text: string): 'json' | 'markdown' | 'text' {
  const t = text.trim()
  if ((t.startsWith('{') && t.endsWith('}')) || (t.startsWith('[') && t.endsWith(']'))) {
    try {
      JSON.parse(t)
      return 'json'
    } catch { /* not json */ }
  }
  // Markdown markers: headings, fences, lists, links, blockquotes, emphasis, inline code, tables.
  if (/(^|\n)#{1,6}\s|```|(^|\n)\s*[-*+]\s|(^|\n)\s*\d+\.\s|\[[^\]]+\]\([^)]+\)|(^|\n)>\s|\*\*[^*]+\*\*|`[^`]+`|(^|\n)\|.+\|/.test(text)) {
    return 'markdown'
  }
  return 'text'
}

/**
 * Renders a text blob with format auto-detection (JSON / Markdown / plain) and,
 * for JSON and Markdown, a toggle to view the raw source.
 */
export function SmartText({ text }: { text: string }) {
  if (text.length > TEXT_SECTION_SIZE) return <SectionedText text={text} label="Large message" />
  return <FormattedText text={text} />
}

export function FormattedText({ text }: { text: string }) {
  const format = detectFormat(text)
  const [raw, setRaw] = useState(false)

  if (format === 'text') {
    return <div className="whitespace-pre-wrap break-words leading-relaxed">{text}</div>
  }

  return (
    <div className="space-y-1">
      <div className="flex items-center justify-end gap-1">
        <span className="text-[9px] uppercase tracking-wide text-muted-foreground/60">{format}</span>
        <button
          type="button"
          onClick={() => setRaw((r) => !r)}
          className="text-[10px] text-muted-foreground hover:text-foreground rounded border border-border/50 px-1"
        >
          {raw ? 'Rendered' : 'Raw'}
        </button>
      </div>
      {raw ? (
        <SectionedText className="whitespace-pre-wrap font-mono text-[11px]" text={format === 'json' ? formatJsonString(text) : text} />
      ) : format === 'json' ? (
        <JsonTree data={JSON.parse(text.trim())} />
      ) : (
        <div className={MARKDOWN_STYLES}>
          <ReactMarkdown remarkPlugins={[remarkGfm]} components={markdownLinkComponents}>{text}</ReactMarkdown>
        </div>
      )}
    </div>
  )
}

/** Pretty-print a JSON string. Returns the original string if parsing fails. */
export function formatJsonString(raw: string): string {
  try {
    return JSON.stringify(JSON.parse(raw), null, 2)
  } catch {
    return raw
  }
}
