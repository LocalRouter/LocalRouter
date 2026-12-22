/**
 * macOS Tray Menu component for website demo
 *
 * !! SYNC WITH: crates/lr-core/src/control/tray_menu.rs and, for the server
 * submenu, src-tauri/src/ui/tray.rs !!
 * When they change, update this component to match.
 *
 * Key sync points:
 * - Menu item labels and icons (TRAY_INDENT, ICON_PAD patterns)
 * - Menu structure (headers, separators, submenus)
 * - Usage row + submenu (request lines, per-subscription windows, one row per kind of
 *   reset with the reset-mark icon, the auto-reset row with the armed mark)
 * - Clients row + submenu (client submenus, Add & Copy Key)
 * - Server submenu (only with more than one saved server)
 * - Client submenu structure (Copy ID, settings, quick toggles, MCP, skills, coding agents)
 */

import { useState } from 'react'
import { ChevronRight, Copy, Settings } from 'lucide-react'
import { mockData } from './mockData'
import { routingPolicyIssue } from '@app/components/strategy/routing-policy-status'
import { ResetMarkIcon } from '@app/components/shared/ResetMarkIcon'
import type { RoutingPolicyIssue } from '@app/types/tauri-commands'

/** RoutingPolicyIssue::label in crates/lr-config/src/routing_policy.rs */
const TRAY_ISSUE_LABEL: Record<RoutingPolicyIssue, string> = {
  needs_decision_model: 'needs a decision model',
  needs_mode_rule: 'needs a mode rule',
  needs_destination_models: 'needs route models',
}

// Unicode spacing from tray_menu.rs (keep in sync!)
// TRAY_INDENT = '\u{2003}\u{2009}\u{2009}' (em-space + 2 thin spaces)
// ICON_PAD = '\u{2009}\u{2009}' (2 thin spaces per side)
const TRAY_INDENT = '\u2003\u2009\u2009'

interface MacOSTrayMenuProps {
  onClose: () => void
}

function MenuItem({
  icon,
  label,
  onClick,
  disabled = false,
}: {
  icon?: React.ReactNode
  label: string
  onClick?: () => void
  disabled?: boolean
}) {
  return (
    <button
      onClick={onClick}
      disabled={disabled}
      className={`w-full px-3 py-1 text-left text-[13px] flex items-center gap-2 ${
        disabled
          ? 'text-gray-400 cursor-default'
          : 'text-gray-800 hover:bg-blue-500 hover:text-white'
      }`}
    >
      {icon && <span className="w-4 text-center">{icon}</span>}
      <span>{label}</span>
    </button>
  )
}

function Separator() {
  return <div className="my-1 border-t border-gray-300/50" />
}

const MAX_TRAY_ITEMS = 10

