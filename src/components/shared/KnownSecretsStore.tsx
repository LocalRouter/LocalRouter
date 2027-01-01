import { useCallback, useEffect, useState } from 'react'
import { invoke } from '@tauri-apps/api/core'
import { Loader2, Trash2 } from 'lucide-react'
import { toast } from 'sonner'
import { Button } from '@/components/ui/Button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/Card'
import { AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle } from '@/components/ui/alert-dialog'
import { listenSafe } from '@/hooks/useTauriListener'
import type { KnownSecret, KnownSecretsOverview, PasswordManagerInfo, RemoveKnownSecretsParams } from '@/types/tauri-commands'

const PAGE = 25
const date = (seconds: number) => new Date(seconds * 1000).toLocaleDateString()
const count = (n: number) => `${n} ${n === 1 ? 'secret' : 'secrets'}`

/** Entries of each origin; one that has several is listed with each of them. */
function bySource(entries: KnownSecret[]): [string, KnownSecret[]][] {
  const groups = new Map<string, KnownSecret[]>()
  for (const entry of entries) {
    for (const source of new Set(entry.origins.map(origin => origin.source))) {
      groups.set(source, [...(groups.get(source) ?? []), entry])
    }
  }
  return [...groups].sort(([a], [b]) => a.localeCompare(b))
}

interface Removal extends RemoveKnownSecretsParams { label: string }

/** The secrets that are redacted for every client, whatever its scanning setting. */
export function KnownSecretsStore() {
  const [overview, setOverview] = useState<KnownSecretsOverview | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [shown, setShown] = useState<Record<string, number>>({})
  const [removal, setRemoval] = useState<Removal | null>(null)
  const [removing, setRemoving] = useState(false)
  const [managers, setManagers] = useState<PasswordManagerInfo[]>([])

  const load = useCallback(async () => {
    try {
      setOverview(await invoke<KnownSecretsOverview>('get_known_secrets'))
      setError(null)
    } catch (error) { setError(String(error)) }
  }, [])
  const loadManagers = useCallback(() => {
    invoke<PasswordManagerInfo[]>('list_password_managers')
      .then(setManagers)
      .catch(error => console.error('Failed to load password managers:', error))
  }, [])
  useEffect(() => {
    void load()
    loadManagers()
    const listeners = [
      listenSafe('secret-store-changed', () => { void load() }),
      listenSafe('password-managers-changed', () => { loadManagers(); void load() }),
    ]
    return () => listeners.forEach(listener => listener.cleanup())
  }, [load, loadManagers])
  const sourceName = (source: string) => source === 'marked' ? 'Marked as "Always redact"'
    : managers.find(manager => manager.id === source)?.name ?? 'A password manager that was removed'

  const confirm = async () => {
    if (!removal) return
    setRemoving(true)
    try {
      const removed = await invoke<number>('remove_known_secrets', { id: removal.id, source: removal.source } satisfies RemoveKnownSecretsParams)
      toast.success(`${count(removed)} removed`)
      await load()
    } catch (error) { setError(String(error)) }
    finally { setRemoving(false); setRemoval(null) }
  }

  const entries = overview?.entries ?? []
  return <>
    <Card>
      <CardHeader>
        <div className="flex flex-wrap items-center justify-between gap-3">
          <CardTitle>Always redacted</CardTitle>
          <Button variant="outline" size="sm" className="text-destructive" disabled={!entries.length || removing} onClick={() => setRemoval({ id: null, source: null, label: `all ${count(entries.length)}` })}><Trash2 className="mr-2 h-4 w-4" />Remove all</Button>
        </div>
        <CardDescription>These are redacted in the requests of every client, also of those with Secret Scanning off. LocalRouter only keeps a keyed fingerprint of each one, so it can recognise a secret but not show it. Passwords that a client read through a password manager are added by themselves. Very short and very common values are left out, since they occur in ordinary text.</CardDescription>
      </CardHeader>
      <CardContent className="space-y-4">
        {overview?.problem && <p className="rounded-md border border-amber-500/40 p-3 text-sm" role="status">{overview.problem}</p>}
        {error && <p className="rounded-md border border-destructive/30 p-3 text-sm text-destructive" role="status">{error}</p>}
        {!overview && !error && <p className="flex items-center gap-2 text-sm text-muted-foreground"><Loader2 className="h-4 w-4 animate-spin" />Loading…</p>}
        {overview && !entries.length && <p className="text-sm text-muted-foreground">Nothing yet. Choose &quot;Always redact this secret&quot; when LocalRouter finds one, or connect a password manager.</p>}
        {bySource(entries).map(([source, group]) => {
          const limit = shown[source] ?? PAGE
          return <section key={source} className="space-y-2" aria-label={sourceName(source)}>
            <div className="flex flex-wrap items-center justify-between gap-2">
              <h3 className="text-sm font-medium">{sourceName(source)} <span className="font-normal text-muted-foreground">· {count(group.length)}</span></h3>
              <Button variant="ghost" size="sm" className="text-destructive" disabled={removing} onClick={() => setRemoval({ id: null, source, label: `${count(group.length)} from "${sourceName(source)}"` })}>Remove these</Button>
            </div>
            <ul className="divide-y rounded-lg border">
              {group.slice(0, limit).map(entry => {
                const origin = entry.origins.find(origin => origin.source === source)
                return <li key={entry.id} className="flex items-center justify-between gap-3 p-3">
                  <div className="min-w-0">
                    <p className="truncate text-sm">{origin?.field} <code className="text-xs text-muted-foreground">{entry.id.slice(0, 12)}</code></p>
                    <p className="text-xs text-muted-foreground">Added {date(entry.added_at)} · {entry.last_seen_at ? `last redacted ${date(entry.last_seen_at)}` : 'not seen in a request yet'}</p>
                  </div>
                  <Button variant="ghost" size="sm" className="text-destructive" disabled={removing} aria-label="Stop redacting this secret" onClick={() => setRemoval({ id: entry.id, source: null, label: 'this secret' })}><Trash2 className="h-4 w-4" /></Button>
                </li>
              })}
            </ul>
            {group.length > limit && <Button variant="outline" size="sm" onClick={() => setShown(current => ({ ...current, [source]: limit + PAGE }))}>Show more</Button>}
          </section>
        })}
      </CardContent>
    </Card>
    <AlertDialog open={removal !== null} onOpenChange={open => { if (!open && !removing) setRemoval(null) }}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>Stop redacting?</AlertDialogTitle>
          <AlertDialogDescription>LocalRouter will no longer recognise {removal?.label}. From then on it is only redacted where Secret Scanning finds it, or when it comes from a password manager again.</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel disabled={removing}>Cancel</AlertDialogCancel>
          <AlertDialogAction className="bg-destructive text-destructive-foreground hover:bg-destructive/90" disabled={removing} onClick={event => { event.preventDefault(); void confirm() }}>{removing && <Loader2 className="mr-2 h-4 w-4 animate-spin" />}Remove</AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  </>
}
