import { useState, useEffect, useRef, useCallback } from "react"
import { invoke } from "@tauri-apps/api/core"
import { toast } from "sonner"
import { Monitor, BarChart3, ArrowUp, ArrowDown, X } from "lucide-react"
import { Card, CardContent, CardHeader, CardTitle, CardDescription } from "@/components/ui/Card"
import { Label } from "@/components/ui/label"
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group"
import { Checkbox } from "@/components/ui/checkbox"
import { Input } from "@/components/ui/Input"
import { Button } from "@/components/ui/Button"
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectLabel,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/Select"
import type {
  TrayGraphSettings,
  TrayStatsSettings,
  TrayStatsConfig,
  TraySource,
  TrayDisplay,
  TrayLabelMode,
  TrayColorMode,
  TrayResetIndicator,
  TrayUsageShows,
  TrayUsageMetric,
  TrayUsagePeriod,
  TrayLayout,
  UpdateTrayStatsConfigParams,
  RenderTrayStatsPreviewParams,
  ClientInfo,
  ProviderInstanceInfo,
  UsageSnapshot,
} from "@/types/tauri-commands"
import { useTauriListener } from "@/hooks/useTauriListener"
import { usageLabelSeed } from "@/views/dashboard/usage-format"
import { useIncrementalModels } from "@/hooks/useIncrementalModels"
import { InfoTooltip } from "@/components/ui/info-tooltip"
import { ResetMarkIcon } from "@/components/shared/ResetMarkIcon"

/** Static tray icon preview — LocalRouter logo in a rounded frame */
function StaticIconPreview() {
  return (
    <svg width="36" height="36" viewBox="0 0 32 32" fill="none" className="shrink-0">
      {/* Rounded border frame */}
      <rect x="0.5" y="0.5" width="31" height="31" rx="5.5" stroke="currentColor" strokeOpacity={0.5} fill="none" />
      {/* LocalRouter logo scaled to fit */}
      <g transform="translate(4, 4) scale(0.24)">
        <circle cx="20" cy="20" r="12" stroke="currentColor" strokeWidth="10" fill="none" />
        <circle cx="80" cy="80" r="12" stroke="currentColor" strokeWidth="10" fill="none" />
        <path
          d="M 32 22 C 75 15, 90 40, 50 50 C 10 60, 25 85, 68 78"
          stroke="currentColor"
          strokeWidth="10"
          strokeLinecap="round"
          fill="none"
        />
      </g>
    </svg>
  )
}

/** Animated activity graph preview — scrolling sparkline bars */
function GraphIconPreview() {
  const BAR_COUNT = 20
  const [bars, setBars] = useState<number[]>(() =>
    Array.from({ length: BAR_COUNT }, () => Math.random() * 0.8 + 0.1)
  )

  const tick = useCallback(() => {
    setBars(prev => {
      const next = prev.slice(1)
      // Generate next bar influenced by the previous value for smoother movement
      const last = prev[prev.length - 1]
      const delta = (Math.random() - 0.5) * 0.35
      const newVal = Math.max(0.05, Math.min(1, last + delta))
      next.push(newVal)
      return next
    })
  }, [])

  useEffect(() => {
    const id = setInterval(tick, 180)
    return () => clearInterval(id)
  }, [tick])

  const padding = 3
  const barAreaWidth = 36 - padding * 2
  const barAreaHeight = 32 - padding * 2
  const barWidth = barAreaWidth / BAR_COUNT

  return (
    <svg width="36" height="36" viewBox="0 0 36 36" fill="none" className="shrink-0">
      {/* Rounded border frame */}
      <rect x="0.5" y="0.5" width="35" height="35" rx="5.5" stroke="currentColor" strokeOpacity={0.5} fill="none" />
      {/* Animated bars */}
      {bars.map((h, i) => {
        const barH = h * barAreaHeight
        return (
          <rect
            key={i}
            x={padding + i * barWidth}
            y={padding + barAreaHeight - barH}
            width={Math.max(barWidth - 0.5, 0.5)}
            height={barH}
            fill="currentColor"
            opacity={0.7}
          />
        )
      })}
    </svg>
  )
}

