import { isDesktopApp } from "@/lib/host"
import { useServerConnection } from "@/hooks/useServerConnection"
import { useEffect, useState } from 'react'
import { invoke } from '@tauri-apps/api/core'
import { toast } from 'sonner'
import { Clock3, Gauge, KeyRound, OctagonAlert, RefreshCw, Settings2 } from 'lucide-react'
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from '@/components/ui/alert-dialog'
import { MachineName } from '@/components/servers/ServerHostNotice'
import { Switch } from '@/components/ui/switch'
import ProviderIcon from '@/components/ProviderIcon'
import { ResetMarkIcon } from '@/components/shared/ResetMarkIcon'
import { Button } from '@/components/ui/Button'
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from '@/components/ui/tooltip'
import { cn } from '@/lib/utils'
import type {
  RedeemUsageResetParams,
  SetUsageAutoResetParams,
  UpdateUsageTrackingConfigParams,
  UsageAccountView,
  UsageResetEvent,
  UsageResetKindView,
  UsagePaceStatus,
  UsageQuotaView,
  UsageTrackingConfig,
  UsageWindowView,
} from '@/types/tauri-commands'
import {
  awaitingLimits,
  breakdownHint,
  breakdownSummary,
  displayTitle,
  formatAgo,
  formatCount,
  formatDuration,
  formatPercent,
  formatUsd,
  limitsUnreported,
  listedWindows,
  PACE_LABEL,
  paceSummary,
  quotaDetails,
  quotaShortLabel,
  resetDetail,
  routedSpend,
  SOURCE_LABEL,
  visibleAccounts,
  windowBreakdown,
  type WindowBreakdown,
} from './usage-format'
import { useUsageLimits } from './use-usage-limits'
import { CollapsibleSection, useCollapsed } from './collapsible-section'

const COLLAPSED_KEY = 'localrouter.dashboard.usage-limits.collapsed'

/** Status colors (reserved for pace; paired with an icon and tooltip label). */
const PACE_FILL: Record<UsagePaceStatus, string> = {
  ok: 'bg-emerald-500',
  warning: 'bg-amber-500',
  over: 'bg-red-500',
}
const PACE_TEXT: Record<UsagePaceStatus, string> = {
  ok: 'text-emerald-600 dark:text-emerald-400',
  warning: 'text-amber-600 dark:text-amber-400',
  over: 'text-red-600 dark:text-red-400',
}

/** Short window names for the one-line rows. */
function shortLabel(w: UsageWindowView): string {
  if (w.id === 'five_hour') return '5h'
  if (w.id === 'seven_day') return 'Week'
  if (w.id === 'monthly') return 'Month'
  if (w.id.startsWith('seven_day_')) return `Week · ${w.label.split('·').pop()?.trim() ?? ''}`
  return w.label
}

interface UsageLimitsProps {
  className?: string
  onOpenSettings?: () => void
}

/** Dashboard strip: one compact card per subscription / API account. */
export function UsageLimits({ className, onOpenSettings }: UsageLimitsProps) {
  const { snapshot, now, refresh, reload } = useUsageLimits()
  const [collapsed, toggle] = useCollapsed(COLLAPSED_KEY)
  const [refreshing, setRefreshing] = useState(false)

  const accounts = snapshot ? visibleAccounts(snapshot.accounts) : []
  const subscriptions = accounts.filter((a) => a.kind === 'subscription')
  const others = accounts.filter((a) => a.kind !== 'subscription')

  const onRefresh = async () => {
    setRefreshing(true)
    try {
      await refresh()
    } finally {
      window.setTimeout(() => setRefreshing(false), 600)
    }
  }

  return (
    <TooltipProvider delayDuration={150}>
      <CollapsibleSection
        ariaLabel="Usage limits"
        title="Usage limits"
        icon={Gauge}
        collapsed={collapsed}
        onToggle={toggle}
        className={className}
        summary={
          <>
            {collapsed && <CollapsedSummary accounts={subscriptions} />}
            {!collapsed && snapshot?.enabled && subscriptions.length === 0 && (
              <CliLoginsButton onEnabled={reload} />
            )}
          </>
        }
        actions={
          <>
            {onOpenSettings && (
              <Button
                variant="ghost"
                size="sm"
                className="h-7 w-7 p-0"
                onClick={onOpenSettings}
                aria-label="Usage settings"
              >
                <Settings2 className="h-3.5 w-3.5" />
              </Button>
            )}
            <Button
              variant="ghost"
              size="sm"
              className="h-7 w-7 p-0"
              onClick={onRefresh}
              disabled={!snapshot?.enabled}
              aria-label="Refresh usage"
            >
              <RefreshCw className={cn('h-3.5 w-3.5', refreshing && 'animate-spin')} />
            </Button>
          </>
        }
      >
        {snapshot !== null && (
          <div className="px-4 pb-3">
            {!snapshot.enabled ? (
              <DisabledState onEnabled={reload} />
            ) : accounts.length === 0 ? (
              <p className="text-xs text-muted-foreground">No usage seen yet.</p>
            ) : (
              <div className="grid gap-2 [grid-template-columns:repeat(auto-fit,minmax(min(100%,300px),1fr))]">
                {[...subscriptions, ...others].map((a) => (
                  <AccountCard
                    key={a.id}
                    account={a}
                    title={displayTitle(a, accounts)}
                    now={now}
                  />
                ))}
              </div>
            )}
          </div>
        )}
      </CollapsibleSection>
    </TooltipProvider>
  )
}

