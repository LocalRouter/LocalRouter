import { useState, type ReactNode } from 'react'
import { ChevronRight, Image as ImageIcon, Paperclip, Wrench, CornerDownRight, Brain, Ban, ChevronsDownUp, ChevronsUpDown } from 'lucide-react'
import { JsonTree } from '@/components/shared/JsonTree'
import { PagedItems } from '@/components/shared/PagedItems'
import { cn } from '@/lib/utils'
import { SmartText } from './formatted-text'
import { messageText, type DisplayMessage, type MessageBlock } from './llm-messages'

const ROLE_COLORS: Record<string, string> = {
  system: 'bg-purple-500/10 text-purple-700 dark:text-purple-400 border-purple-500/20',
  developer: 'bg-purple-500/10 text-purple-700 dark:text-purple-400 border-purple-500/20',
  user: 'bg-blue-500/10 text-blue-700 dark:text-blue-400 border-blue-500/20',
  assistant: 'bg-green-500/10 text-green-700 dark:text-green-400 border-green-500/20',
  tool: 'bg-orange-500/10 text-orange-700 dark:text-orange-400 border-orange-500/20',
  function: 'bg-orange-500/10 text-orange-700 dark:text-orange-400 border-orange-500/20',
}

/** Messages longer than this start collapsed so the conversation stays scannable. */
const COLLAPSE_CHARS = 4_000

function ToolArgs({ args }: { args: unknown }) {
  if (args == null || (typeof args === 'object' && Object.keys(args as object).length === 0)) {
    return <span className="text-[10px] italic text-muted-foreground">no arguments</span>
  }
  if (typeof args === 'string') return <SmartText text={args} />
  return <JsonTree data={args} className="max-h-[400px]" />
}

function Block({ block }: { block: MessageBlock }) {
  switch (block.kind) {
    case 'text':
      return <SmartText text={block.text} />
    case 'refusal':
      return <div className="flex items-start gap-1.5 text-destructive"><Ban className="mt-0.5 h-3.5 w-3.5 shrink-0" /><span className="whitespace-pre-wrap">{block.text}</span></div>
    case 'reasoning':
      return (
        <details className="group/reasoning rounded border border-dashed bg-muted/30">
          <summary className="flex cursor-pointer list-none items-center gap-1.5 px-2 py-1 text-[11px] text-muted-foreground [&::-webkit-details-marker]:hidden">
            <ChevronRight className="h-3 w-3 transition-transform group-open/reasoning:rotate-90" />
            <Brain className="h-3 w-3" />
            {block.redacted ? 'Reasoning (encrypted)' : `Reasoning · ${block.text.length.toLocaleString()} chars`}
          </summary>
          {!block.redacted && <div className="border-t px-2 py-1.5"><SmartText text={block.text} /></div>}
        </details>
      )
    case 'image':
      return <div className="flex items-center gap-1.5 text-[11px] text-muted-foreground"><ImageIcon className="h-3.5 w-3.5 shrink-0" /><span className="break-all">{block.source}</span></div>
    case 'file':
      return <div className="flex items-center gap-1.5 text-[11px] text-muted-foreground"><Paperclip className="h-3.5 w-3.5 shrink-0" />{block.label}</div>
    case 'tool_call':
      return (
        <div className="rounded border-l-2 border-blue-500/50 bg-blue-500/5 px-2 py-1.5 space-y-1" data-testid="tool-call">
          <div className="flex items-center gap-1.5 text-[11px]">
            <Wrench className="h-3 w-3 text-blue-500" />
            <code className="font-mono font-medium">{block.name}</code>
            {block.id && <code className="ml-auto truncate font-mono text-[10px] text-muted-foreground">{block.id}</code>}
          </div>
          <ToolArgs args={block.args} />
        </div>
      )
    case 'tool_result':
      return (
        <div className={cn('rounded border-l-2 px-2 py-1.5 space-y-1', block.isError ? 'border-destructive/60 bg-destructive/5' : 'border-orange-500/50 bg-orange-500/5')} data-testid="tool-result">
          <div className="flex items-center gap-1.5 text-[11px] text-muted-foreground">
            <CornerDownRight className="h-3 w-3" />
            {block.isError ? 'Tool error' : 'Tool result'}
            {block.name && <code className="font-mono text-foreground">{block.name}</code>}
            {block.id && <code className="ml-auto truncate font-mono text-[10px]">{block.id}</code>}
          </div>
          {block.content.length === 0 ? <span className="text-[10px] italic text-muted-foreground">empty</span> : block.content.map((inner, i) => <Block key={i} block={inner} />)}
        </div>
      )
    case 'data':
      return <div className="space-y-1"><div className="text-[10px] font-mono text-muted-foreground">{block.label}</div><JsonTree data={block.value} className="max-h-[400px]" /></div>
  }
}