/** Key that identifies a TraySource in React lists / lookups */
function sourceKey(s: TraySource): string {
  switch (s.kind) {
    case "all":
      return "all"
    case "client":
      return `client:${s.id}`
    case "provider":
      return `provider:${s.instance}`
    case "model":
      return `model:${s.id}`
    case "usage":
      return `usage:${s.account}|${s.window}`
  }
}

function sameSource(a: TraySource, b: TraySource): boolean {
  return sourceKey(a) === sourceKey(b)
}

/** Mirror of lr_config::normalize_tray_label */
function normalizeLabel(seed: string): string {
  return seed.replace(/[^A-Za-z0-9]/g, "").toUpperCase().slice(0, 4)
}

/** The actual tray icon, rendered by the backend for the current (unsaved) config */
function TrayStatsPreview({ config, refreshRateSecs }: { config: TrayStatsConfig; refreshRateSecs: number }) {
  const [png, setPng] = useState<string | null>(null)
  const [size, setSize] = useState<{ w: number; h: number } | null>(null)
  const [tick, setTick] = useState(0)
  const darkUi = document.documentElement.classList.contains("dark")

  // Dummy data scrolls at the configured refresh rate, like the real graph
  useEffect(() => {
    const id = setInterval(() => setTick((t) => t + 1), Math.max(1, refreshRateSecs) * 1000)
    return () => clearInterval(id)
  }, [refreshRateSecs])

  useEffect(() => {
    let cancelled = false
    const timer = setTimeout(async () => {
      try {
        const b64 = await invoke<string>("render_tray_stats_preview", {
          config,
          darkUi,
          tick,
        } satisfies RenderTrayStatsPreviewParams)
        if (!cancelled) setPng(b64)
      } catch (error) {
        console.error("Failed to render tray preview:", error)
      }
    }, 100)
    return () => {
      cancelled = true
      clearTimeout(timer)
    }
  }, [config, darkUi, tick])

  if (!png) return null
  // The menu bar scales the icon to 18pt tall; 18 CSS px is the same size here.
  const height = 18
  return (
    <div className="inline-flex items-center rounded-md border border-muted bg-muted/30 px-3 py-1.5">
      <img
        src={`data:image/png;base64,${png}`}
        alt="Tray icon preview"
        onLoad={(e) => setSize({ w: e.currentTarget.naturalWidth, h: e.currentTarget.naturalHeight })}
        style={{
          width: size ? (size.w * height) / size.h : undefined,
          height,
        }}
      />
    </div>
  )
}

/**
 * A color picker swatch. `value` null shows `fallback` faded (the automatic
 * color); picking stores a color, and the clear button goes back to automatic.
 */
function ColorSwatch({
  value,
  fallback,
  label,
  autoTitle,
  onChange,
}: {
  value: string | null
  fallback: string | null
  label: string
  autoTitle: string
  onChange: (color: string | null) => void
}) {
  return (
    <div className="flex items-center gap-0.5">
      <input
        type="color"
        aria-label={label}
        title={value ? label : autoTitle}
        value={value ?? fallback ?? "#888888"}
        onChange={(e) => onChange(e.target.value)}
        className={`h-7 w-8 cursor-pointer rounded border border-input bg-transparent p-0.5 ${
          value ? "" : "opacity-40"
        }`}
      />
      {value && (
        <Button
          variant="ghost"
          size="icon"
          className="h-6 w-6"
          title="Use the automatic color"
          onClick={() => onChange(null)}
        >
          <X className="h-3 w-3" />
        </Button>
      )}
    </div>
  )
}