function CollapsedSummary({ accounts }: { accounts: UsageAccountView[] }) {
  const items = accounts
    .map((a) => ({ a, w: a.windows.find((w) => w.id === 'seven_day') }))
    .filter((x): x is { a: UsageAccountView; w: UsageWindowView } => !!x.w)
  if (items.length === 0) return null
  return (
    <div className="flex flex-wrap items-center gap-3 text-xs text-muted-foreground">
      {items.map(({ a, w }) => (
        <span key={a.id} className="flex items-center gap-1.5">
          <ProviderIcon providerId={a.provider} size={14} />
          <strong className="font-medium tabular-nums text-foreground">
            {w.stale ? '—' : formatPercent(w.used_percent)}
          </strong>
        </span>
      ))}
    </div>
  )
}

async function setConfig(change: Partial<UsageTrackingConfig>) {
  const current = await invoke<UsageTrackingConfig>('get_usage_tracking_config')
  await invoke('update_usage_tracking_config', {
    config: { ...current, ...change },
  } satisfies UpdateUsageTrackingConfigParams)
}

function DisabledState({ onEnabled }: { onEnabled: () => void }) {
  return (
    <div className="flex items-center gap-2 text-xs text-muted-foreground">
      Usage tracking is off.
      <Button
        size="sm"
        variant="outline"
        className="h-6 px-2 text-xs"
        onClick={async () => {
          try {
            await setConfig({ enabled: true })
            onEnabled()
          } catch (e) {
            toast.error(`Failed to enable usage tracking: ${e}`)
          }
        }}
      >
        Turn on
      </Button>
    </div>
  )
}

/** Offered while no subscription is known and CLI logins are not in use. */
function CliLoginsButton({ onEnabled }: { onEnabled: () => void }) {
  const { serverOnPhone } = useServerConnection()
  const [cliLogins, setCliLogins] = useState<boolean | null>(null)
  useEffect(() => {
    invoke<UsageTrackingConfig>('get_usage_tracking_config')
      .then((c) => setCliLogins(c.read_cli_logins))
      .catch(() => setCliLogins(null))
  }, [])
  if (cliLogins !== false || serverOnPhone) return null
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <Button
          size="sm"
          variant="outline"
          className="h-6 px-2 text-xs"
          onClick={async () => {
            try {
              await setConfig({ read_cli_logins: true })
              setCliLogins(true)
              onEnabled()
            } catch (e) {
              toast.error(`Failed to update settings: ${e}`)
            }
          }}
        >
          <KeyRound className="mr-1 h-3 w-3" />
          Use Claude Code &amp; Codex logins
        </Button>
      </TooltipTrigger>
      <TooltipContent className="max-w-xs text-xs">
        Ask Anthropic and OpenAI for your subscription usage with the CLIs&apos; saved logins on{" "}
        <MachineName local="this computer" />.
      </TooltipContent>
    </Tooltip>
  )
}

/** Shown while the provider is turning requests away. */
function StatusBadge({ status }: { status: string | null }) {
  if (status !== 'rejected') return null
  return (
    <span className="flex items-center gap-1 rounded-full bg-red-500/10 px-1.5 text-[11px] font-medium text-red-700 dark:text-red-300">
      <OctagonAlert className="h-3 w-3" /> Limited
    </span>
  )
}

