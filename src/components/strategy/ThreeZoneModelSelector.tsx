/**
 * ThreeZoneModelSelector - Three-zone drag-and-drop model selector
 *
 * Extends the DragThresholdModelSelector pattern to support three zones:
 * 1. Enabled (Strong) Models — priority-ordered, numbered 1..N
 * 2. Secondary Models — only visible when showSecondaryZone prop is true
 * 3. Disabled Models — searchable, sortable, grouped by provider
 */

import { useState, useMemo, useRef, useCallback } from "react"
import {
  DndContext,
  DragOverlay,
  closestCenter,
  KeyboardSensor,
  PointerSensor,
  useSensor,
  useSensors,
  DragStartEvent,
  DragEndEvent,
  DragOverEvent,
  useDroppable,
} from "@dnd-kit/core"
import {
  SortableContext,
  sortableKeyboardCoordinates,
  useSortable,
  verticalListSortingStrategy,
} from "@dnd-kit/sortable"
import { CSS } from "@dnd-kit/utilities"
import { GripVertical, Zap, Ban, Check, Search, ChevronRight, ChevronDown, ArrowUpDown, Brain, Eye, Wrench, Layers, Gift, SlidersHorizontal, Scale, ImageIcon } from "lucide-react"
import { cn } from "@/lib/utils"
import { Switch } from "@/components/ui/Toggle"
import { ModelPricingBadge } from "@/components/shared/model-pricing-badge"
import type { FreeTierKind } from "@/types/tauri-commands"
import type { Model, ModelPricingInfo } from "./DragThresholdModelSelector"

const getModelKey = (provider: string, modelId: string) => `${provider}::${modelId}`
const parseModelKey = (key: string): [string, string] => {
  const [provider, modelId] = key.split("::")
  return [provider, modelId]
}

type SortOption = 'name' | 'provider' | 'price-asc' | 'price-desc' | 'params-asc' | 'params-desc' | 'context-asc' | 'context-desc'

const SORT_OPTIONS: { value: SortOption; label: string }[] = [
  { value: 'name', label: 'Name' },
  { value: 'provider', label: 'Provider' },
  { value: 'price-asc', label: 'Price: Low \u2192 High' },
  { value: 'price-desc', label: 'Price: High \u2192 Low' },
  { value: 'params-asc', label: 'Params: Small \u2192 Large' },
  { value: 'params-desc', label: 'Params: Large \u2192 Small' },
  { value: 'context-desc', label: 'Context: Large \u2192 Small' },
  { value: 'context-asc', label: 'Context: Small \u2192 Large' },
]

/** Capability filters shown as toggle chips */
const CAPABILITY_FILTERS: { value: string; label: string; icon: typeof Eye }[] = [
  { value: 'vision', label: 'Vision', icon: Eye },
  { value: 'functioncalling', label: 'Functions', icon: Wrench },
  { value: 'embedding', label: 'Embedding', icon: Layers },
  { value: 'decision', label: 'Decision', icon: Scale },
  { value: 'imagegeneration', label: 'Image', icon: ImageIcon },
]

/** Parse formatted parameter count string (e.g. "7.0B", "13.5M") to a numeric value for sorting */
const parseParamCount = (s: string): number => {
  const match = s.match(/^([\d.]+)\s*([BMK]?)$/i)
  if (!match) return 0
  const num = parseFloat(match[1])
  switch (match[2].toUpperCase()) {
    case 'B': return num * 1e9
    case 'M': return num * 1e6
    case 'K': return num * 1e3
    default: return num
  }
}

interface ThreeZoneModelSelectorProps {
  availableModels: Model[]
  enabledModels: [string, string][]      // strong models, priority ordered
  secondaryModels: [string, string][]         // secondary models, ordered
  showSecondaryZone: boolean                  // controlled by caller
  onEnabledModelsChange: (models: [string, string][]) => void
  onSecondaryModelsChange: (models: [string, string][]) => void
  disabled?: boolean
  className?: string
  disableDragOverlay?: boolean
  modelPricing?: Record<string, ModelPricingInfo>
  modelParamCounts?: Record<string, string>
  freeTierKinds?: Record<string, FreeTierKind>
  modelCapabilities?: Record<string, string[]>
  modelContextWindows?: Record<string, number>
  /** When true, every model (including future ones) is allowed; the list only sets auto-router priority */
  allowAll?: boolean
  onAllowAllChange?: (allowed: boolean) => void
  /** Providers whose entire model list (including future models) is allowed */
  allowedProviders?: string[]
  onProviderAllowChange?: (provider: string, allowed: boolean) => void
}

