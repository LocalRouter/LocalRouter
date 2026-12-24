import * as React from "react"
import { useCallback, useState, useEffect } from "react"
import { invoke } from "@tauri-apps/api/core"
import { listenSafe } from "@/hooks/useTauriListener"
import { Sidebar, type View } from "./sidebar"
import { Header } from "./header"
import { BottomBar } from "./bottom-bar"
import { Drawer } from "./drawer"
import { CommandPalette } from "./command-palette"
import { Toaster } from "@/components/ui/sonner"
import { ConnectionBanner } from "@/components/servers"
import { ViewErrorBoundary } from "./view-error-boundary"
import { useIncrementalModels } from "@/hooks/useIncrementalModels"
import { useNarrow } from "@/hooks/use-narrow"

interface Client {
  id: string
  name: string
  client_id: string
  enabled: boolean
  template_id?: string | null
}

interface ProviderInstance {
  instance_name: string
  provider_type: string
  enabled: boolean
}

interface ProviderType {
  provider_type: string
  display_name: string
  category: string
  description: string
  /** False for legacy types kept only for configured instances. */
  listed?: boolean
}

interface McpServer {
  id: string
  name: string
  enabled: boolean
}

// DEPRECATED: Strategy UI hidden - 1:1 client-to-strategy relationship
// interface Strategy {
//   id: string
//   name: string
//   parent: string | null
// }

interface AppShellProps {
  children: React.ReactNode
  activeView: View
  activeSubTab: string | null
  onViewChange: (view: View, subTab?: string | null) => void
}

export function AppShell({
  children,
  activeView,
  activeSubTab,
  onViewChange,
}: AppShellProps) {
  const [commandOpen, setCommandOpen] = useState(false)
  const narrow = useNarrow()
  const [menuOpen, setMenuOpen] = useState(false)
  const closeMenu = useCallback(() => setMenuOpen(false), [])
  const [clients, setClients] = useState<Client[]>([])
  const [providers, setProviders] = useState<ProviderInstance[]>([])
  const [providerTypes, setProviderTypes] = useState<ProviderType[]>([])
  const [mcpServers, setMcpServers] = useState<McpServer[]>([])
  const { models } = useIncrementalModels()
  // DEPRECATED: Strategy UI hidden - 1:1 client-to-strategy relationship
  // const [strategies, setStrategies] = useState<Strategy[]>([])

  // Load data for command palette search
  useEffect(() => {
    loadData()

    // Subscribe to data changes (models handled by useIncrementalModels hook)
    const listeners = [
      listenSafe('clients-changed', loadClients),
      listenSafe('providers-changed', loadProviders),
      listenSafe('mcp-servers-changed', loadMcpServers),
      // DEPRECATED: Strategy UI hidden - 1:1 client-to-strategy relationship
      // listenSafe('strategies-changed', loadStrategies),
    ]

    return () => {
      listeners.forEach(l => l.cleanup())
    }
  }, [])

  const loadData = async () => {
    await Promise.all([
      loadClients(),
      loadProviders(),
      loadProviderTypes(),
      loadMcpServers(),
      // Models loaded incrementally via useIncrementalModels hook
      // DEPRECATED: loadStrategies(),
    ])
  }

  const loadClients = async () => {
    try {
      const clientList = await invoke<Client[]>('list_clients')
      setClients(clientList)
    } catch (err) {
      console.error('Failed to load clients:', err)
    }
  }

  const loadProviders = async () => {
    try {
      const providerList = await invoke<ProviderInstance[]>('list_provider_instances')
      setProviders(providerList)
    } catch (err) {
      console.error('Failed to load providers:', err)
    }
  }

  const loadProviderTypes = async () => {
    try {
      const typeList = await invoke<ProviderType[]>('list_provider_types')
      // Legacy types are not offered for new providers.
      setProviderTypes(typeList.filter((t) => t.listed !== false))
    } catch (err) {
      console.error('Failed to load provider types:', err)
    }
  }

  const loadMcpServers = async () => {
    try {
      const serverList = await invoke<McpServer[]>('list_mcp_servers')
      setMcpServers(serverList)
    } catch (err) {
      console.error('Failed to load MCP servers:', err)
    }
  }

  // DEPRECATED: Strategy UI hidden - 1:1 client-to-strategy relationship
  // const loadStrategies = async () => {
  //   try {
  //     const strategyList = await invoke<Strategy[]>('list_strategies')
  //     setStrategies(strategyList)
  //   } catch (err) {
  //     console.error('Failed to load strategies:', err)
  //   }
  // }

  const handleViewChange = (view: View, subTab?: string | null) => {
    setMenuOpen(false)
    onViewChange(view, subTab)
  }

  const handleAddProvider = (providerType: string) => {
    // Navigate to providers panel with the add provider dialog open for this type
    onViewChange('resources', `providers/add/${providerType}`)
  }

  const handleAddMcpServer = (templateId: string) => {
    // Navigate to MCP servers panel with the add server dialog open for this template
    onViewChange('mcp-servers', `add/${templateId}`)
  }

  const handleAddClient = (templateId: string) => {
    // Navigate to clients panel with the wizard open for this template
    onViewChange('clients', `add/${templateId}`)
  }

  const sidebar = (
      <Sidebar
        inDrawer={narrow}
        activeView={activeView}
        activeSubTab={activeSubTab}
        onViewChange={handleViewChange}
        dynamicGroups={{
          clients: clients.map(c => ({ subTab: c.client_id, label: c.name, iconService: c.template_id ?? undefined })),
          providers: providers.map(p => ({ subTab: `providers/${p.instance_name}`, label: p.instance_name, iconService: p.provider_type, resourceKey: `provider:${p.instance_name}` })),
          mcpServers: mcpServers.map(s => ({ subTab: s.id, label: s.name, iconService: s.name, resourceKey: `mcp:${s.id}` })),
        }}
      />
  )

  return (
    <div className="relative flex h-full w-full bg-background overflow-hidden">
      {!narrow && sidebar}

      {/* Main content area */}
      <div className="flex flex-1 flex-col min-h-0 min-w-0 overflow-hidden">
        {/* Header */}
        <Header
          onOpenCommandPalette={() => setCommandOpen(true)}
          onManageServers={() => handleViewChange('settings', 'servers')}
        />

        <ConnectionBanner onManageServers={() => handleViewChange('settings', 'servers')} />

        {/* Content */}
        <main className="flex-1 min-h-0 overflow-auto p-3 md:p-4">
          <ViewErrorBoundary key={activeView}>{children}</ViewErrorBoundary>
        </main>

        {narrow && <BottomBar activeView={activeView} onViewChange={handleViewChange} onOpenMenu={() => setMenuOpen(true)} />}
      </div>

      {narrow && (
        <Drawer open={menuOpen} onClose={closeMenu} label="Menu">
          {sidebar}
        </Drawer>
      )}

      {/* Command Palette */}
      <CommandPalette
        open={commandOpen}
        onOpenChange={setCommandOpen}
        onViewChange={handleViewChange}
        onAddProvider={handleAddProvider}
        onAddMcpServer={handleAddMcpServer}
        onAddClient={handleAddClient}
        clients={clients}
        providers={providers}
        providerTypes={providerTypes}
        models={models}
        mcpServers={mcpServers}
        strategies={[] /* DEPRECATED: Strategy UI hidden - 1:1 client-to-strategy relationship */}
      />

      {/* Toast notifications */}
      <Toaster position="bottom-right" />
    </div>
  )
}