function AccountCard({
  account: a,
  title,
  now,
}: {
  account: UsageAccountView
  title: string
  now: number
}) {
  const updated = Math.max(a.last_seen, ...a.windows.map((w) => w.updated_at))
  return (
    <article className="flex flex-col gap-1.5 rounded-lg border bg-background/40 px-3 py-2">
      <header className="flex items-center gap-1.5">
        <ProviderIcon providerId={a.provider} size={16} className="shrink-0" />
        <Tooltip>
          <TooltipTrigger asChild>
            <h3 className="truncate text-sm font-semibold">{title}</h3>
          </TooltipTrigger>
          <TooltipContent className="max-w-xs text-xs">
            {a.login_label && <>{a.login_label} · </>}
            {a.kind === 'subscription' ? 'Subscription' : 'API usage'}
            {a.monthly_price_usd !== null && <> · {formatUsd(a.monthly_price_usd)}/mo</>}
            {a.plan_overridden && ' · plan set by you'} · via{' '}
            {a.sources.map((s) => SOURCE_LABEL[s]).join(', ') || 'LocalRouter'} · updated{' '}
            {formatAgo(updated, now)}
          </TooltipContent>
        </Tooltip>
        <span className="ml-auto">
          <StatusBadge status={a.status} />
        </span>
      </header>

      {listedWindows(a.windows, now).map((w) => (
        <WindowRow key={w.id} window={w} now={now} />
      ))}
      {a.quotas.slice(0, MAX_QUOTA_ROWS).map((q) => (
        <QuotaRow key={q.id} quota={q} now={now} />
      ))}
      {a.credits && <CreditsRow credits={a.credits} />}
      {a.reset_state && <ResetsRow account={a} title={title} />}
      {awaitingLimits(a) && (
        <Tooltip>
          <TooltipTrigger asChild>
            <p className="w-fit text-xs text-muted-foreground" tabIndex={0}>
              No limits yet
            </p>
          </TooltipTrigger>
          <TooltipContent className="max-w-xs text-xs">
            They appear after the next request, or when LocalRouter asks the provider (Usage
            settings).
          </TooltipContent>
        </Tooltip>
      )}
      {limitsUnreported(a) && (
        <p className="text-xs text-muted-foreground">{a.provider_label} reports no limits</p>
      )}

      <RoutedSpend account={a} />
    </article>
  )
}

const ROW = 'grid grid-cols-[4.5rem_1fr_2.75rem_3.5rem] items-center gap-2 text-xs'
/** Rate limits shown per card (requests first, then tokens). */
const MAX_QUOTA_ROWS = 4

/**
 * Time left until a window or limit starts over: a clock and a compact
 * duration (`5d 15h`). The circular arrow is kept for usage resets.
 */
function ResetIn({ seconds }: { seconds: number | null }) {
  if (seconds === null || seconds <= 0) return <span />
  return (
    <span className="flex items-center justify-end gap-0.5 text-[11px] text-muted-foreground tabular-nums">
      <Clock3 className="h-2.5 w-2.5 shrink-0" aria-hidden />
      <span className="sr-only">Renews in </span>
      {formatDuration(seconds)}
    </span>
  )
}

/**
 * One window: label, used share and time to reset over the meter (even-pace
 * tick, projection shade), with the per-hour / per-day bars to the right.
 */