// Sortable row component
function SortableRow({
  id,
  provider,
  modelId,
  index,
  zone,
  disabled,
  onToggle,
  pricing,
  freeTierKind,
  showProvider = true,
  accessible = false,
}: {
  id: string
  provider: string
  modelId: string
  index: number
  zone: 'enabled' | 'secondary' | 'disabled'
  disabled: boolean
  onToggle: () => void
  pricing?: ModelPricingInfo
  freeTierKind?: FreeTierKind
  showProvider?: boolean
  /** Model is not prioritized but still accessible via an allow-all / provider-wide rule */
  accessible?: boolean
}) {
  const {
    attributes,
    listeners,
    setNodeRef,
    transform,
    transition,
    isDragging,
  } = useSortable({ id, disabled })

  // Track pointer position to distinguish clicks from drags
  const pointerStartRef = useRef<{ x: number; y: number } | null>(null)

  const handlePointerDown = useCallback((e: React.PointerEvent) => {
    pointerStartRef.current = { x: e.clientX, y: e.clientY }
    // Call dnd-kit's onPointerDown if present
    listeners?.onPointerDown?.(e as any)
  }, [listeners])

  const handlePointerUp = useCallback((e: React.PointerEvent) => {
    if (disabled) return
    const start = pointerStartRef.current
    pointerStartRef.current = null
    if (!start) return
    // Only toggle if pointer didn't move more than the drag threshold
    const dx = e.clientX - start.x
    const dy = e.clientY - start.y
    if (Math.abs(dx) < 8 && Math.abs(dy) < 8) {
      onToggle()
    }
  }, [disabled, onToggle])

  const style = {
    transform: CSS.Transform.toString(transform),
    transition,
  }

  // Spread dnd-kit listeners but override onPointerDown with our wrapper
  const mergedListeners = { ...listeners, onPointerDown: handlePointerDown }

  return (
    <div
      ref={setNodeRef}
      style={style}
      {...attributes}
      {...mergedListeners}
      onPointerUp={handlePointerUp}
      className={cn(
        "flex items-center gap-3 px-3 py-2 border-b border-border/50 transition-colors",
        "cursor-grab active:cursor-grabbing touch-none select-none",
        zone === 'enabled' && "bg-background hover:bg-muted/30",
        zone === 'secondary' && "bg-purple-500/5 hover:bg-purple-500/10",
        zone === 'disabled' && "bg-muted/20 hover:bg-muted/40 text-muted-foreground",
        isDragging && "opacity-50 bg-primary/10 z-50",
        disabled && "opacity-60 cursor-default"
      )}
    >
      {/* Drag handle icon */}
      <GripVertical
        className={cn(
          "h-4 w-4 shrink-0 transition-colors",
          zone === 'disabled' ? "text-muted-foreground/30" : "text-muted-foreground/50"
        )}
      />

      {/* Priority number for enabled/secondary models, Ban icon for disabled */}
      <div className="w-6 text-center">
        {zone === 'enabled' ? (
          <span className="text-xs font-mono font-medium text-primary">{index + 1}</span>
        ) : zone === 'secondary' ? (
          <span className="text-xs font-mono font-medium text-purple-500">{index + 1}</span>
        ) : accessible ? (
          <Check className="h-3.5 w-3.5 text-emerald-500/70 mx-auto" />
        ) : (
          <Ban className="h-3.5 w-3.5 text-muted-foreground/50 mx-auto" />
        )}
      </div>

      {/* Model info + provider badge inline */}
      <div className="flex-1 min-w-0 flex items-center gap-2">
        <span
          className={cn(
            "text-sm font-mono truncate",
            zone === 'disabled' && "text-muted-foreground"
          )}
        >
          {modelId}
        </span>
        {zone === 'secondary' && (
          <span className="text-[10px] px-1.5 py-0.5 rounded bg-purple-500/10 text-purple-500 font-medium shrink-0">
            secondary
          </span>
        )}
        {showProvider && (
          <span
            className={cn(
              "text-xs px-2 py-0.5 rounded-full shrink-0",
              zone === 'disabled'
                ? "bg-muted/50 text-muted-foreground/70"
                : "bg-muted text-muted-foreground"
            )}
          >
            {provider}
          </span>
        )}
      </div>

      {/* Pricing badge */}
      {pricing && (
        <ModelPricingBadge
          inputPricePerMillion={pricing.input}
          outputPricePerMillion={pricing.output}
          freeTierKind={freeTierKind}
          freeModel={pricing.free}
        />
      )}
    </div>
  )
}

// Drag overlay item (what shows while dragging)
function DragOverlayItem({
  provider,
  modelId,
  zone,
  index,
  pricing,
  freeTierKind,
}: {
  provider: string
  modelId: string
  zone: 'enabled' | 'secondary' | 'disabled'
  index: number
  pricing?: ModelPricingInfo
  freeTierKind?: FreeTierKind
}) {
  return (
    <div
      className={cn(
        "flex items-center gap-3 px-3 py-2 border rounded-lg shadow-lg",
        zone === 'enabled' && "bg-background border-primary",
        zone === 'secondary' && "bg-purple-500/5 border-purple-500",
        zone === 'disabled' && "bg-muted/40 border-muted-foreground/30"
      )}
    >
      <GripVertical className="h-4 w-4 text-muted-foreground/50" />
      <div className="w-6 text-center">
        {zone === 'enabled' ? (
          <span className="text-xs font-mono font-medium text-primary">{index + 1}</span>
        ) : zone === 'secondary' ? (
          <span className="text-xs font-mono font-medium text-purple-500">{index + 1}</span>
        ) : (
          <Ban className="h-3.5 w-3.5 text-muted-foreground/50 mx-auto" />
        )}
      </div>
      <span className="text-sm font-mono flex-1">{modelId}</span>
      {zone === 'secondary' && (
        <span className="text-[10px] px-1.5 py-0.5 rounded bg-purple-500/10 text-purple-500 font-medium shrink-0">
          secondary
        </span>
      )}
      <span className="text-xs px-2 py-0.5 rounded-full bg-muted text-muted-foreground">
        {provider}
      </span>
      {pricing && (
        <ModelPricingBadge
          inputPricePerMillion={pricing.input}
          outputPricePerMillion={pricing.output}
          freeTierKind={freeTierKind}
          freeModel={pricing.free}
        />
      )}
    </div>
  )
}

// Droppable zone for the secondary threshold
function SecondaryThresholdDropZone({ isOver }: { isOver: boolean }) {
  const { setNodeRef } = useDroppable({ id: "secondary-threshold-zone" })

  return (
    <div
      ref={setNodeRef}
      className={cn(
        "relative border-y-2 border-dashed transition-all",
        isOver
          ? "border-purple-500 bg-purple-500/10 py-6"
          : "border-muted-foreground/30 py-3",
        "group"
      )}
    >
      <div className="flex items-center justify-center gap-2">
        <div className="h-px flex-1 bg-gradient-to-r from-transparent via-muted-foreground/30 to-transparent" />
        <span
          className={cn(
            "text-xs font-medium px-3 py-1 rounded-full transition-colors",
            isOver
              ? "bg-purple-500 text-white"
              : "bg-muted text-muted-foreground"
          )}
        >
          {isOver ? "Drop to add as secondary" : "Secondary Models"}
        </span>
        <div className="h-px flex-1 bg-gradient-to-r from-transparent via-muted-foreground/30 to-transparent" />
      </div>
    </div>
  )
}