function ClientSubmenu({ client }: { client: (typeof mockData.clients)[0] }) {
  const showLlm = client.llm_mode === 'gateway'
  const showMcp = client.mcp_mode !== 'off'
  const isProxy = client.llm_mode === 'proxy'

  return (
    <div className="py-1">
      {/* Client name header (disabled) */}
      <MenuItem label={client.name} disabled />

      {/* Enable/disable toggle */}
      <MenuItem
        label={client.enabled ? '● Enabled' : '○ Disabled'}
      />

      {/* Copy actions — proxy-mode clients get proxy connection details
          instead of the raw id/secret (kept only if MCP also enabled) */}
      {isProxy && (
        <>
          <MenuItem
            icon={<Copy className="w-3 h-3" />}
            label="Copy Proxy URL (HTTPS_PROXY)"
            onClick={() => {
              navigator.clipboard.writeText(
                `http://${client.client_id}:demo-api-key-${client.id}@127.0.0.1:3626`
              )
            }}
          />
          <MenuItem
            icon={<Copy className="w-3 h-3" />}
            label="Copy CA Cert Path"
            onClick={() => {
              navigator.clipboard.writeText('~/.localrouter/proxy/root-ca.pem')
            }}
          />
        </>
      )}
      {(!isProxy || showMcp) && (
        <>
          <MenuItem
            icon={<Copy className="w-3 h-3" />}
            label="Copy Client ID (OAuth)"
            onClick={() => {
              navigator.clipboard.writeText(client.client_id)
            }}
          />
          <MenuItem
            icon={<Copy className="w-3 h-3" />}
            label="Copy API Key / Client Secret"
            onClick={() => {
              navigator.clipboard.writeText('demo-api-key-' + client.id)
            }}
          />
        </>
      )}

      <MenuItem
        icon={<Settings className="w-3 h-3" />}
        label="Settings"
      />

      {/* Quick toggles section (hidden for mcp_only) */}
      {showLlm && (() => {
        const strategy = mockData.strategies.find(s => s.id === client.strategy_id)
        if (!strategy) return null
        const hasRateLimits = strategy.rate_limits && strategy.rate_limits.length > 0
        // Mirrors decision_routing_tray_entry in crates/lr-core/src/control/tray_menu.rs.
        const autoPermission: string = strategy.auto_config?.permission ?? 'off'
        const policy = autoPermission !== 'off' ? strategy.auto_config?.routing_policy ?? null : null
        const routingIssue = routingPolicyIssue(policy)
        const decisionRoutingLabel = !policy ? null
          : !routingIssue ? (policy.enabled ? '✓  Decision Routing' : `${TRAY_INDENT}Decision Routing`)
          : policy.enabled ? `${TRAY_INDENT}Decision Routing: ${TRAY_ISSUE_LABEL[routingIssue]}` : null

        return (
          <>
            {hasRateLimits && (
              <>
                <Separator />
                <MenuItem label="Rate Limits" disabled />
                {strategy.rate_limits.map((limit, idx) => {
                  const enabled = limit.enabled !== false
                  const valueStr = limit.limit_type === 'cost'
                    ? `$${limit.value.toFixed(2)}`
                    : `${limit.value}`
                  const typeStr = limit.limit_type === 'requests' ? 'requests'
                    : limit.limit_type === 'cost' ? '' : 'tokens'
                  const windowStr = limit.time_window_seconds === 60 ? 'min'
                    : limit.time_window_seconds === 3600 ? 'hr' : 'day'
                  const display = typeStr
                    ? `${valueStr} ${typeStr} / ${windowStr}`
                    : `${valueStr} / ${windowStr}`
                  return (
                    <MenuItem
                      key={idx}
                      label={enabled ? `✓  ${display}` : `${TRAY_INDENT}${display}`}
                    />
                  )
                })}
              </>
            )}

            {!hasRateLimits && <Separator />}

            <MenuItem
              label={strategy.free_tier_only ? '✓  Free Tier Mode' : `${TRAY_INDENT}Free Tier Mode`}
            />

            {decisionRoutingLabel && (
              <MenuItem label={decisionRoutingLabel} disabled={!!routingIssue} />
            )}


          </>
        )
      })()}

      {/* MCP Allowlist section (hidden for llm_only) */}
      {showMcp && (
        <>
          <Separator />

          <MenuItem label="MCP Allowlist" disabled />

          {mockData.mcpServers.length === 0 ? (
            <MenuItem label={`${TRAY_INDENT}No MCPs configured`} disabled />
          ) : (
            <>
              {mockData.mcpServers.slice(0, MAX_TRAY_ITEMS).map((server) => {
                const serverPerm = client.mcp_permissions.servers[server.id]
                const isAllowed =
                  serverPerm === 'allow' ||
                  (serverPerm === undefined && client.mcp_permissions.global === 'allow')
                return (
                  <MenuItem
                    key={server.id}
                    label={isAllowed ? `✓  ${server.name}` : `${TRAY_INDENT}${server.name}`}
                  />
                )
              })}

              {mockData.mcpServers.length > MAX_TRAY_ITEMS && (
                <MenuItem label={`${TRAY_INDENT}More…`} />
              )}
            </>
          )}

          <Separator />

          <MenuItem label="Skills Allowlist" disabled />

          {mockData.skills.length === 0 ? (
            <MenuItem label={`${TRAY_INDENT}No Skills configured`} disabled />
          ) : (
            <>
              {mockData.skills.slice(0, MAX_TRAY_ITEMS).map((skill) => {
                const skillPerm = client.skills_permissions.skills[skill.name]
                const isAllowed =
                  skillPerm === 'allow' ||
                  (skillPerm === undefined && client.skills_permissions.global === 'allow')
                return (
                  <MenuItem
                    key={skill.name}
                    label={isAllowed ? `✓  ${skill.name}` : `${TRAY_INDENT}${skill.name}`}
                  />
                )
              })}

              {mockData.skills.length > MAX_TRAY_ITEMS && (
                <MenuItem label={`${TRAY_INDENT}More…`} />
              )}
            </>
          )}

          <Separator />

          <MenuItem label="Coding Agent" disabled />

          {(() => {
            const isEnabled = client.coding_agent_permission !== 'off'
            const selectedAgent = client.coding_agent_type
              ? mockData.codingAgents.find(a => a.agentType === client.coding_agent_type)
              : null
            const label = selectedAgent
              ? `${isEnabled ? '✓' : TRAY_INDENT} ${selectedAgent.displayName}`
              : `${TRAY_INDENT}None selected`
            return <MenuItem label={label} />
          })()}

          <MenuItem label="✓  Catalog Compression (default)" />

          <Separator />
        </>
      )}
    </div>
  )
}