function WindowRow({ window: w, now }: { window: UsageWindowView; now: number }) {
  const used = Math.min(100, Math.max(0, w.used_percent))
  const projected =
    w.projected_percent !== null ? Math.min(100, Math.max(used, w.projected_percent)) : null
  const resetsIn = w.resets_at !== null && !w.stale ? w.resets_at - now / 1000 : null
  const breakdown = windowBreakdown(w)
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <div
          className="flex items-center gap-3 text-xs"
          tabIndex={0}
        >
          <div className="min-w-0 flex-1 space-y-1">
            <div className="grid grid-cols-[1fr_auto_3.75rem] items-baseline gap-2">
              <span className="truncate text-muted-foreground">{shortLabel(w)}</span>
              <span
                className={cn(
                  'text-right font-semibold tabular-nums',
                  !w.stale && w.pace !== 'ok' && PACE_TEXT[w.pace],
                )}
              >
                {w.stale ? '—' : formatPercent(w.used_percent)}
              </span>
              <ResetIn seconds={resetsIn} />
            </div>
            <div
              className="relative h-1.5 overflow-hidden rounded-full bg-muted"
              role="meter"
              aria-valuemin={0}
              aria-valuemax={100}
              aria-valuenow={w.stale ? undefined : Math.round(w.used_percent)}
              aria-label={`${w.label} usage, ${PACE_LABEL[w.pace]}`}
            >
              {!w.stale && projected !== null && projected > used && (
                <div
                  className={cn('absolute inset-y-0 left-0 rounded-full opacity-25', PACE_FILL[w.pace])}
                  style={{ width: `${projected}%` }}
                />
              )}
              {!w.stale && (
                <div
                  className={cn('absolute inset-y-0 left-0 rounded-full', PACE_FILL[w.pace])}
                  style={{ width: `${used}%` }}
                />
              )}
              {w.elapsed_fraction !== null && !w.stale && (
                <div
                  className="absolute inset-y-0 w-0.5 bg-foreground/60"
                  style={{ left: `calc(${Math.min(100, w.elapsed_fraction * 100)}% - 1px)` }}
                />
              )}
            </div>
          </div>
          {breakdown && <BreakdownBars breakdown={breakdown} />}
        </div>
      </TooltipTrigger>
      <TooltipContent className="max-w-xs space-y-1 text-xs">
        <p className="font-medium">
          {w.label} · {w.stale ? 'renewed' : `${w.used_percent.toFixed(1)}%`} · {PACE_LABEL[w.pace]}
        </p>
        {w.resets_at !== null && !w.stale && <p>{resetDetail(w.resets_at, now)}</p>}
        <p>{paceSummary(w, now)}</p>
        {breakdown && <p className="text-muted-foreground">{breakdownHint(w, breakdown.unit)}</p>}
        {w.elapsed_fraction !== null && !w.stale && (
          <p className="text-muted-foreground">Tick: even pace · shade: projection</p>
        )}
        <p className="text-muted-foreground">
          {SOURCE_LABEL[w.source]} · {formatAgo(w.updated_at, now)}
        </p>
      </TooltipContent>
    </Tooltip>
  )
}

/**
 * The window's bars, oldest first and ending at the reset: per hour for a
 * short window (including daily windows), per day for a week, per week for a month.
 * A full bar is twice the even-pace share; spans still ahead are a baseline.
 */
function BreakdownBars({ breakdown }: { breakdown: WindowBreakdown }) {
  const dense = breakdown.bars.length > 7
  // Keep every hourly bar, but leave enough room for two-digit axis labels.
  const labelEvery = dense ? Math.ceil(breakdown.bars.length / 6) : 1
  return (
    <div
      className="grid w-28 shrink-0 gap-0.5"
      style={{ gridTemplateColumns: `repeat(${breakdown.bars.length}, minmax(0, 1fr))` }}
      role="img"
      aria-label={breakdownSummary(breakdown)}
    >
      {breakdown.bars.map((b, i) => (
        <div key={i} className="flex min-w-0 flex-col items-center gap-0.5" aria-hidden>
          <div className="flex h-6 w-full items-end">
            {b.height === null ? (
              <div className="h-px w-full bg-muted-foreground/30" />
            ) : (
              <div
                className={cn(
                  'w-full rounded-t-[2px]',
                  b.current ? 'bg-foreground/70' : 'bg-foreground/35',
                )}
                style={{ height: `${b.height * 100}%`, minHeight: 2 }}
              />
            )}
          </div>
          <span
            className={cn(
              'text-[9px] leading-none tabular-nums',
              i % labelEvery !== 0 && 'invisible',
              b.current ? 'font-semibold text-foreground' : 'text-muted-foreground',
            )}
          >
            {b.label}
          </span>
        </div>
      ))}
    </div>
  )
}