// Droppable zone for the disabled threshold
function DisabledThresholdDropZone({ isOver }: { isOver: boolean }) {
  const { setNodeRef } = useDroppable({ id: "disabled-threshold-zone" })

  return (
    <div
      ref={setNodeRef}
      className={cn(
        "relative border-y-2 border-dashed transition-all",
        isOver
          ? "border-primary bg-primary/10 py-6"
          : "border-muted-foreground/30 py-3",
        "group"
      )}
    >
      <div className="flex items-center justify-center gap-2">
        <div className="h-px flex-1 bg-gradient-to-r from-transparent via-muted-foreground/30 to-transparent" />
        <span
          className={cn(
            "text-xs font-medium px-3 py-1 rounded-full transition-colors",
            isOver
              ? "bg-primary text-primary-foreground"
              : "bg-muted text-muted-foreground"
          )}
        >
          {isOver ? "Drop to disable" : "Disabled"}
        </span>
        <div className="h-px flex-1 bg-gradient-to-r from-transparent via-muted-foreground/30 to-transparent" />
      </div>
    </div>
  )
}

// Droppable zone wrapping disabled section
function DisabledDropZone({
  children,
  isOver,
}: {
  children: React.ReactNode
  isOver: boolean
}) {
  const { setNodeRef } = useDroppable({ id: "disabled-zone" })

  return (
    <div
      ref={setNodeRef}
      className={cn(
        "max-h-[400px] overflow-y-auto transition-colors",
        isOver && "bg-muted/40"
      )}
    >
      {children}
    </div>
  )
}

