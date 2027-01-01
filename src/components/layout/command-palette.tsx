import ServiceIcon from "@/components/ServiceIcon"
import ProviderIcon from "@/components/ProviderIcon"
import McpServerIcon from "@/components/McpServerIcon"
import * as React from "react"
import {
  LayoutDashboard,
  Users,
  Settings,
  Cpu,
  RefreshCw,
  Plus,
  FileText,
  ScrollText,
  Info,
  ServerCog,
  Vault,
  Zap,
} from "lucide-react"
import { ProvidersIcon, McpIcon, SkillsIcon, CodingAgentsIcon } from "@/components/icons/category-icons"
import { FEATURES } from "@/constants/features"
import {
  CommandDialog,
  CommandEmpty,
  CommandGroup,
  CommandInput,
  CommandItem,
  CommandList,
  CommandSeparator,
  CommandShortcut,
} from "@/components/ui/command"
import { serverConnection, useServerConnection } from "@/hooks/useServerConnection"
import { isDesktopApp } from "@/lib/host"
import { ServerKindIcon, serverSubtitle } from "@/components/servers/server-status"
import type { View } from "./sidebar"
import { shortcutLabel } from "./view-shortcuts"
import { MCP_SERVER_TEMPLATES } from "@/components/mcp/McpServerTemplates"
import { CLIENT_TEMPLATES } from "@/components/client/ClientTemplates"

interface ProviderType {
  provider_type: string
  display_name: string
  category: string
  description: string
}

interface CommandPaletteProps {
  open: boolean
  onOpenChange: (open: boolean) => void
  onViewChange: (view: View, subTab?: string) => void
  onAddProvider?: (providerType: string) => void
  onAddMcpServer?: (templateId: string) => void
  onAddClient?: (templateId: string) => void
  // Data for search
  clients?: Array<{ id: string; name: string; client_id: string; template_id?: string | null }>
  providers?: Array<{ instance_name: string; provider_type: string }>
  providerTypes?: ProviderType[]
  models?: Array<{ id: string; provider: string }>
  mcpServers?: Array<{ id: string; name: string }>
  strategies?: Array<{ id: string; name: string; parent: string | null }>
}