/** One rate limit: label · used share · remaining count · time to full. */
function QuotaRow({ quota: q, now }: { quota: UsageQuotaView; now: number }) {
  const used = q.used_percent
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <div className={ROW} tabIndex={0}>
          <span className="truncate text-muted-foreground">{quotaShortLabel(q)}</span>
          <div
            className="h-1.5 overflow-hidden rounded-full bg-muted"
            role="meter"
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={used !== null ? Math.round(used) : undefined}
            aria-label={`${q.label} used`}
          >
            {used !== null && (
              <div
                className={cn(
                  'h-full rounded-full',
                  used >= 90 ? 'bg-amber-500' : 'bg-foreground/40',
                )}
                style={{ width: `${Math.min(100, used)}%` }}
              />
            )}
          </div>
          <span className="text-right tabular-nums">{formatCount(q.remaining)}</span>
          <ResetIn seconds={q.resets_at !== null ? q.resets_at - now / 1000 : null} />
        </div>
      </TooltipTrigger>
      <TooltipContent className="max-w-xs space-y-1 text-xs">
        {quotaDetails(q, now).map((line, i) => (
          <p key={line} className={i === 0 ? 'font-medium' : undefined}>
            {line}
          </p>
        ))}
      </TooltipContent>
    </Tooltip>
  )
}

function CreditsRow({ credits: c }: { credits: NonNullable<UsageAccountView['credits']> }) {
  const amount = (v: number | null) =>
    c.currency === 'USD' || c.currency === null ? formatUsd(v) : `${v ?? '—'} ${c.currency}`
  let text: string
  if (c.limit_usd !== null && c.used_usd !== null) {
    text = `${amount(c.used_usd)} / ${amount(c.limit_usd)}`
  } else if (c.balance_usd !== null) {
    text = c.currency === null ? `${c.balance_usd} left` : `${amount(c.balance_usd)} left`
  } else if (c.used_usd !== null) {
    text = `${amount(c.used_usd)} used`
  } else {
    text = c.unlimited ? 'Unlimited' : '—'
  }
  return (
    <div className="flex items-baseline gap-2 text-xs">
      <span className="text-muted-foreground">{c.label}</span>
      <span className="ml-auto tabular-nums">{text}</span>
    </div>
  )
}

/** `a` or `an` for `phrase` (by its first letter). */
function article(phrase: string): string {
  return /^[aeiou]/i.test(phrase) ? 'an' : 'a'
}

/** `3 Fable resets`, `1 full reset`. */
function kindCount(k: UsageResetKindView): string {
  return `${k.count} ${k.count === 1 ? k.name : `${k.name}s`}`
}

/** Why a kind of reset cannot be used now, if it cannot. */
function heldBack(k: UsageResetKindView): string | null {
  if (!k.usable_now) return 'usable at the limit'
  if (k.nothing_to_clear) return 'nothing to reset yet'
  return null
}

/** What the reset guard is doing, when worth saying. */
function resetStatus(a: UsageAccountView): string | null {
  const s = a.reset_state
  if (!s) return null
  if (s.phase === 'redeeming') return 'Using a reset…'
  if (s.phase === 'grace') return 'Reset used · taking effect'
  if (s.phase === 'spent' && s.auto) return 'Auto-reset waits for usage to recover'
  if (s.last && !s.last.ok) return `Last reset failed: ${s.last.outcome}`
  return null
}

/**
 * Usage-limit resets, one row per kind (what they clear) with its own "Use
 * one", and automatic use at the limit. The icons are the menu bar's reset
 * mark: the arrow for a reset, with the dot for auto-reset.
 */