export function ThreeZoneModelSelector({
  availableModels,
  enabledModels,
  secondaryModels,
  showSecondaryZone,
  onEnabledModelsChange,
  onSecondaryModelsChange,
  disabled = false,
  className,
  disableDragOverlay = false,
  modelPricing,
  modelParamCounts,
  freeTierKinds,
  modelCapabilities,
  modelContextWindows,
  allowAll = false,
  onAllowAllChange,
  allowedProviders,
  onProviderAllowChange,
}: ThreeZoneModelSelectorProps) {
  const [activeId, setActiveId] = useState<string | null>(null)
  const [overZone, setOverZone] = useState<string | null>(null)
  const [disabledSearch, setDisabledSearch] = useState("")
  const [disabledSort, setDisabledSort] = useState<SortOption>('name')
  const [collapsedProviders, setCollapsedProviders] = useState<Set<string> | "all">("all")
  const [groupByProvider, setGroupByProvider] = useState(true)
  const [freeTierOnly, setFreeTierOnly] = useState(false)
  const [capabilityFilters, setCapabilityFilters] = useState<Set<string>>(new Set())
  const [showFilters, setShowFilters] = useState(false)

  const sensors = useSensors(
    useSensor(PointerSensor, {
      activationConstraint: {
        distance: 8,
      },
    }),
    useSensor(KeyboardSensor, {
      coordinateGetter: sortableKeyboardCoordinates,
    })
  )

  const allowedProviderSet = useMemo(
    () => new Set(allowedProviders ?? []),
    [allowedProviders]
  )

  /** Model in the bottom zone is still accessible via allow-all or a provider-wide rule */
  const isAccessible = useCallback(
    (provider: string) => allowAll || allowedProviderSet.has(provider),
    [allowAll, allowedProviderSet]
  )

  // Create sets of enabled and secondary models for quick lookup
  const enabledSet = useMemo(
    () => new Set(enabledModels.map(([p, m]) => getModelKey(p, m))),
    [enabledModels]
  )

  const secondarySet = useMemo(
    () => new Set(secondaryModels.map(([p, m]) => getModelKey(p, m))),
    [secondaryModels]
  )

  // Build lists with stable IDs
  const { enabledItems, secondaryItems, disabledItems, allItemsMap } = useMemo(() => {
    const enabled = enabledModels.map(([provider, modelId]) => ({
      id: getModelKey(provider, modelId),
      provider,
      modelId,
    }))

    const secondary = secondaryModels.map(([provider, modelId]) => ({
      id: getModelKey(provider, modelId),
      provider,
      modelId,
    }))

    const disabledList = availableModels
      .filter((m) => {
        const key = getModelKey(m.provider, m.id)
        return !enabledSet.has(key) && !secondarySet.has(key)
      })
      .map((m) => ({
        id: getModelKey(m.provider, m.id),
        provider: m.provider,
        modelId: m.id,
      }))
      .sort((a, b) => {
        const providerCompare = a.provider.localeCompare(b.provider)
        if (providerCompare !== 0) return providerCompare
        return a.modelId.localeCompare(b.modelId)
      })

    const map = new Map<string, { provider: string; modelId: string }>()
    for (const item of [...enabled, ...secondary, ...disabledList]) {
      map.set(item.id, { provider: item.provider, modelId: item.modelId })
    }

    return { enabledItems: enabled, secondaryItems: secondary, disabledItems: disabledList, allItemsMap: map }
  }, [availableModels, enabledModels, secondaryModels, enabledSet, secondarySet])

  const enabledIds = enabledItems.map((item) => item.id)
  const secondaryIds = secondaryItems.map((item) => item.id)

  // Group disabled items by provider for collapsible rendering
  const disabledByProvider = useMemo(() => {
    const groups: Record<string, typeof disabledItems> = {}
    for (const item of disabledItems) {
      if (!groups[item.provider]) groups[item.provider] = []
      groups[item.provider].push(item)
    }
    return groups
  }, [disabledItems])

  const disabledProviders = useMemo(
    () => Object.keys(disabledByProvider).sort(),
    [disabledByProvider]
  )

  // Helper to get average price for a model
  const getModelAvgPrice = (provider: string, modelId: string): number => {
    const pricing = modelPricing?.[`${provider}/${modelId}`]
    if (!pricing) return Infinity
    const input = pricing.input ?? Infinity
    const output = pricing.output ?? Infinity
    if (input === Infinity && output === Infinity) return Infinity
    if (input === Infinity) return output
    if (output === Infinity) return input
    return (input + output) / 2
  }

  // Helper: check if a model is free (per model when known, else by its
  // provider's free tier)
  const isFreeTierModel = (provider: string, modelId: string): boolean => {
    const free = modelPricing?.[`${provider}/${modelId}`]?.free
    if (free) return free.is_free
    const kind = freeTierKinds?.[provider]?.kind
    return kind != null && kind !== 'none'
  }

  // Helper: check if a model has all required capabilities
  const hasCapabilities = (provider: string, modelId: string, required: Set<string>): boolean => {
    if (required.size === 0) return true
    const caps = modelCapabilities?.[`${provider}/${modelId}`]
    if (!caps) return false
    for (const req of required) {
      if (!caps.includes(req)) return false
    }
    return true
  }

  // Count active filters for the badge
  const activeFilterCount = (freeTierOnly ? 1 : 0) + capabilityFilters.size

  // Filter and sort disabled items
  const searchLower = disabledSearch.toLowerCase()
  const filteredDisabledItems = useMemo(() => {
    let items = disabledItems

    // Text search
    if (searchLower) {
      items = items.filter(
        (item) =>
          item.modelId.toLowerCase().includes(searchLower) ||
          item.provider.toLowerCase().includes(searchLower)
      )
    }

    // Free tier filter
    if (freeTierOnly) {
      items = items.filter((item) => isFreeTierModel(item.provider, item.modelId))
    }

    // Capability filters
    if (capabilityFilters.size > 0) {
      items = items.filter((item) => hasCapabilities(item.provider, item.modelId, capabilityFilters))
    }

    // Sorting
    if (disabledSort !== 'name') {
      items = [...items].sort((a, b) => {
        switch (disabledSort) {
          case 'provider': {
            const providerCmp = a.provider.localeCompare(b.provider)
            return providerCmp !== 0 ? providerCmp : a.modelId.localeCompare(b.modelId)
          }
          case 'price-asc': {
            const priceA = getModelAvgPrice(a.provider, a.modelId)
            const priceB = getModelAvgPrice(b.provider, b.modelId)
            return priceA - priceB || a.modelId.localeCompare(b.modelId)
          }
          case 'price-desc': {
            const priceA = getModelAvgPrice(a.provider, a.modelId)
            const priceB = getModelAvgPrice(b.provider, b.modelId)
            if (priceA === Infinity && priceB === Infinity) return a.modelId.localeCompare(b.modelId)
            if (priceA === Infinity) return 1
            if (priceB === Infinity) return -1
            return priceB - priceA || a.modelId.localeCompare(b.modelId)
          }
          case 'params-asc': {
            const pA = modelParamCounts?.[`${a.provider}/${a.modelId}`]
            const pB = modelParamCounts?.[`${b.provider}/${b.modelId}`]
            const numA = pA ? parseParamCount(pA) : Infinity
            const numB = pB ? parseParamCount(pB) : Infinity
            if (numA === Infinity && numB === Infinity) return a.modelId.localeCompare(b.modelId)
            if (numA === Infinity) return 1
            if (numB === Infinity) return -1
            return numA - numB || a.modelId.localeCompare(b.modelId)
          }
          case 'params-desc': {
            const pA = modelParamCounts?.[`${a.provider}/${a.modelId}`]
            const pB = modelParamCounts?.[`${b.provider}/${b.modelId}`]
            const numA = pA ? parseParamCount(pA) : Infinity
            const numB = pB ? parseParamCount(pB) : Infinity
            if (numA === Infinity && numB === Infinity) return a.modelId.localeCompare(b.modelId)
            if (numA === Infinity) return 1
            if (numB === Infinity) return -1
            return numB - numA || a.modelId.localeCompare(b.modelId)
          }
          case 'context-desc': {
            const ctxA = modelContextWindows?.[`${a.provider}/${a.modelId}`] ?? 0
            const ctxB = modelContextWindows?.[`${b.provider}/${b.modelId}`] ?? 0
            if (ctxA === 0 && ctxB === 0) return a.modelId.localeCompare(b.modelId)
            if (ctxA === 0) return 1
            if (ctxB === 0) return -1
            return ctxB - ctxA || a.modelId.localeCompare(b.modelId)
          }
          case 'context-asc': {
            const ctxA = modelContextWindows?.[`${a.provider}/${a.modelId}`] ?? 0
            const ctxB = modelContextWindows?.[`${b.provider}/${b.modelId}`] ?? 0
            if (ctxA === 0 && ctxB === 0) return a.modelId.localeCompare(b.modelId)
            if (ctxA === 0) return 1
            if (ctxB === 0) return -1
            return ctxA - ctxB || a.modelId.localeCompare(b.modelId)
          }
          default:
            return a.modelId.localeCompare(b.modelId)
        }
      })
    }
    return items
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [disabledItems, searchLower, disabledSort, modelPricing, modelParamCounts, freeTierOnly, freeTierKinds, capabilityFilters, modelCapabilities, modelContextWindows])

  // Whether to show flat list (no provider grouping) - controlled by toggle
  const showFlatList = !groupByProvider

  // Visible disabled items (filtered + not in collapsed providers)
  const visibleDisabledItems = useMemo(() => {
    if (showFlatList) return filteredDisabledItems
    return filteredDisabledItems.filter((item) => {
      if (collapsedProviders === "all") return false
      return !collapsedProviders.has(item.provider)
    })
  }, [filteredDisabledItems, collapsedProviders, showFlatList])

  const disabledIds = visibleDisabledItems.map((item) => item.id)

  const toggleProviderCollapse = (provider: string) => {
    setCollapsedProviders((prev) => {
      if (prev === "all") {
        // All collapsed -> expand this one (collapse all others)
        const allProviders = new Set(disabledProviders)
        allProviders.delete(provider)
        return allProviders
      }
      const next = new Set(prev)
      if (next.has(provider)) {
        next.delete(provider)
      } else {
        next.add(provider)
      }
      return next
    })
  }

  const isProviderCollapsed = (provider: string) => {
    if (collapsedProviders === "all") return true
    return collapsedProviders.has(provider)
  }

  // Determine which zone the active item belongs to
  const getItemZone = (itemId: string): 'enabled' | 'secondary' | 'disabled' => {
    if (enabledSet.has(itemId)) return 'enabled'
    if (secondarySet.has(itemId)) return 'secondary'
    return 'disabled'
  }

  // Find active item info
  const activeItem = activeId ? allItemsMap.get(activeId) : null
  const activeZone = activeId ? getItemZone(activeId) : 'disabled'
  const activeIndex = activeId
    ? activeZone === 'enabled'
      ? enabledIds.indexOf(activeId)
      : activeZone === 'secondary'
        ? secondaryIds.indexOf(activeId)
        : -1
    : -1

  const handleDragStart = (event: DragStartEvent) => {
    setActiveId(event.active.id as string)
  }

  const handleDragOver = (event: DragOverEvent) => {
    const { over } = event
    if (over) {
      const overId = over.id as string
      if (
        overId === "secondary-threshold-zone" ||
        overId === "disabled-threshold-zone" ||
        overId === "disabled-zone"
      ) {
        setOverZone(overId)
      } else {
        setOverZone(null)
      }
    } else {
      setOverZone(null)
    }
  }

  const handleDragEnd = (event: DragEndEvent) => {
    const { active, over } = event
    setActiveId(null)
    setOverZone(null)

    if (!over || disabled) return

    const activeKey = active.id as string
    const overKey = over.id as string
    const [activeProvider, activeModelId] = parseModelKey(activeKey)
    const activeItemZone = getItemZone(activeKey)

    // Drop on secondary-threshold-zone: Move model to secondary zone (at end)
    if (overKey === "secondary-threshold-zone") {
      if (activeItemZone === 'enabled') {
        onEnabledModelsChange(enabledModels.filter(([p, m]) => getModelKey(p, m) !== activeKey))
        onSecondaryModelsChange([...secondaryModels, [activeProvider, activeModelId]])
      } else if (activeItemZone === 'disabled') {
        onSecondaryModelsChange([...secondaryModels, [activeProvider, activeModelId]])
      }
      // secondary -> secondary-threshold: no-op (already in secondary)
      return
    }

    // Drop on disabled-threshold-zone or disabled-zone: Move model to disabled
    if (overKey === "disabled-threshold-zone" || overKey === "disabled-zone") {
      if (activeItemZone === 'enabled') {
        onEnabledModelsChange(enabledModels.filter(([p, m]) => getModelKey(p, m) !== activeKey))
      } else if (activeItemZone === 'secondary') {
        onSecondaryModelsChange(secondaryModels.filter(([p, m]) => getModelKey(p, m) !== activeKey))
      }
      // disabled -> disabled: no-op
      return
    }

    // Dropping on another item - determine the target zone
    const overItemZone = getItemZone(overKey)

    // Drag within enabled: reorder
    if (activeItemZone === 'enabled' && overItemZone === 'enabled') {
      const oldIndex = enabledIds.indexOf(activeKey)
      const newIndex = enabledIds.indexOf(overKey)
      if (oldIndex !== newIndex) {
        const newEnabled = [...enabledModels]
        const [removed] = newEnabled.splice(oldIndex, 1)
        newEnabled.splice(newIndex, 0, removed)
        onEnabledModelsChange(newEnabled)
      }
      return
    }

    // Drag within secondary: reorder
    if (activeItemZone === 'secondary' && overItemZone === 'secondary') {
      const oldIndex = secondaryIds.indexOf(activeKey)
      const newIndex = secondaryIds.indexOf(overKey)
      if (oldIndex !== newIndex) {
        const newSecondary = [...secondaryModels]
        const [removed] = newSecondary.splice(oldIndex, 1)
        newSecondary.splice(newIndex, 0, removed)
        onSecondaryModelsChange(newSecondary)
      }
      return
    }

    // Drag from enabled to secondary item: remove from enabled, insert in secondary at position
    if (activeItemZone === 'enabled' && overItemZone === 'secondary') {
      onEnabledModelsChange(enabledModels.filter(([p, m]) => getModelKey(p, m) !== activeKey))
      const newIndex = secondaryIds.indexOf(overKey)
      const newSecondary = [...secondaryModels]
      newSecondary.splice(newIndex, 0, [activeProvider, activeModelId])
      onSecondaryModelsChange(newSecondary)
      return
    }

    // Drag from secondary to enabled item: remove from secondary, insert in enabled at position
    if (activeItemZone === 'secondary' && overItemZone === 'enabled') {
      onSecondaryModelsChange(secondaryModels.filter(([p, m]) => getModelKey(p, m) !== activeKey))
      const newIndex = enabledIds.indexOf(overKey)
      const newEnabled = [...enabledModels]
      newEnabled.splice(newIndex, 0, [activeProvider, activeModelId])
      onEnabledModelsChange(newEnabled)
      return
    }

    // Drag from disabled to enabled item: add to enabled at position
    if (activeItemZone === 'disabled' && overItemZone === 'enabled') {
      const newIndex = enabledIds.indexOf(overKey)
      const newEnabled = [...enabledModels]
      newEnabled.splice(newIndex, 0, [activeProvider, activeModelId])
      onEnabledModelsChange(newEnabled)
      return
    }

    // Drag from disabled to secondary item: add to secondary at position (only if showSecondaryZone)
    if (activeItemZone === 'disabled' && overItemZone === 'secondary' && showSecondaryZone) {
      const newIndex = secondaryIds.indexOf(overKey)
      const newSecondary = [...secondaryModels]
      newSecondary.splice(newIndex, 0, [activeProvider, activeModelId])
      onSecondaryModelsChange(newSecondary)
      return
    }

    // Drag from enabled to disabled item: remove from enabled
    if (activeItemZone === 'enabled' && overItemZone === 'disabled') {
      onEnabledModelsChange(enabledModels.filter(([p, m]) => getModelKey(p, m) !== activeKey))
      return
    }

    // Drag from secondary to disabled item: remove from secondary
    if (activeItemZone === 'secondary' && overItemZone === 'disabled') {
      onSecondaryModelsChange(secondaryModels.filter(([p, m]) => getModelKey(p, m) !== activeKey))
      return
    }

    // disabled -> disabled: no change
  }

  const handleToggle = (provider: string, modelId: string) => {
    if (disabled) return
    const key = getModelKey(provider, modelId)
    if (enabledSet.has(key)) {
      // Click on enabled model -> move to disabled
      onEnabledModelsChange(enabledModels.filter(([p, m]) => getModelKey(p, m) !== key))
    } else if (secondarySet.has(key)) {
      // Click on secondary model -> move to disabled
      onSecondaryModelsChange(secondaryModels.filter(([p, m]) => getModelKey(p, m) !== key))
    } else {
      // Click on disabled model -> add to enabled (at bottom)
      onEnabledModelsChange([...enabledModels, [provider, modelId]])
    }
  }

  return (
    <div className={cn("space-y-2", className)}>
      <DndContext
        sensors={sensors}
        collisionDetection={closestCenter}
        onDragStart={handleDragStart}
        onDragOver={handleDragOver}
        onDragEnd={handleDragEnd}
      >
        {/* Main container */}
        <div className="border rounded-lg overflow-hidden">
          {/* Allow-all bar */}
          {onAllowAllChange && (
            <div className="flex items-center justify-between gap-3 px-4 py-2.5 border-b bg-emerald-500/5">
              <div>
                <span className="text-sm font-medium">Allow all models</span>
                <p className="text-xs text-muted-foreground mt-0.5">
                  {allowAll
                    ? "Every model is available to this client, including models added in the future. The list below only sets auto-router priority."
                    : "Only the models enabled below (or whole providers marked as allowed) are available to this client."}
                </p>
              </div>
              <Switch
                checked={allowAll}
                onCheckedChange={onAllowAllChange}
                disabled={disabled}
                aria-label="Allow all models"
              />
            </div>
          )}

          {/* Enabled section header */}
          <div className="bg-primary/5 px-4 py-2 border-b flex items-center justify-between">
            <div className="flex items-center gap-2">
              <Zap className="h-4 w-4 text-primary" />
              <span className="text-xs font-medium">Enabled Models</span>
            </div>
            <span className="text-xs text-muted-foreground">
              {enabledItems.length} model{enabledItems.length !== 1 ? "s" : ""} &bull; Priority order
            </span>
          </div>

          {/* Enabled models */}
          <SortableContext items={enabledIds} strategy={verticalListSortingStrategy}>
            <div className="min-h-[60px]">
              {enabledItems.length === 0 ? (
                <div className="p-4 text-center text-sm text-muted-foreground">
                  Drag models here to enable them
                </div>
              ) : (
                enabledItems.map((item, index) => (
                  <SortableRow
                    key={item.id}
                    id={item.id}
                    provider={item.provider}
                    modelId={item.modelId}
                    index={index}
                    zone="enabled"
                    disabled={disabled}
                    onToggle={() => handleToggle(item.provider, item.modelId)}
                    pricing={modelPricing?.[`${item.provider}/${item.modelId}`]}
                    freeTierKind={freeTierKinds?.[item.provider]}
                  />
                ))
              )}
            </div>
          </SortableContext>

          {/* Secondary threshold drop zone - only when showSecondaryZone is true */}
          {showSecondaryZone && (
            <SecondaryThresholdDropZone isOver={overZone === "secondary-threshold-zone"} />
          )}

          {/* Secondary models header - only when showSecondaryZone is true */}
          {showSecondaryZone && (
            <div className="bg-purple-500/5 px-4 py-2 border-b flex items-center justify-between">
              <div className="flex items-center gap-2">
                <Brain className="h-4 w-4 text-purple-500" />
                <span className="text-xs font-medium">Secondary Models</span>
              </div>
              <span className="text-xs text-muted-foreground">
                {secondaryItems.length} model{secondaryItems.length !== 1 ? "s" : ""}
              </span>
            </div>
          )}

          {/* Secondary models */}
          {showSecondaryZone && (
            <SortableContext items={secondaryIds} strategy={verticalListSortingStrategy}>
              <div className="min-h-[40px]">
                {secondaryItems.length === 0 ? (
                  <div className="p-3 text-center text-sm text-muted-foreground">
                    Drag models here to mark as secondary
                  </div>
                ) : (
                  secondaryItems.map((item, index) => (
                    <SortableRow
                      key={item.id}
                      id={item.id}
                      provider={item.provider}
                      modelId={item.modelId}
                      index={index}
                      zone="secondary"
                      disabled={disabled}
                      onToggle={() => handleToggle(item.provider, item.modelId)}
                      pricing={modelPricing?.[`${item.provider}/${item.modelId}`]}
                      freeTierKind={freeTierKinds?.[item.provider]}
                    />
                  ))
                )}
              </div>
            </SortableContext>
          )}

          {/* Disabled threshold drop zone */}
          <DisabledThresholdDropZone isOver={overZone === "disabled-threshold-zone"} />

          {/* Disabled section header */}
          <div className="bg-muted/30 px-4 py-2 border-b flex items-center justify-between">
            <div className="flex items-center gap-2">
              {allowAll ? (
                <Check className="h-4 w-4 text-emerald-500/70" />
              ) : (
                <Ban className="h-4 w-4 text-muted-foreground/70" />
              )}
              <span className="text-xs font-medium text-muted-foreground">
                {allowAll ? "Not Prioritized (still allowed)" : "Disabled Models"}
              </span>
            </div>
            <span className="text-xs text-muted-foreground/70">
              {disabledItems.length} model{disabledItems.length !== 1 ? "s" : ""} &bull; Click to {allowAll ? "prioritize" : "enable"}
            </span>
          </div>

          {/* Search, sort, and filter controls for disabled models */}
          {disabledItems.length > 0 && (
            <div className="border-b bg-background">
              {/* Row 1: Search + Sort + Filter toggle */}
              <div className="flex items-center gap-2 px-3 py-2">
                <Search className="h-3.5 w-3.5 text-muted-foreground/50 shrink-0" />
                <input
                  type="text"
                  placeholder="Search models..."
                  value={disabledSearch}
                  onChange={(e) => setDisabledSearch(e.target.value)}
                  className="min-w-0 flex-1 bg-transparent text-sm outline-none placeholder:text-muted-foreground/50"
                />
                <div className="flex items-center gap-1.5 shrink-0 border-l pl-2 max-md:min-w-0 max-md:shrink">
                  <ArrowUpDown className="h-3.5 w-3.5 text-muted-foreground/50" />
                  <select
                    value={disabledSort}
                    onChange={(e) => setDisabledSort(e.target.value as SortOption)}
                    className="min-w-0 bg-transparent text-xs text-muted-foreground outline-none cursor-pointer"
                  >
                    {SORT_OPTIONS.map((opt) => (
                      <option key={opt.value} value={opt.value}>
                        {opt.label}
                      </option>
                    ))}
                  </select>
                </div>
                <button
                  type="button"
                  onClick={() => setShowFilters(!showFilters)}
                  className={cn(
                    "flex items-center gap-1 shrink-0 border-l pl-2 text-xs transition-colors",
                    showFilters || activeFilterCount > 0
                      ? "text-primary"
                      : "text-muted-foreground hover:text-foreground"
                  )}
                >
                  <SlidersHorizontal className="h-3.5 w-3.5" />
                  <span>Filters</span>
                  {activeFilterCount > 0 && (
                    <span className="text-[10px] font-medium px-1.5 py-0.5 rounded-full bg-primary text-primary-foreground leading-none">
                      {activeFilterCount}
                    </span>
                  )}
                </button>
              </div>

              {/* Row 2: Filter chips (collapsible) */}
              {showFilters && (
                <div className="flex flex-wrap items-center gap-1.5 px-3 py-2 border-t border-border/50">
                  {/* Group by provider toggle */}
                  <button
                    type="button"
                    onClick={() => setGroupByProvider(!groupByProvider)}
                    className={cn(
                      "flex items-center gap-1 text-[11px] font-medium px-2 py-1 rounded-full border transition-colors",
                      groupByProvider
                        ? "bg-primary/10 border-primary/30 text-primary"
                        : "bg-transparent border-border text-muted-foreground hover:text-foreground hover:border-foreground/30"
                    )}
                  >
                    <ChevronRight className="h-3 w-3" />
                    Group by provider
                  </button>

                  {/* Free tier only toggle */}
                  <button
                    type="button"
                    onClick={() => setFreeTierOnly(!freeTierOnly)}
                    className={cn(
                      "flex items-center gap-1 text-[11px] font-medium px-2 py-1 rounded-full border transition-colors",
                      freeTierOnly
                        ? "bg-green-500/10 border-green-500/30 text-green-600 dark:text-green-400"
                        : "bg-transparent border-border text-muted-foreground hover:text-foreground hover:border-foreground/30"
                    )}
                  >
                    <Gift className="h-3 w-3" />
                    Free tier
                  </button>

                  {/* Divider */}
                  <div className="h-4 w-px bg-border mx-0.5" />

                  {/* Capability filters */}
                  {CAPABILITY_FILTERS.map((cap) => {
                    const isActive = capabilityFilters.has(cap.value)
                    const Icon = cap.icon
                    return (
                      <button
                        key={cap.value}
                        type="button"
                        onClick={() => {
                          setCapabilityFilters(prev => {
                            const next = new Set(prev)
                            if (next.has(cap.value)) {
                              next.delete(cap.value)
                            } else {
                              next.add(cap.value)
                            }
                            return next
                          })
                        }}
                        className={cn(
                          "flex items-center gap-1 text-[11px] font-medium px-2 py-1 rounded-full border transition-colors",
                          isActive
                            ? "bg-primary/10 border-primary/30 text-primary"
                            : "bg-transparent border-border text-muted-foreground hover:text-foreground hover:border-foreground/30"
                        )}
                      >
                        <Icon className="h-3 w-3" />
                        {cap.label}
                      </button>
                    )
                  })}

                  {/* Clear all filters */}
                  {activeFilterCount > 0 && (
                    <button
                      type="button"
                      onClick={() => {
                        setFreeTierOnly(false)
                        setCapabilityFilters(new Set())
                      }}
                      className="text-[11px] text-muted-foreground hover:text-foreground ml-1 underline underline-offset-2"
                    >
                      Clear
                    </button>
                  )}
                </div>
              )}
            </div>
          )}

          {/* Disabled models - grouped by provider or flat list depending on sort */}
          <SortableContext items={disabledIds} strategy={verticalListSortingStrategy}>
            <DisabledDropZone isOver={overZone === "disabled-zone"}>
              {disabledItems.length === 0 ? (
                <div className="p-4 text-center text-sm text-muted-foreground/60">
                  All models are enabled
                </div>
              ) : filteredDisabledItems.length === 0 ? (
                <div className="p-4 text-center text-sm text-muted-foreground/60">
                  {disabledSearch
                    ? <>No models match &ldquo;{disabledSearch}&rdquo;</>
                    : activeFilterCount > 0
                      ? "No models match the selected filters"
                      : "No disabled models"
                  }
                </div>
              ) : showFlatList ? (
                /* Flat list for price/params sorting */
                filteredDisabledItems.map((item, index) => (
                  <SortableRow
                    key={item.id}
                    id={item.id}
                    provider={item.provider}
                    modelId={item.modelId}
                    index={index}
                    zone="disabled"
                    disabled={disabled}
                    onToggle={() => handleToggle(item.provider, item.modelId)}
                    pricing={modelPricing?.[`${item.provider}/${item.modelId}`]}
                    freeTierKind={freeTierKinds?.[item.provider]}
                    accessible={isAccessible(item.provider)}
                  />
                ))
              ) : (
                /* Provider-grouped list — uses filteredDisabledItems so all filters apply */
                (() => {
                  const groups: Record<string, typeof filteredDisabledItems> = {}
                  for (const item of filteredDisabledItems) {
                    if (!groups[item.provider]) groups[item.provider] = []
                    groups[item.provider].push(item)
                  }
                  const providers = Object.keys(groups).sort()
                  return providers.map((provider) => {
                  const providerItems = groups[provider]
                  if (providerItems.length === 0) return null
                  const collapsed = isProviderCollapsed(provider)
                  const providerAllowed = allowedProviderSet.has(provider)

                  return (
                    <div key={provider}>
                      <div
                        className={cn(
                          "flex items-center gap-2 w-full border-b transition-colors",
                          providerAllowed ? "bg-emerald-500/10" : "bg-muted/20"
                        )}
                      >
                        <button
                          type="button"
                          onClick={() => toggleProviderCollapse(provider)}
                          className="flex items-center gap-2 flex-1 min-w-0 px-3 py-1.5 text-left hover:bg-muted/40 transition-colors"
                        >
                          {collapsed ? (
                            <ChevronRight className="h-3.5 w-3.5 text-muted-foreground/60 shrink-0" />
                          ) : (
                            <ChevronDown className="h-3.5 w-3.5 text-muted-foreground/60 shrink-0" />
                          )}
                          <span className="text-xs font-medium text-muted-foreground">{provider}</span>
                          {providerAllowed && (
                            <span className="text-[10px] px-1.5 py-0.5 rounded-full bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 font-medium shrink-0">
                              all allowed
                            </span>
                          )}
                          <span className="text-xs text-muted-foreground/60 ml-auto">{providerItems.length}</span>
                        </button>
                        {onProviderAllowChange && !allowAll && (
                          <button
                            type="button"
                            disabled={disabled}
                            onClick={() => onProviderAllowChange(provider, !providerAllowed)}
                            title={providerAllowed
                              ? `Stop allowing all ${provider} models`
                              : `Allow all ${provider} models, including future ones`}
                            className={cn(
                              "flex items-center gap-1 text-[11px] font-medium px-2 py-0.5 mr-2 rounded-full border transition-colors shrink-0",
                              providerAllowed
                                ? "bg-emerald-500/10 border-emerald-500/40 text-emerald-600 dark:text-emerald-400"
                                : "bg-transparent border-border text-muted-foreground hover:text-foreground hover:border-foreground/30",
                              disabled && "opacity-60 cursor-default"
                            )}
                          >
                            <Check className="h-3 w-3" />
                            Allow all
                          </button>
                        )}
                      </div>
                      {!collapsed &&
                        providerItems.map((item, index) => (
                          <SortableRow
                            key={item.id}
                            id={item.id}
                            provider={item.provider}
                            modelId={item.modelId}
                            index={index}
                            zone="disabled"
                            disabled={disabled}
                            onToggle={() => handleToggle(item.provider, item.modelId)}
                            pricing={modelPricing?.[`${item.provider}/${item.modelId}`]}
                            freeTierKind={freeTierKinds?.[item.provider]}
                            showProvider={false}
                            accessible={isAccessible(item.provider)}
                          />
                        ))}
                    </div>
                  )
                })
                })()
              )}
            </DisabledDropZone>
          </SortableContext>
        </div>

        {/* Drag overlay - disabled in modals/dialogs due to transform offset issues */}
        {!disableDragOverlay && (
          <DragOverlay>
            {activeId && activeItem ? (
              <DragOverlayItem
                provider={activeItem.provider}
                modelId={activeItem.modelId}
                zone={activeZone}
                index={activeIndex}
                pricing={modelPricing?.[`${activeItem.provider}/${activeItem.modelId}`]}
                freeTierKind={freeTierKinds?.[activeItem.provider]}
              />
            ) : null}
          </DragOverlay>
        )}
      </DndContext>

      {/* Help text */}
      <p className="text-xs text-muted-foreground">
        {allowAll
          ? "All models are allowed. Drag models to set auto-router priority; click any row to toggle."
          : "Drag models to reorder priorities. Drop below threshold to disable. Click any row to toggle."}
      </p>
    </div>
  )
}