export function CommandPalette({
  open,
  onOpenChange,
  onViewChange,
  onAddProvider,
  onAddMcpServer,
  onAddClient,
  clients = [],
  providers = [],
  providerTypes = [],
  models = [],
  mcpServers = [],
  strategies: _strategies = [], // DEPRECATED: Strategy UI hidden
}: CommandPaletteProps) {
  const { servers, currentId, serverOnPhone } = useServerConnection()
  const otherServers = servers.filter((server) => server.id !== currentId)

  const runCommand = React.useCallback(
    (command: () => void) => {
      onOpenChange(false)
      command()
    },
    [onOpenChange]
  )

  // Set up keyboard shortcut
  React.useEffect(() => {
    const down = (e: KeyboardEvent) => {
      if (e.key === "k" && (e.metaKey || e.ctrlKey)) {
        e.preventDefault()
        onOpenChange(!open)
      }
    }

    document.addEventListener("keydown", down)
    return () => document.removeEventListener("keydown", down)
  }, [open, onOpenChange])

  return (
    <CommandDialog open={open} onOpenChange={onOpenChange}>
      <CommandInput placeholder="Type a command or search..." />
      <CommandList>
        <CommandEmpty>No results found.</CommandEmpty>

        {/* Navigation */}
        <CommandGroup heading="Navigation">
          <CommandItem
            onSelect={() => runCommand(() => onViewChange('dashboard'))}
          >
            <LayoutDashboard className="mr-2 h-4 w-4" />
            <span>Dashboard</span>
            <CommandShortcut>{shortcutLabel('dashboard')}</CommandShortcut>
          </CommandItem>
          <CommandItem
            onSelect={() => runCommand(() => onViewChange('clients'))}
          >
            <Users className="mr-2 h-4 w-4" />
            <span>Clients</span>
            <CommandShortcut>{shortcutLabel('clients')}</CommandShortcut>
          </CommandItem>
          <CommandItem
            onSelect={() => runCommand(() => onViewChange('resources'))}
          >
            <ProvidersIcon className="mr-2 h-4 w-4" />
            <span>LLM Provider</span>
            <CommandShortcut>{shortcutLabel('resources')}</CommandShortcut>
          </CommandItem>
          <CommandItem
            onSelect={() => runCommand(() => onViewChange('mcp-servers'))}
          >
            <McpIcon className="mr-2 h-4 w-4" />
            <span>MCP Servers</span>
            <CommandShortcut>{shortcutLabel('mcp-servers')}</CommandShortcut>
          </CommandItem>
          <CommandItem
            onSelect={() => runCommand(() => onViewChange('skills'))}
          >
            <SkillsIcon className="mr-2 h-4 w-4" />
            <span>Skills</span>
          </CommandItem>
          {!serverOnPhone && <CommandItem
            onSelect={() => runCommand(() => onViewChange('password-managers'))}
          >
            <Vault className="mr-2 h-4 w-4" />
            <span>Password managers</span>
          </CommandItem>}
          {!serverOnPhone && <CommandItem
            onSelect={() => runCommand(() => onViewChange('coding-agents'))}
          >
            <CodingAgentsIcon className="mr-2 h-4 w-4" />
            <span>Coding Agents</span>
          </CommandItem>}
          <CommandItem
            onSelect={() => runCommand(() => onViewChange('optimize-overview'))}
          >
            <Zap className="mr-2 h-4 w-4" />
            <span>Optimize</span>
            <CommandShortcut>{shortcutLabel('optimize-overview')}</CommandShortcut>
          </CommandItem>
          <CommandItem
            onSelect={() => runCommand(() => onViewChange('guardrails'))}
          >
            <FEATURES.guardrails.icon className="mr-2 h-4 w-4" />
            <span>GuardRails</span>
          </CommandItem>
          <CommandItem
            onSelect={() => runCommand(() => onViewChange('decision-routing'))}
          >
            <FEATURES.routing.icon className="mr-2 h-4 w-4" />
            <span>Decision Routing</span>
          </CommandItem>
          <CommandItem
            onSelect={() => runCommand(() => onViewChange('settings'))}
          >
            <Settings className="mr-2 h-4 w-4" />
            <span>Settings</span>
            <CommandShortcut>{shortcutLabel('settings')}</CommandShortcut>
          </CommandItem>
        </CommandGroup>

        <CommandSeparator />

        {/* Settings shortcuts */}
        <CommandGroup heading="Settings">
          {isDesktopApp() && <CommandItem
            onSelect={() => runCommand(() => onViewChange('settings', 'updates'))}
          >
            <RefreshCw className="mr-2 h-4 w-4" />
            <span>Updates</span>
          </CommandItem>}
          <CommandItem
            onSelect={() => runCommand(() => onViewChange('settings', 'logging'))}
          >
            <ScrollText className="mr-2 h-4 w-4" />
            <span>Logging</span>
          </CommandItem>
          <CommandItem
            onSelect={() => runCommand(() => onViewChange('settings', 'docs'))}
          >
            <FileText className="mr-2 h-4 w-4" />
            <span>Documentation</span>
          </CommandItem>
          <CommandItem
            onSelect={() => runCommand(() => onViewChange('settings', 'about'))}
          >
            <Info className="mr-2 h-4 w-4" />
            <span>About</span>
          </CommandItem>
        </CommandGroup>

        <CommandSeparator />

        {/* Servers this app can control */}
        <CommandGroup heading="Servers">
          {otherServers.map((server) => (
            <CommandItem
              key={server.id}
              value={`Switch to ${server.name} server ${server.id}`}
              onSelect={() => runCommand(() => void serverConnection.requestSwitch(server))}
            >
              <ServerKindIcon kind={server.kind} className="mr-2 h-4 w-4" />
              <span>Switch to {server.name}</span>
              <span className="ml-2 truncate text-xs text-muted-foreground">{serverSubtitle(server)}</span>
            </CommandItem>
          ))}
          <CommandItem onSelect={() => runCommand(() => onViewChange('settings', 'servers'))}>
            <ServerCog className="mr-2 h-4 w-4" />
            <span>Manage servers</span>
          </CommandItem>
        </CommandGroup>

        {/* Clients search */}
        {clients.length > 0 && (
          <>
            <CommandSeparator />
            <CommandGroup heading="Clients">
              {clients.map((client) => (
                <CommandItem
                  key={client.id}
                  onSelect={() =>
                    runCommand(() => onViewChange('clients', client.client_id))
                  }
                >
                  <ServiceIcon service={client.template_id ?? ""} fallbackToClientIcon size={16} className="mr-2" />
                  <span>{client.name}</span>
                  <span className="ml-2 text-xs text-muted-foreground">
                    {client.client_id.slice(0, 8)}...
                  </span>
                </CommandItem>
              ))}
            </CommandGroup>
          </>
        )}

        {/* Providers search */}
        {providers.length > 0 && (
          <>
            <CommandSeparator />
            <CommandGroup heading="Providers">
              {providers.map((provider) => (
                <CommandItem
                  key={provider.instance_name}
                  onSelect={() =>
                    runCommand(() =>
                      onViewChange('resources', `providers/${provider.instance_name}`)
                    )
                  }
                >
                  <ProviderIcon providerId={provider.provider_type} instanceName={provider.instance_name} size={16} className="mr-2" />
                  <span>{provider.instance_name}</span>
                  <span className="ml-2 text-xs text-muted-foreground">
                    {provider.provider_type}
                  </span>
                </CommandItem>
              ))}
            </CommandGroup>
          </>
        )}

        {/* Models search */}
        {models.length > 0 && (
          <>
            <CommandSeparator />
            <CommandGroup heading="Models">
              {models.map((model) => (
                <CommandItem
                  key={`${model.provider}/${model.id}`}
                  onSelect={() =>
                    runCommand(() =>
                      // Open the provider with its model list filtered to this model.
                      onViewChange(
                        'resources',
                        `providers/${model.provider}?model=${encodeURIComponent(model.id)}`,
                      )
                    )
                  }
                >
                  <Cpu className="mr-2 h-4 w-4" />
                  <span>{model.id}</span>
                  <span className="ml-2 text-xs text-muted-foreground">
                    {model.provider}
                  </span>
                </CommandItem>
              ))}
            </CommandGroup>
          </>
        )}

        {/* MCP search */}
        {mcpServers.length > 0 && (
          <>
            <CommandSeparator />
            <CommandGroup heading="MCP">
              {mcpServers.map((server) => (
                <CommandItem
                  key={server.id}
                  onSelect={() =>
                    runCommand(() =>
                      onViewChange('mcp-servers', server.id)
                    )
                  }
                >
                  <McpServerIcon serverName={server.name} serverId={server.id} size={16} className="mr-2" />
                  <span>{server.name}</span>
                </CommandItem>
              ))}
            </CommandGroup>
          </>
        )}

        {/* DEPRECATED: Strategy search hidden - 1:1 client-to-strategy relationship */}
        {/* {strategies.length > 0 && (
          <>
            <CommandSeparator />
            <CommandGroup heading="Strategies">
              {strategies.slice(0, 5).map((strategy) => (
                <CommandItem
                  key={strategy.id}
                  onSelect={() =>
                    runCommand(() =>
                      onViewChange('settings', `routing/${strategy.id}`)
                    )
                  }
                >
                  <Route className="mr-2 h-4 w-4" />
                  <span>{strategy.name}</span>
                  <span className="ml-2 text-xs text-muted-foreground">
                    {strategy.parent ? 'Owned' : 'Shared'}
                  </span>
                </CommandItem>
              ))}
            </CommandGroup>
          </>
        )} */}

        {/* Client Templates (Add Client) */}
        {onAddClient && (
          <>
            <CommandSeparator />
            <CommandGroup heading="Add Client">
              {CLIENT_TEMPLATES.map((template) => (
                <CommandItem
                  key={template.id}
                  onSelect={() =>
                    runCommand(() => onAddClient(template.id))
                  }
                >
                  <Plus className="mr-2 h-4 w-4" />
                  <span>{template.name}</span>
                  <span className="ml-2 text-xs text-muted-foreground">
                    {template.category.replace(/_/g, ' ')}
                  </span>
                </CommandItem>
              ))}
            </CommandGroup>
          </>
        )}

        {/* Provider Templates (Add Provider) */}
        {providerTypes.length > 0 && onAddProvider && (
          <>
            <CommandSeparator />
            <CommandGroup heading="Add LLM Provider">
              {providerTypes.map((type) => (
                <CommandItem
                  key={type.provider_type}
                  onSelect={() =>
                    runCommand(() => onAddProvider(type.provider_type))
                  }
                >
                  <Plus className="mr-2 h-4 w-4" />
                  <span>{type.display_name}</span>
                  <span className="ml-2 text-xs text-muted-foreground">
                    {type.category}
                  </span>
                </CommandItem>
              ))}
            </CommandGroup>
          </>
        )}

        {/* MCP Templates (Add MCP) */}
        {onAddMcpServer && (
          <>
            <CommandSeparator />
            <CommandGroup heading="Add MCP">
              {MCP_SERVER_TEMPLATES.map((template) => (
                <CommandItem
                  key={template.id}
                  onSelect={() =>
                    runCommand(() => onAddMcpServer(template.id))
                  }
                >
                  <Plus className="mr-2 h-4 w-4" />
                  <span>{template.name}</span>
                  <span className="ml-2 text-xs text-muted-foreground">
                    {template.transport}
                  </span>
                </CommandItem>
              ))}
            </CommandGroup>
          </>
        )}
      </CommandList>
    </CommandDialog>
  )
}