function SubmenuItem({
  label,
  isOpen,
  onToggle,
  children,
  width = 'w-64',
}: {
  label: string
  isOpen: boolean
  onToggle: () => void
  children: React.ReactNode
  width?: string
}) {
  return (
    <div className="relative">
      <button
        onClick={onToggle}
        className="w-full px-3 py-1 text-left text-[13px] flex items-center justify-between text-gray-800 hover:bg-blue-500 hover:text-white"
      >
        <span>{TRAY_INDENT}{label}</span>
        <ChevronRight className="w-3 h-3" />
      </button>
      {isOpen && (
        <div className={`absolute left-full top-0 ml-1 ${width} rounded-md bg-gray-100/95 backdrop-blur-xl shadow-xl border border-gray-300/50`}>
          {children}
        </div>
      )}
    </div>
  )
}

/** Demo subscriptions for the Usage submenu (tray_usage.rs menu lines). */
const DEMO_SUBSCRIPTIONS = [
  {
    id: 'anthropic:subscription',
    short: 'Claude',
    title: 'Claude Max 20x',
    windows: [
      '5-hour session 37% · renews Thu 18:00',
      'Weekly 45% · renews Tue 09:00 · on pace for 82%',
      'Weekly · Fable 18% · renews Tue 09:00 · on pace for 33%',
    ],
    fullest: 45,
    resets: [
      { kind: 'Fable reset', left: 2, until: 'Jan 10' },
      { kind: '5-hour reset', left: 1, until: 'Mon 09:00' },
    ],
  },
  {
    id: 'openai:subscription',
    short: 'Codex',
    title: 'ChatGPT Pro',
    windows: ['5-hour session 12% · renews Thu 20:10', 'Weekly 61% · renews Sun 14:00 · on pace for 98%'],
    fullest: 61,
    resets: [{ kind: 'full reset', left: 2, until: 'Dec 31' }],
  },
]

/** The reset mark as tray_menu.rs draws it in the menu (gray, not a template image). */
function MarkIcon({ armed = false }: { armed?: boolean }) {
  return <ResetMarkIcon armed={armed} className="inline-block h-3.5 w-3.5 text-gray-500" />
}