function blockSummary(message: DisplayMessage): string {
  const calls = message.blocks.filter(b => b.kind === 'tool_call').map(b => (b as { name: string }).name)
  if (calls.length && !message.blocks.some(b => b.kind === 'text')) return `calls ${calls.join(', ')}`
  return messageText(message).replace(/\s+/g, ' ').trim().slice(0, 160)
}

export function MessageCard({ message, index, highlight, defaultOpen }: { message: DisplayMessage; index?: number; highlight?: string; defaultOpen?: boolean }) {
  const size = messageText(message).length
  const [open, setOpen] = useState(defaultOpen ?? size <= COLLAPSE_CHARS)
  return (
    <div className={cn('min-w-0 overflow-hidden rounded-md border text-xs', highlight && 'ring-1 ring-primary/40')} data-testid="message-card" data-role={message.role}>
      <button
        type="button"
        onClick={() => setOpen(o => !o)}
        aria-expanded={open}
        className={cn('flex w-full items-center gap-2 border-b px-2 py-1 text-left', ROLE_COLORS[message.role] || 'bg-muted')}
      >
        <ChevronRight className={cn('h-3 w-3 shrink-0 transition-transform', open && 'rotate-90')} />
        {index != null && <span className="text-[10px] tabular-nums opacity-60">#{index + 1}</span>}
        <span className="text-[11px] font-medium">{message.role}</span>
        {message.name && <span className="font-mono text-[10px] opacity-70">{message.name}</span>}
        {message.toolCallId && <span className="truncate font-mono text-[10px] opacity-70">← {message.toolCallId}</span>}
        {highlight && <span className="rounded bg-primary/15 px-1 text-[10px] font-medium text-primary">{highlight}</span>}
        {!open && <span className="min-w-0 flex-1 truncate text-[11px] font-normal text-muted-foreground">{blockSummary(message)}</span>}
        <span className="ml-auto shrink-0 text-[10px] tabular-nums opacity-60">{size.toLocaleString()} chars</span>
      </button>
      {open && <div className="space-y-2 px-3 py-2.5">{message.blocks.map((block, i) => <Block key={i} block={block} />)}</div>}
    </div>
  )
}

/** Every message, in order, each formatted for its content (Markdown, JSON, tool calls, …). */
export function Conversation({ messages, highlightIndex, highlightLabel, label = 'Messages', toolbar }: {
  messages: DisplayMessage[]
  highlightIndex?: number
  highlightLabel?: string
  label?: string
  toolbar?: ReactNode
}) {
  // Remounting the cards applies an expand/collapse-all choice to each of them.
  const [all, setAll] = useState<{ open: boolean; generation: number } | null>(null)
  return (
    <section aria-label={label} className="space-y-2">
      <div className="flex items-center gap-2">
        <h3 className="text-[11px] font-semibold uppercase tracking-wide text-muted-foreground">{label} ({messages.length})</h3>
        <div className="ml-auto flex items-center gap-1">
          {messages.length > 1 && <>
            <button type="button" className="flex items-center gap-1 rounded px-1.5 py-0.5 text-[10px] text-muted-foreground hover:bg-muted hover:text-foreground" onClick={() => setAll(a => ({ open: true, generation: (a?.generation ?? 0) + 1 }))}><ChevronsUpDown className="h-3 w-3" />Expand all</button>
            <button type="button" className="flex items-center gap-1 rounded px-1.5 py-0.5 text-[10px] text-muted-foreground hover:bg-muted hover:text-foreground" onClick={() => setAll(a => ({ open: false, generation: (a?.generation ?? 0) + 1 }))}><ChevronsDownUp className="h-3 w-3" />Collapse all</button>
          </>}
          {toolbar}
        </div>
      </div>
      <div className="space-y-2">
        <PagedItems items={messages} label={label} pageSize={50}>{(message, index) => (
          <MessageCard
            key={`${all?.generation ?? 0}-${index}`}
            message={message}
            index={index}
            defaultOpen={all?.open}
            highlight={index === highlightIndex ? highlightLabel : undefined}
          />
        )}</PagedItems>
      </div>
    </section>
  )
}