function TrayStatsCard({ graphEnabled, refreshRateSecs }: { graphEnabled: boolean; refreshRateSecs: number }) {
  const [settings, setSettings] = useState<TrayStatsSettings | null>(null)
  const [clients, setClients] = useState<ClientInfo[]>([])
  const [providers, setProviders] = useState<ProviderInstanceInfo[]>([])
  const [usage, setUsage] = useState<UsageSnapshot | null>(null)
  const { models } = useIncrementalModels({ refreshOnMount: false })
  const loaded = useRef(false)
  const saveTimer = useRef<ReturnType<typeof setTimeout> | null>(null)

  useEffect(() => {
    ;(async () => {
      try {
        const [s, c, p, u] = await Promise.all([
          invoke<TrayStatsSettings>("get_tray_stats_settings"),
          invoke<ClientInfo[]>("list_clients").catch(() => [] as ClientInfo[]),
          invoke<ProviderInstanceInfo[]>("list_provider_instances").catch(() => [] as ProviderInstanceInfo[]),
          invoke<UsageSnapshot>("get_usage_limits").catch(() => null),
        ])
        setSettings(s)
        setClients(c)
        setProviders(p)
        setUsage(u)
        setTimeout(() => {
          loaded.current = true
        }, 0)
      } catch (error) {
        console.error("Failed to load tray stats settings:", error)
      }
    })()
  }, [])

  // Newly seen usage windows, and the tray items the backend added for them
  // (merged in so a later save here does not drop them).
  useTauriListener("usage-limits-changed", () => {
    invoke<UsageSnapshot>("get_usage_limits").then(setUsage).catch(() => {})
    invoke<TrayStatsSettings>("get_tray_stats_settings")
      .then((server) =>
        setSettings((prev) => {
          if (!prev) return prev
          const added = server.config.items.filter(
            (i) => !prev.config.items.some((p) => sameSource(p.source, i.source)),
          )
          if (added.length === 0) return prev
          return { ...prev, config: { ...prev.config, items: [...prev.config.items, ...added] } }
        }),
      )
      .catch(() => {})
  })

  const config = settings?.config
  const platform = settings?.platform
  const colorProviders = settings?.providers ?? []
  const colorMode = config?.color_mode === "color"

  /** A provider's color in effect: the user's pick, else its built-in color. */
  const providerColor = (name: string): string | null =>
    config?.provider_colors?.[name] ?? colorProviders.find((p) => p.name === name)?.default_color ?? null
  /** The provider a tray source belongs to, when exactly one (mirrors `TrayPalette::source_provider`). */
  const sourceProvider = (source: TraySource): string | null => {
    switch (source.kind) {
      case "provider":
        return source.instance
      case "model":
        return colorProviders.find((p) => source.id.startsWith(`${p.name}/`))?.name ?? null
      case "usage":
        return source.account.split(":")[0] || null
      default:
        return null
    }
  }
  const setProviderColor = (name: string, color: string | null) =>
    updateConfig((c) => {
      const next = { ...(c.provider_colors ?? {}) }
      if (color) next[name] = color
      else delete next[name]
      return { ...c, provider_colors: next }
    })

  const updateConfig = (patch: Partial<TrayStatsConfig> | ((c: TrayStatsConfig) => TrayStatsConfig)) => {
    setSettings((prev) => {
      if (!prev) return prev
      const next = typeof patch === "function" ? patch(prev.config) : { ...prev.config, ...patch }
      return { ...prev, config: next }
    })
  }

  // Debounced auto-save (label typing would otherwise save every keystroke)
  useEffect(() => {
    if (!loaded.current || !config) return
    if (saveTimer.current) clearTimeout(saveTimer.current)
    saveTimer.current = setTimeout(async () => {
      try {
        await invoke("update_tray_stats_config", { config } satisfies UpdateTrayStatsConfigParams)
      } catch (error: any) {
        console.error("Failed to save tray stats settings:", error)
        toast.error(`Failed to save: ${error.message || error}`)
      }
    }, 400)
    return () => {
      if (saveTimer.current) clearTimeout(saveTimer.current)
    }
  }, [config])

  if (!config || !platform) return null

  const clientName = (id: string) => clients.find((c) => c.client_id === id)?.name
  const usageWindow = (account: string, window: string) => {
    const a = usage?.accounts.find((x) => x.id === account)
    return { account: a, window: a?.windows.find((w) => w.id === window) }
  }
  const sourceName = (s: TraySource): string => {
    switch (s.kind) {
      case "all":
        return "All requests"
      case "client":
        return clientName(s.id) ?? `${s.id.slice(0, 8)}… (removed)`
      case "provider":
        return s.instance
      case "model":
        return s.id
      case "usage": {
        const { account, window } = usageWindow(s.account, s.window)
        return `${account?.title ?? s.account} · ${window?.label ?? s.window}`
      }
    }
  }
  const sourceExists = (s: TraySource): boolean =>
    s.kind !== "client" || clients.some((c) => c.client_id === s.id)
  const defaultLabel = (s: TraySource): string => {
    switch (s.kind) {
      case "all":
        return "ALL"
      case "client":
        return normalizeLabel(clientName(s.id) ?? s.id)
      case "provider":
        return normalizeLabel(s.instance)
      case "model":
        return normalizeLabel(s.id.split("/").pop() ?? s.id)
      case "usage":
        return usageLabelSeed(s.account, s.window)
    }
  }

  const has = (s: TraySource) => config.items.some((i) => sameSource(i.source, s))
  const addable: { group: string; source: TraySource; name: string }[] = [
    ...clients
      .filter((c) => !has({ kind: "client", id: c.client_id }))
      .map((c) => ({ group: "Clients", source: { kind: "client", id: c.client_id } as TraySource, name: c.name })),
    ...providers
      .filter((p) => !has({ kind: "provider", instance: p.instance_name }))
      .map((p) => ({
        group: "Providers",
        source: { kind: "provider", instance: p.instance_name } as TraySource,
        name: p.instance_name,
      })),
    ...(usage?.accounts ?? [])
      .filter((a) => !a.hidden)
      .flatMap((a) =>
        a.windows.map((w) => ({
          group: "Usage limits",
          source: { kind: "usage", account: a.id, window: w.id } as TraySource,
          name: `${a.title} · ${w.label}`,
        })),
      )
      .filter((x) => !has(x.source)),
    ...models
      .map((m) => `${m.provider}/${m.id}`)
      .filter((id, i, arr) => arr.indexOf(id) === i && !has({ kind: "model", id }))
      .map((id) => ({ group: "Models", source: { kind: "model", id } as TraySource, name: id })),
  ]
  const groups = ["Usage limits", "Clients", "Providers", "Models"].filter((g) =>
    addable.some((a) => a.group === g),
  )

  const move = (index: number, dir: -1 | 1) =>
    updateConfig((c) => {
      const items = [...c.items]
      const j = index + dir
      if (j < 0 || j >= items.length) return c
      ;[items[index], items[j]] = [items[j], items[index]]
      return { ...c, items }
    })

  const extendedHere = (config.layout === "auto" ? platform.default_layout : config.layout) === "extended"

  return (
    <Card>
      <CardHeader className="pb-3">
        <CardTitle className="text-sm flex items-center gap-2">
          <BarChart3 className="h-4 w-4" />
          Tray Stats
        </CardTitle>
        <CardDescription>
          Which clients, LLMs and usage limits the tray icon and tray menu report on, and how
        </CardDescription>
      </CardHeader>
      <CardContent className="space-y-5">
        {!extendedHere && (
          <p className="text-xs text-muted-foreground rounded-md border border-muted p-2">
            This desktop can only show a single square tray icon, so the icon keeps the global graph.
            Per-item usage is still listed in the tray menu.
          </p>
        )}

        {graphEnabled && (
          <div className="flex items-center gap-3">
            <TrayStatsPreview config={config} refreshRateSecs={refreshRateSecs} />
            <p className="text-xs text-muted-foreground">Preview at menu-bar size</p>
          </div>
        )}

        {/* Items */}
        <div className="space-y-2">
          <Label className="flex items-center gap-1">
            Items
            <InfoTooltip content="Each enabled item becomes one panel in the tray icon (up to 6) and one line in the tray menu. Request items (all, clients, providers, models) show traffic; usage limits show how much of a subscription window is used. Labels are up to 4 letters; clear one to show that panel without a label." />
          </Label>
          <div className="rounded-md border divide-y">
            {config.items.map((item, index) => {
              const key = sourceKey(item.source)
              const exists = sourceExists(item.source)
              const lastEnabled = item.enabled && config.items.filter((i) => i.enabled).length === 1
              return (
                <div key={key} className={`flex items-center gap-2 px-2 py-1.5 ${exists ? "" : "opacity-60"}`}>
                  <Checkbox
                    checked={item.enabled}
                    disabled={lastEnabled}
                    title={lastEnabled ? "At least one item must stay enabled" : undefined}
                    onCheckedChange={(v) =>
                      updateConfig((c) => ({
                        ...c,
                        items: c.items.map((i) => (sameSource(i.source, item.source) ? { ...i, enabled: v === true } : i)),
                      }))
                    }
                  />
                  {colorMode && (
                    <ColorSwatch
                      value={item.color}
                      fallback={(() => {
                        const p = sourceProvider(item.source)
                        return p ? providerColor(p) : null
                      })()}
                      label={`${sourceName(item.source)} color`}
                      autoTitle={
                        item.source.kind === "all"
                          ? "Automatic: stacked by provider colors"
                          : sourceProvider(item.source)
                            ? "Automatic: the provider's color"
                            : "Automatic: menu-bar color"
                      }
                      onChange={(color) =>
                        updateConfig((c) => ({
                          ...c,
                          items: c.items.map((i) => (sameSource(i.source, item.source) ? { ...i, color } : i)),
                        }))
                      }
                    />
                  )}
                  <Input
                    value={item.label ?? defaultLabel(item.source)}
                    placeholder="none"
                    title="Panel label; leave empty for no label on this panel"
                    maxLength={4}
                    className="h-7 w-16 font-mono uppercase text-xs placeholder:normal-case"
                    onChange={(e) =>
                      updateConfig((c) => ({
                        ...c,
                        items: c.items.map((i) =>
                          sameSource(i.source, item.source) ? { ...i, label: normalizeLabel(e.target.value) } : i,
                        ),
                      }))
                    }
                  />
                  <span className="flex-1 truncate text-sm">
                    <span className="text-muted-foreground text-xs mr-1.5">
                      {item.source.kind === "all"
                        ? ""
                        : item.source.kind === "client"
                          ? "client"
                          : item.source.kind === "usage"
                            ? "usage"
                            : item.source.kind}
                    </span>
                    {sourceName(item.source)}
                  </span>
                  <Button variant="ghost" size="icon" className="h-7 w-7" disabled={index === 0} onClick={() => move(index, -1)}>
                    <ArrowUp className="h-3.5 w-3.5" />
                  </Button>
                  <Button
                    variant="ghost"
                    size="icon"
                    className="h-7 w-7"
                    disabled={index === config.items.length - 1}
                    onClick={() => move(index, 1)}
                  >
                    <ArrowDown className="h-3.5 w-3.5" />
                  </Button>
                  <Button
                    variant="ghost"
                    size="icon"
                    className="h-7 w-7"
                    disabled={item.source.kind === "all" || lastEnabled}
                    onClick={() =>
                      updateConfig((c) => ({ ...c, items: c.items.filter((i) => !sameSource(i.source, item.source)) }))
                    }
                  >
                    <X className="h-3.5 w-3.5" />
                  </Button>
                </div>
              )
            })}
          </div>
          <div className="flex items-center gap-3">
            <Select
              value=""
              onValueChange={(key) => {
                const entry = addable.find((a) => sourceKey(a.source) === key)
                if (entry) updateConfig((c) => ({ ...c, items: [...c.items, { source: entry.source, enabled: true, label: null, color: null }] }))
              }}
            >
              <SelectTrigger className="w-96 max-w-full">
                <SelectValue placeholder="Add new…" />
              </SelectTrigger>
              <SelectContent>
                {groups.map((g, gi) => (
                  <SelectGroup key={g}>
                    <SelectLabel
                      className={`text-[11px] font-semibold uppercase tracking-wide text-muted-foreground ${
                        gi > 0 ? "mt-1 border-t border-border pt-2" : ""
                      }`}
                    >
                      {g}
                    </SelectLabel>
                    {addable
                      .filter((a) => a.group === g)
                      .map((a) => (
                        <SelectItem key={sourceKey(a.source)} value={sourceKey(a.source)}>
                          {a.name}
                        </SelectItem>
                      ))}
                  </SelectGroup>
                ))}
                {groups.length === 0 && (
                  <div className="px-2 py-1.5 text-xs text-muted-foreground">Nothing left to add</div>
                )}
              </SelectContent>
            </Select>
          </div>
        </div>

        {/* Display */}
        <div className="grid grid-cols-1 sm:grid-cols-[minmax(0,1fr)_auto] gap-3 items-end">
          <div className="space-y-1.5">
            <Label className="text-xs flex items-center gap-1">
              Display
              <InfoTooltip content="Graph: request items draw a sparkline of recent traffic; usage limits draw a gauge of the window's used share. Number: the figure as text (usage over the period, or the window's %)." />
            </Label>
            <Select
              value={config.display}
              disabled={!extendedHere}
              onValueChange={(v) => updateConfig({ display: v as TrayDisplay })}
            >
              <SelectTrigger>
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="graph">Graph</SelectItem>
                <SelectItem value="number">Number</SelectItem>
              </SelectContent>
            </Select>
          </div>
          <div className="space-y-1.5">
            <Label className="text-xs flex items-center gap-1">
              Labels
              <InfoTooltip content="Beside: label stacked next to the panel (graph at full size). Above: label on top of the panel (graph at reduced height)." />
            </Label>
            <RadioGroup
              value={config.labels}
              disabled={!extendedHere}
              onValueChange={(v) => updateConfig({ labels: v as TrayLabelMode })}
              className="flex items-center gap-4 h-9"
            >
              {(
                [
                  ["off", "Off"],
                  ["beside", "Beside"],
                  ["above", "Above"],
                ] as const
              ).map(([v, l]) => (
                <div key={v} className="flex items-center gap-1.5">
                  <RadioGroupItem value={v} id={`tray-labels-${v}`} />
                  <Label htmlFor={`tray-labels-${v}`} className="text-xs cursor-pointer">
                    {l}
                  </Label>
                </div>
              ))}
            </RadioGroup>
          </div>
        </div>

        {/* Colors */}
        <div className="space-y-1.5">
          <Label className="text-xs flex items-center gap-1">
            Colors
            <InfoTooltip content="Monochrome: one tint that follows the menu bar's light or dark appearance. Color: every provider has its own color (Anthropic orange and OpenAI blue by default; pick any below). The All graph stacks each provider's traffic, Anthropic at the bottom and OpenAI above it; provider, model and usage panels use their provider's color; and any item can have its own color. Traffic through the HTTPS proxy (Claude Code, Codex) counts toward its vendor." />
          </Label>
          <RadioGroup
            value={config.color_mode}
            onValueChange={(v) => updateConfig({ color_mode: v as TrayColorMode })}
            className="flex items-center gap-4 h-9"
          >
            {(
              [
                ["monochrome", "Monochrome"],
                ["color", "Color"],
              ] as const
            ).map(([v, l]) => (
              <div key={v} className="flex items-center gap-1.5">
                <RadioGroupItem value={v} id={`tray-colors-${v}`} />
                <Label htmlFor={`tray-colors-${v}`} className="text-xs cursor-pointer">
                  {l}
                </Label>
              </div>
            ))}
          </RadioGroup>
          {colorMode && colorProviders.length > 0 && (
            <div className="space-y-1 pt-1">
              <p className="text-xs text-muted-foreground">
                Provider colors — the All graph stacks these bottom to top; provider, model and usage panels use their
                provider&apos;s color. Set a color on an item above to override its panel.
              </p>
              <div className="grid grid-cols-1 sm:grid-cols-2 gap-x-4 gap-y-1">
                {colorProviders.map((p) => (
                  <div key={p.name} className="flex items-center gap-2">
                    <ColorSwatch
                      value={config.provider_colors?.[p.name] ?? null}
                      fallback={p.default_color}
                      label={`${p.name} color`}
                      autoTitle={`Built-in color (${p.default_color})`}
                      onChange={(color) => setProviderColor(p.name, color)}
                    />
                    <span className="text-xs truncate">
                      {p.name}
                      {p.proxy && <span className="text-muted-foreground"> · via proxy</span>}
                      {!p.stacked && <span className="text-muted-foreground"> · usage only</span>}
                    </span>
                  </div>
                ))}
              </div>
            </div>
          )}
        </div>

        {/* Usage limits: used or remaining */}
        <div className="space-y-1.5">
          <Label className="text-xs flex items-center gap-1">
            Usage limits show
            <InfoTooltip content="Used: gauges fill up and numbers show how much of each usage window is used. Remaining: gauges drain and numbers show how much is left. Applies to the tray icon, the tray menu and the tooltip." />
          </Label>
          <RadioGroup
            value={config.usage_shows ?? "used"}
            onValueChange={(v) => updateConfig({ usage_shows: v as TrayUsageShows })}
            className="flex items-center gap-4 h-9"
          >
            {(
              [
                ["used", "Used"],
                ["remaining", "Remaining"],
              ] as const
            ).map(([v, l]) => (
              <div key={v} className="flex items-center gap-1.5">
                <RadioGroupItem value={v} id={`tray-usage-shows-${v}`} />
                <Label htmlFor={`tray-usage-shows-${v}`} className="text-xs cursor-pointer">
                  {l}
                </Label>
              </div>
            ))}
          </RadioGroup>
        </div>

        {/* Usage resets: whether usage bars mark them */}
        <div className="space-y-1.5">
          <Label className="text-xs flex items-center gap-1">
            Usage reset mark
            <InfoTooltip content="A circular arrow inside a usage bar whose window one of the account's usage-limit resets clears, with a dot in its middle when LocalRouter will use one automatically at the limit. It sits in the empty part of the bar, or cut out of the fill when the bar is nearly full, so the bar keeps its width. The Usage menu and the Dashboard use the same icons." />
          </Label>
          <RadioGroup
            value={config.reset_indicator ?? "arrow"}
            onValueChange={(v) => updateConfig({ reset_indicator: v as TrayResetIndicator })}
            className="flex items-center gap-4 h-9"
          >
            {(
              [
                ["arrow", "Arrow", true],
                ["off", "None", false],
              ] as const
            ).map(([v, l, icon]) => (
              <div key={v} className="flex items-center gap-1.5">
                <RadioGroupItem value={v} id={`tray-reset-indicator-${v}`} />
                <Label htmlFor={`tray-reset-indicator-${v}`} className="text-xs cursor-pointer flex items-center gap-1">
                  {icon && <ResetMarkIcon className="h-3 w-3 text-muted-foreground" />}
                  {l}
                </Label>
              </div>
            ))}
          </RadioGroup>
        </div>

        {/* Metric & period */}
        <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <div className="space-y-1.5">
            <Label className="text-xs flex items-center gap-1">
              Metric
              <InfoTooltip content="What request panels show: the graph plots it over the recent window, the number is its total over the period below, and the menu lines lead with it. Usage limits always show the window's used share." />
            </Label>
            <Select value={config.metric} onValueChange={(v) => updateConfig({ metric: v as TrayUsageMetric })}>
              <SelectTrigger>
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="tokens">Tokens</SelectItem>
                <SelectItem value="requests">Requests</SelectItem>
                <SelectItem value="cost">Cost</SelectItem>
              </SelectContent>
            </Select>
          </div>
          <div className="space-y-1.5">
            <Label className="text-xs flex items-center gap-1">
              Usage period
              <InfoTooltip content="Rolling window the request numbers and menu figures are summed over. The graph always shows the recent window set by the refresh rate above." />
            </Label>
            <Select value={config.usage_period} onValueChange={(v) => updateConfig({ usage_period: v as TrayUsagePeriod })}>
              <SelectTrigger>
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="hour">Last 1 hour</SelectItem>
                <SelectItem value="day">Last 24 hours</SelectItem>
                <SelectItem value="week">Last 7 days</SelectItem>
                <SelectItem value="month">Last 30 days</SelectItem>
              </SelectContent>
            </Select>
          </div>
        </div>

        {platform.os === "linux" && (
          <div className="space-y-1.5">
            <Label className="text-xs flex items-center gap-1">
              Layout
              <InfoTooltip content="Wide multi-panel icons and text beside the icon work on GNOME (AppIndicator extension). KDE and most other panels squash wide icons into a square — use Compact there." />
            </Label>
            <Select value={config.layout} onValueChange={(v) => updateConfig({ layout: v as TrayLayout })}>
              <SelectTrigger className="w-64">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="auto">Auto (detected: {platform.default_layout})</SelectItem>
                <SelectItem value="extended">Extended (wide icon + text)</SelectItem>
                <SelectItem value="compact">Compact (single square icon)</SelectItem>
              </SelectContent>
            </Select>
          </div>
        )}
      </CardContent>
    </Card>
  )
}