function UsageSubmenu({ onClose }: { onClose: () => void }) {
  const [auto, setAuto] = useState<Record<string, boolean>>({ 'openai:subscription': true })
  const [left, setLeft] = useState<Record<string, number>>(
    Object.fromEntries(DEMO_SUBSCRIPTIONS.flatMap((a) => a.resets.map((r) => [`${a.id}|${r.kind}`, r.left]))),
  )
  return (
    <div className="py-1">
      <MenuItem label="Usage" disabled />
      <MenuItem label={`${TRAY_INDENT}ALL   1.2M tok · 0.8k req · $3.1 · 24h`} onClick={onClose} />
      {mockData.clients.slice(0, 2).map((client, i) => (
        <MenuItem
          key={client.id}
          label={`${TRAY_INDENT}${client.name
            .replace(/[^A-Za-z0-9]/g, '')
            .toUpperCase()
            .slice(0, 4)
            .padEnd(4)}  ${i === 0 ? '24k tok · 31 req · $0.4 · 24h' : '9.8k tok · 12 req · $0.2 · 24h'}`}
          onClick={onClose}
        />
      ))}
      {DEMO_SUBSCRIPTIONS.map((a) => {
        const kinds = a.resets
          .map((r) => ({ ...r, key: `${a.id}|${r.kind}`, left: left[`${a.id}|${r.kind}`] ?? 0 }))
          .filter((r) => r.left > 0)
        return (
          <div key={a.id}>
            <Separator />
            <MenuItem label={a.title} disabled />
            {a.windows.map((w) => (
              <MenuItem key={w} label={`${TRAY_INDENT}${w}`} onClick={onClose} />
            ))}
            {kinds.map((r) => (
              <MenuItem
                key={r.key}
                icon={<MarkIcon />}
                label={`Use ${/^[aeiou]/i.test(r.kind) ? 'an' : 'a'} ${r.kind} now · ${r.left} left · until ${r.until}`}
                onClick={() => setLeft({ ...left, [r.key]: r.left - 1 })}
              />
            ))}
            {(kinds.length > 0 || auto[a.id]) && (
              <MenuItem
                icon={<MarkIcon armed />}
                label={`Auto-reset at limit: ${auto[a.id] ? 'On' : 'Off'}`}
                onClick={() => setAuto({ ...auto, [a.id]: !auto[a.id] })}
              />
            )}
          </div>
        )
      })}
    </div>
  )
}

const DEMO_SERVERS = ['Built-in server', 'Home server']

export function MacOSTrayMenu({ onClose }: MacOSTrayMenuProps) {
  const [server, setServer] = useState(DEMO_SERVERS[0])
  const [openSubmenu, setOpenSubmenu] = useState<string | null>(null)
  const [openClient, setOpenClient] = useState<string | null>(null)

  return (
    <>
      {/* Backdrop to close on outside click */}
      <div className="fixed inset-0 z-40" onClick={onClose} />

      <div className="absolute right-4 top-7 z-50 w-64 rounded-md bg-gray-100/95 backdrop-blur-xl shadow-xl border border-gray-300/50 py-1 text-[13px]">
        {/* Header - sync with tray_menu.rs */}
        <div className="px-3 py-1 text-gray-400 cursor-default text-[13px]">
          LocalRouter on {mockData.serverConfig.host}:{mockData.serverConfig.port}
        </div>

        {/* Settings */}
        <MenuItem
          icon={<Settings className="w-3 h-3" />}
          label="Settings..."
          onClick={onClose}
        />

        <Separator />

        {/* Usage row: each subscription at its fullest window */}
        <SubmenuItem
          label={`Usage    ${DEMO_SUBSCRIPTIONS.map((a) => `${a.short} ${a.fullest}%`).join(' · ')}`}
          isOpen={openSubmenu === 'usage'}
          onToggle={() => setOpenSubmenu(openSubmenu === 'usage' ? null : 'usage')}
          width="w-96"
        >
          <UsageSubmenu onClose={onClose} />
        </SubmenuItem>

        {/* Clients row: client submenus and Add & Copy Key */}
        <SubmenuItem
          label="Clients"
          isOpen={openSubmenu === 'clients'}
          onToggle={() => setOpenSubmenu(openSubmenu === 'clients' ? null : 'clients')}
        >
          <div className="py-1">
            {mockData.clients.map((client) => (
              <SubmenuItem
                key={client.id}
                label={client.name}
                isOpen={openClient === client.id}
                onToggle={() => setOpenClient(openClient === client.id ? null : client.id)}
              >
                <ClientSubmenu client={client} />
              </SubmenuItem>
            ))}
            <Separator />
            <MenuItem icon="+" label="Add && Copy Key" />
          </div>
        </SubmenuItem>

        <Separator />

        {/* Which server the app controls */}
        <SubmenuItem
          label={`Server: ${server}`}
          isOpen={openSubmenu === 'server'}
          onToggle={() => setOpenSubmenu(openSubmenu === 'server' ? null : 'server')}
        >
          <div className="py-1">
            {DEMO_SERVERS.map((name) => (
              <MenuItem
                key={name}
                label={`${name === server ? '✓  ' : TRAY_INDENT}${name}`}
                onClick={() => setServer(name)}
              />
            ))}
          </div>
        </SubmenuItem>

        {/* Quit */}
        <MenuItem icon="⏻" label="Quit" />
      </div>
    </>
  )
}