function ResetsRow({ account: a, title }: { account: UsageAccountView; title: string }) {
  const [confirming, setConfirming] = useState<UsageResetKindView | null>(null)
  const [busy, setBusy] = useState(false)
  const state = a.reset_state!
  const kinds = a.reset_kinds.filter((k) => k.count > 0)
  const known = a.resets !== null
  const status = resetStatus(a)
  const redeeming = busy || state.phase === 'redeeming'

  const redeem = async (kind: UsageResetKindView) => {
    setBusy(true)
    try {
      const event = await invoke<UsageResetEvent>('redeem_usage_reset', {
        accountId: a.id,
        offerId: kind.offer_id,
      } satisfies RedeemUsageResetParams)
      if (event.ok) {
        toast.success(`${title}: ${kind.name} used (${event.outcome})`)
      } else {
        toast.error(`${title}: ${kind.name} not used (${event.outcome})`)
      }
    } catch (e) {
      toast.error(`${title}: ${e}`)
    } finally {
      setBusy(false)
    }
  }

  const setAuto = async (enabled: boolean) => {
    try {
      await invoke('set_usage_auto_reset', {
        accountId: a.id,
        enabled,
      } satisfies SetUsageAutoResetParams)
    } catch (e) {
      toast.error(`Failed to update auto-reset: ${e}`)
    }
  }

  const clearsLabel = (k: UsageResetKindView) => {
    const labels = k.windows
      .map((id) => a.windows.find((w) => w.id === id)?.label)
      .filter((l): l is string => !!l)
    return labels.length > 0 ? ` It clears ${labels.join(', ')}.` : ''
  }

  return (
    <div className="flex flex-col gap-1 text-xs">
      {kinds.length === 0 && (
        <div className="flex items-center gap-2 text-muted-foreground">
          <ResetMarkIcon className="h-3 w-3 shrink-0" />
          <span>{known ? 'No resets available' : 'Resets: not reported yet'}</span>
        </div>
      )}
      {kinds.map((k) => {
        const why = heldBack(k)
        return (
          <div key={`${k.offer_id ?? ''}|${k.clears.join(',')}`} className="flex items-center gap-2">
            <ResetMarkIcon className="h-3 w-3 shrink-0 text-muted-foreground" />
            <span className="truncate text-muted-foreground">
              {kindCount(k)}
              {why ? (
                <> · {why}</>
              ) : (
                k.expires_at !== null && (
                  <>
                    {' '}
                    · until{' '}
                    {new Date(k.expires_at * 1000).toLocaleDateString(undefined, {
                      month: 'short',
                      day: 'numeric',
                    })}
                  </>
                )
              )}
            </span>
            <Button
              size="sm"
              variant="outline"
              className="ml-auto h-6 shrink-0 px-2 text-xs"
              disabled={why !== null || redeeming}
              onClick={() => setConfirming(k)}
            >
              Use one
            </Button>
          </div>
        )
      })}
      <div className="flex items-center gap-2">
        <Tooltip>
          <TooltipTrigger asChild>
            <label className="flex cursor-pointer items-center gap-2 text-muted-foreground">
              <ResetMarkIcon armed className="h-3 w-3 shrink-0" />
              <Switch checked={state.auto} onCheckedChange={setAuto} aria-label="Auto-reset at limit" />
              Auto-reset at limit
            </label>
          </TooltipTrigger>
          <TooltipContent className="max-w-xs text-xs">
            When a request hits a usage limit that one of these resets clears, LocalRouter uses one and
            answers requests that hit the limit for the next minute with a retryable error, so clients
            retry once the reset takes effect. Another reset is used only after usage was seen below the
            limit again.{isDesktopApp() && " The menu bar marks a bar with this icon while it is on."}
          </TooltipContent>
        </Tooltip>
        {status && <span className="ml-auto truncate text-muted-foreground">{status}</span>}
      </div>

      <AlertDialog open={confirming !== null} onOpenChange={(open) => !open && setConfirming(null)}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>
              Use {confirming ? `${article(confirming.name)} ${confirming.name}` : 'a reset'}?
            </AlertDialogTitle>
            <AlertDialogDescription>
              {confirming && (
                <>
                  This uses one of {title}&apos;s {kindCount(confirming)}.{clearsLabel(confirming)} A used
                  reset cannot be given back.
                </>
              )}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>Cancel</AlertDialogCancel>
            <AlertDialogAction onClick={() => confirming && redeem(confirming)}>Use reset</AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </div>
  )
}

/** An API key's spend via LocalRouter over the last 24 hours, 7 days and 30 days. */
function RoutedSpend({ account: a }: { account: UsageAccountView }) {
  const spend = routedSpend(a)
  if (!spend) return null
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <div className="mt-0.5 border-t pt-1.5 text-xs" tabIndex={0}>
          <p className="flex items-baseline gap-2 text-[11px] text-muted-foreground">
            <span className="truncate">{spend.label}</span>
            {spend.note && <span className="ml-auto shrink-0 tabular-nums">{spend.note}</span>}
          </p>
          <dl className="mt-0.5 flex items-baseline gap-3">
            {spend.periods.map(([period, value]) => (
              <div key={period} className="flex items-baseline gap-1">
                <dt className="text-[11px] text-muted-foreground">{period}</dt>
                <dd className="font-medium tabular-nums">{formatUsd(value)}</dd>
              </div>
            ))}
          </dl>
        </div>
      </TooltipTrigger>
      <TooltipContent className="max-w-xs space-y-1 text-xs">
        {spend.hint.map((line) => (
          <p key={line}>{line}</p>
        ))}
      </TooltipContent>
    </Tooltip>
  )
}