export function AppearanceTab() {
  const [settings, setSettings] = useState<TrayGraphSettings>({
    enabled: false,
    refresh_rate_secs: 10,
  })
  const loaded = useRef(false)

  useEffect(() => {
    loadSettings()
  }, [])

  // Auto-save whenever settings change (skip initial load)
  useEffect(() => {
    if (!loaded.current) return
    saveSettings(settings)
  }, [settings.enabled, settings.refresh_rate_secs])

  const loadSettings = async () => {
    try {
      const result = await invoke<TrayGraphSettings>("get_tray_graph_settings")
      setSettings(result)
      // Mark as loaded after state is set so the effect doesn't fire for initial load
      setTimeout(() => { loaded.current = true }, 0)
    } catch (error) {
      console.error("Failed to load tray graph settings:", error)
    }
  }

  const saveSettings = async (s: TrayGraphSettings) => {
    try {
      await invoke("update_tray_graph_settings", {
        enabled: s.enabled,
        refreshRateSecs: s.refresh_rate_secs,
      })
    } catch (error: any) {
      console.error("Failed to save appearance settings:", error)
      toast.error(`Failed to save: ${error.message || error}`)
    }
  }

  const calculateTimeWindow = (refreshRateSecs: number): string => {
    // 30 bars per panel (see GRAPH_WIDTH in crates/lr-core/src/control/tray_graph.rs)
    const totalSecs = 30 * refreshRateSecs
    if (totalSecs < 60) {
      return `${totalSecs} seconds`
    }
    const mins = Math.floor(totalSecs / 60)
    const secs = totalSecs % 60
    return secs > 0 ? `${mins}m ${secs}s` : `${mins} minute${mins > 1 ? "s" : ""}`
  }

  return (
    <div className="space-y-6 max-w-2xl">
      <Card>
        <CardHeader className="pb-3">
          <CardTitle className="text-sm flex items-center gap-2">
            <Monitor className="h-4 w-4" />
            Tray Icon
          </CardTitle>
          <CardDescription>
            Choose how the system tray icon displays activity
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          <div className="space-y-3">
            <Label className="flex items-center gap-1">
              Icon Mode
              <InfoTooltip content="Choose between a static tray icon or a live activity graph showing request throughput." />
            </Label>
            <RadioGroup
              value={settings.enabled ? "graph" : "static"}
              onValueChange={(value) =>
                setSettings({ ...settings, enabled: value === "graph" })
              }
            >
              <div className="flex items-start space-x-3">
                <RadioGroupItem value="static" id="mode-static" className="mt-0.5" />
                <div className="flex items-start gap-3">
                  <StaticIconPreview />
                  <div>
                    <Label htmlFor="mode-static" className="font-medium cursor-pointer">Static Icon</Label>
                    <p className="text-xs text-muted-foreground">
                      Clean icon with notification overlays for approvals, health issues, and updates
                    </p>
                  </div>
                </div>
              </div>
              <div className="flex items-start space-x-3">
                <RadioGroupItem value="graph" id="mode-graph" className="mt-0.5" />
                <div className="flex items-start gap-3">
                  <GraphIconPreview />
                  <div>
                    <Label htmlFor="mode-graph" className="font-medium cursor-pointer">Activity Graph</Label>
                    <p className="text-xs text-muted-foreground">
                      Live token usage sparkline that updates in real-time as requests flow through
                    </p>
                  </div>
                </div>
              </div>
            </RadioGroup>
          </div>

          {settings.enabled && (
            <div className="space-y-2 pl-6 border-l-2 border-muted">
              <Label className="flex items-center gap-1">
                Graph Refresh Rate
                <InfoTooltip content="How often the activity graph redraws. Faster rates show more detail but use slightly more CPU." />
              </Label>
              <Select
                value={settings.refresh_rate_secs.toString()}
                onValueChange={(value) =>
                  setSettings({ ...settings, refresh_rate_secs: parseInt(value) })
                }
              >
                <SelectTrigger>
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  <SelectItem value="1">Fast (1s refresh, 30s window)</SelectItem>
                  <SelectItem value="10">Medium (10s refresh, 5m window)</SelectItem>
                  <SelectItem value="60">Slow (60s refresh, 30m window)</SelectItem>
                </SelectContent>
              </Select>
              <p className="text-xs text-muted-foreground">
                Window: {calculateTimeWindow(settings.refresh_rate_secs)}
              </p>
            </div>
          )}
        </CardContent>
      </Card>

      <TrayStatsCard graphEnabled={settings.enabled} refreshRateSecs={settings.refresh_rate_secs} />
    </div>
  )
}
