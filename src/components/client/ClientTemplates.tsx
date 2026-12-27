/**
 * Client template definitions and selection grid.
 *
 * Follows the McpServerTemplates pattern for consistent UX.
 * Templates define app-specific connection configurations for
 * coding assistants, IDEs, and other LLM/MCP-consuming apps.
 */

import React from 'react'
import ServiceIcon from '../ServiceIcon'
import type { ClientMode, LlmMode, McpMode } from '@/types/tauri-commands'

/** Project a legacy single-axis ClientMode onto the LLM + MCP axes.
 *  Mirrors Rust `ClientMode::split` (crates/lr-config/src/types.rs). */
export function splitClientMode(mode: ClientMode): { llmMode: LlmMode; mcpMode: McpMode } {
  switch (mode) {
    case 'both':
      return { llmMode: 'gateway', mcpMode: 'gateway' }
    case 'llm_only':
      return { llmMode: 'gateway', mcpMode: 'off' }
    case 'mcp_only':
      return { llmMode: 'off', mcpMode: 'gateway' }
    case 'mcp_via_llm':
      return { llmMode: 'gateway', mcpMode: 'via_llm' }
  }
}

/** The default LLM/MCP modes a template should apply to a new client. */
export function templateDefaultModes(template: ClientTemplate): { llmMode: LlmMode; mcpMode: McpMode } {
  // A template that exists to wrap a provider's port is only meaningful in
  // reverse-proxy mode, and has no MCP surface of its own.
  if (template.supportsReverseProxy && !template.supportsLlm) {
    return { llmMode: 'reverse_proxy', mcpMode: 'off' }
  }
  return splitClientMode(template.defaultMode)
}

/** Collapse the LLM + MCP axes back onto a legacy ClientMode for visualizations
 *  and gating that still think in the single-axis vocabulary. Mirrors Rust
 *  `Client::effective_client_mode`. Proxy LLM modes collapse onto their nearest
 *  gateway-shaped equivalent. */
export function combineClientMode(llmMode: LlmMode, mcpMode: McpMode): ClientMode {
  if (mcpMode === 'via_llm') return 'mcp_via_llm'
  if (llmMode === 'reverse_proxy') return mcpMode === 'gateway' ? 'both' : 'llm_only'
  if (llmMode === 'gateway' && mcpMode === 'gateway') return 'both'
  if (llmMode === 'gateway' && mcpMode === 'off') return 'llm_only'
  if (mcpMode === 'gateway') return 'mcp_only'
  return 'llm_only'
}

export type ClientTemplateCategory = 'coding_assistants' | 'ide_extensions' | 'ides' | 'chat' | 'automation' | 'local_providers' | 'cli'

export interface ClientTemplateEnvVar {
  name: string
  /** Placeholders: {{BASE_URL}}, {{CLIENT_SECRET}}, {{CLIENT_ID}} */
  value: string
  description?: string
}

export interface SnippetContext {
  models: Array<{ id: string }>
}

export interface ClientTemplateConfigFile {
  /** With {{HOME_DIR}}, {{CONFIG_DIR}} or {{GOOSE_DIR}} placeholder */
  path: string
  /** Template JSON with placeholders. Can be a function for dynamic content (e.g. model lists). */
  jsonSnippet: string | ((context: SnippetContext) => string)
  description?: string
}

export interface ClientTemplate {
  id: string
  name: string
  description: string
  category: ClientTemplateCategory
  icon: string
  defaultMode: ClientMode
  setupType: 'env_vars' | 'config_file' | 'generic'
  envVars?: ClientTemplateEnvVar[]
  configFile?: ClientTemplateConfigFile
  /** Separate MCP config file (when MCP config lives in a different file than the main config) */
  mcpConfigFile?: ClientTemplateConfigFile
  /** Note about MCP prerequisites (e.g. required skills/plugins) */
  mcpNote?: string
  manualInstructions?: string
  docsUrl?: string
  supportsMcp: boolean
  supportsLlm: boolean
  /**
   * Whether this client can use the HTTPS inspection proxy. True for tools that
   * (a) send LLM traffic directly to a host the proxy intercepts
   * (api.anthropic.com, api.openai.com, chatgpt.com) and (b) can be made to
   * trust the proxy's root CA — via a CA env var, or via the OS trust store
   * for tools that expose no CA setting (see `proxyRequiresSystemCa`).
   *
   * Tools whose inference runs on a vendor backend (Cursor, Amp, JetBrains AI
   * subscription) are deliberately left off: no traffic ever reaches an
   * intercepted host. Undefined = not supported.
   *
   * Per-template mechanisms and caveats live in the backend
   * (`crates/lr-core/src/launcher/proxy_setup.rs`); the research behind each
   * decision is in `plan/2026-07-29-HTTPS_PROXY_CLIENT_AUTOCONFIG_RESEARCH.md`.
   */
  supportsProxy?: boolean
  /**
   * Whether this template wraps a local LLM provider in reverse-proxy mode:
   * LocalRouter binds the port the provider already owns and forwards to the
   * provider on a new one, so every app pointed at the old address keeps
   * working and becomes visible in the Monitor.
   *
   * Only local providers qualify — there is a port on this machine to take
   * over. Per-provider relocation mechanics live in the backend
   * (`crates/lr-core/src/launcher/reverse_setup.rs`).
   */
  supportsReverseProxy?: boolean
  /** Ports involved in the wrap: what apps use, and where the provider moves. */
  reverseProxy?: { listenPort: number; upstreamPort: number }
  binaryNames?: string[]
  /**
   * MCP goes through the STDIO bridge by default so pushed events arrive as
   * Claude Code Channels. Claude Code accepts Channels only from a stdio
   * server using the pre-2026-07-28 handshake; over HTTP LocalRouter serves
   * tools but cannot wake Claude. HTTP stays available as tools only.
   */
  pushChannels?: boolean
}

export const CLIENT_TEMPLATES: ClientTemplate[] = [
  // === Coding Assistants (CLI) ===
  {
    id: 'claude-code',
    name: 'Claude Code',
    description: 'Anthropic\'s CLI coding assistant with MCP support.',
    category: 'coding_assistants',
    icon: 'anthropic',
    defaultMode: 'both',
    setupType: 'env_vars',
    envVars: [
      { name: 'ANTHROPIC_BASE_URL', value: '{{BASE_URL}}', description: 'LocalRouter API endpoint' },
      { name: 'ANTHROPIC_API_KEY', value: '{{CLIENT_SECRET}}', description: 'Client secret' },
    ],
    docsUrl: 'https://docs.anthropic.com/en/docs/claude-code',
    supportsMcp: true,
    supportsLlm: true,
    supportsProxy: true,
    binaryNames: ['claude'],
    pushChannels: true,
  },
  {
    id: 'codex',
    name: 'Codex',
    description: 'OpenAI\'s CLI coding assistant with MCP support.',
    category: 'coding_assistants',
    icon: 'openai',
    defaultMode: 'both',
    setupType: 'config_file',
    envVars: [
      { name: 'OPENAI_BASE_URL', value: '{{BASE_URL}}', description: 'LocalRouter API endpoint' },
      { name: 'OPENAI_API_KEY', value: '{{CLIENT_SECRET}}', description: 'Client secret' },
    ],
    configFile: {
      path: '{{HOME_DIR}}/.codex/config.toml',
      jsonSnippet: `[mcp_servers.localrouter]\nurl = "{{BASE_URL}}"\nhttp_headers = { "Authorization" = "Bearer {{CLIENT_SECRET}}" }`,
      description: 'Adds LocalRouter as an MCP server. LLM routing uses env vars at launch time.',
    },
    docsUrl: 'https://developers.openai.com/codex/config-reference/',
    supportsMcp: true,
    supportsLlm: true,
    supportsProxy: true,
    binaryNames: ['codex'],
  },
  {
    id: 'aider',
    name: 'Aider',
    description: 'AI pair programming in the terminal.',
    category: 'coding_assistants',
    icon: 'aider',
    defaultMode: 'llm_only',
    setupType: 'env_vars',
    envVars: [
      { name: 'OPENAI_API_BASE', value: '{{BASE_URL}}', description: 'LocalRouter API endpoint' },
      { name: 'OPENAI_API_KEY', value: '{{CLIENT_SECRET}}', description: 'Client secret' },
    ],
    docsUrl: 'https://aider.chat',
    supportsMcp: false,
    supportsProxy: true,
    supportsLlm: true,
    binaryNames: ['aider'],
  },
  {
    id: 'opencode',
    name: 'OpenCode',
    description: 'Terminal-based coding assistant with multi-provider support.',
    category: 'coding_assistants',
    icon: 'opencode',
    defaultMode: 'both',
    setupType: 'config_file',
    configFile: {
      path: '{{CONFIG_DIR}}/opencode/opencode.json',
      jsonSnippet: ({ models }) => {
        const modelsMap: Record<string, { name: string }> = {}
        for (const m of models) {
          modelsMap[m.id] = { name: m.id }
        }
        return JSON.stringify({
          provider: {
            localrouter: {
              npm: '@ai-sdk/openai-compatible',
              name: 'LocalRouter',
              options: { baseURL: '{{BASE_URL}}/v1', apiKey: '{{CLIENT_SECRET}}' },
              models: modelsMap,
            },
          },
          mcp: {
            localrouter: {
              type: 'remote',
              url: '{{BASE_URL}}',
              headers: {
                Authorization: 'Bearer {{CLIENT_SECRET}}',
              },
            },
          },
        }, null, 2)
      },
      description: 'Adds LocalRouter as a provider and MCP server.',
    },
    docsUrl: 'https://opencode.ai',
    supportsMcp: true,
    supportsProxy: true,
    supportsLlm: true,
    binaryNames: ['opencode'],
  },
  {
    id: 'droid',
    name: 'Droid',
    description: 'AI coding assistant by Factory.',
    category: 'coding_assistants',
    icon: 'droid',
    defaultMode: 'both',
    setupType: 'config_file',
    configFile: {
      path: '{{HOME_DIR}}/.factory/settings.json',
      jsonSnippet: JSON.stringify({
        customModels: [{
          model: 'localrouter',
          baseUrl: '{{BASE_URL}}',
          apiKey: '{{CLIENT_SECRET}}',
          provider: 'generic-chat-completion-api',
        }],
      }, null, 2),
      description: 'Adds LocalRouter as a custom model provider.',
    },
    docsUrl: 'https://www.factory.ai',
    supportsMcp: true,
    supportsLlm: true,
    binaryNames: ['droid'],
  },
  {
    id: 'goose',
    name: 'Goose',
    description: 'Block\'s agentic coding assistant (desktop & CLI).',
    category: 'coding_assistants',
    icon: 'goose',
    defaultMode: 'both',
    setupType: 'config_file',
    configFile: {
      path: '{{GOOSE_DIR}}/custom_providers/localrouter.json',
      jsonSnippet: ({ models }) => JSON.stringify({
        name: 'localrouter',
        engine: 'openai',
        display_name: 'LocalRouter',
        api_key_env: '',
        base_url: '{{BASE_URL}}',
        base_path: 'chat/completions',
        models: models.map(model => ({ name: model.id })),
        headers: { Authorization: 'Bearer {{CLIENT_SECRET}}' },
        requires_auth: false,
        supports_streaming: true,
        dynamic_models: false,
      }, null, 2),
      description: 'Adds a LocalRouter provider with the models permitted for this client.',
    },
    mcpConfigFile: {
      path: '{{GOOSE_DIR}}/config.yaml',
      jsonSnippet: `extensions:
  localrouter:
    type: streamable_http
    name: LocalRouter
    uri: "{{BASE_URL}}"
    enabled: true
    headers:
      Authorization: "Bearer {{CLIENT_SECRET}}"`,
      description: 'Merge this LocalRouter extension into the existing extensions in config.yaml.',
    },
    manualInstructions: 'After saving the provider file, restart Goose and select the LocalRouter provider and one of its permitted models. Automatic configuration also selects the LocalRouter provider and a permitted model in config.yaml.',
    docsUrl: 'https://block.github.io/goose',
    supportsMcp: true,
    supportsProxy: true,
    supportsLlm: true,
    binaryNames: ['goose'],
  },
  {
    id: 'openclaw',
    name: 'OpenClaw',
    description: 'AI assistant bridging messaging apps to coding agents.',
    category: 'coding_assistants',
    icon: 'openclaw',
    defaultMode: 'both',
    setupType: 'config_file',
    configFile: {
      path: '{{HOME_DIR}}/.openclaw/openclaw.json',
      jsonSnippet: JSON.stringify({
        models: {
          providers: {
            localrouter: {
              baseUrl: '{{BASE_URL}}',
              apiKey: '{{CLIENT_SECRET}}',
              api: 'openai-completions',
            },
          },
        },
      }, null, 2),
      description: 'Adds LocalRouter as an OpenAI-compatible provider.',
    },
    mcpConfigFile: {
      path: '{{HOME_DIR}}/.openclaw/config/mcporter.json',
      jsonSnippet: JSON.stringify({
        mcpServers: {
          localrouter: {
            baseUrl: '{{BASE_URL}}',
            headers: {
              Authorization: 'Bearer {{CLIENT_SECRET}}',
            },
          },
        },
        imports: [],
      }, null, 2),
      description: 'Adds LocalRouter as an MCP server via MCPorter.',
    },
    mcpNote: 'Requires the MCPorter skill to be installed in OpenClaw. Install it from clawhub.ai/steipete/mcporter.',
    docsUrl: 'https://docs.openclaw.ai',
    supportsMcp: true,
    supportsProxy: true,
    supportsLlm: true,
    // Audit: only 'openclaw' is documented; 'clawdbot' not found in public docs.
    // See: https://docs.openclaw.ai/cli/models
    binaryNames: ['openclaw'],
  },
  {
    id: 'pi',
    name: 'Pi',
    description: 'Minimal open-source coding agent with custom OpenAI-compatible providers and MCP support.',
    category: 'coding_assistants',
    icon: 'pi',
    defaultMode: 'both',
    setupType: 'config_file',
    configFile: {
      path: '{{HOME_DIR}}/.pi/agent/models.json',
      jsonSnippet: ({ models }) => {
        const modelEntries = (models.length > 0 ? models : [{ id: 'localrouter/auto' }]).map((m) => ({
          id: m.id,
          name: m.id,
        }))
        return JSON.stringify({
          providers: {
            localrouter: {
              baseUrl: '{{BASE_URL}}/v1',
              api: 'openai-completions',
              apiKey: '{{CLIENT_SECRET}}',
              models: modelEntries,
            },
          },
        }, null, 2)
      },
      description: 'Adds LocalRouter as an OpenAI-compatible provider. Automatic configuration also makes LocalRouter the default in ~/.pi/agent/settings.json, but only when no default provider is set and no other custom provider is configured.',
    },
    mcpConfigFile: {
      path: '{{HOME_DIR}}/.pi/agent/mcp.json',
      jsonSnippet: JSON.stringify({
        mcpServers: {
          localrouter: {
            url: '{{BASE_URL}}',
            headers: {
              Authorization: 'Bearer {{CLIENT_SECRET}}',
            },
          },
        },
      }, null, 2),
      description: 'Adds LocalRouter as a Streamable HTTP MCP server for Pi\'s built-in MCP support (Pi 0.99 or later). Run /reload in a running Pi session to pick up changes; /mcp shows the connection.',
    },
    docsUrl: 'https://pi.dev/docs/latest/models',
    supportsMcp: true,
    supportsProxy: false,
    supportsLlm: true,
    binaryNames: ['pi'],
  },

  // === IDE Extensions (VS Code) ===
  {
    id: 'cline',
    name: 'Cline',
    description: 'AI coding assistant VS Code extension with agentic capabilities.',
    category: 'ide_extensions',
    icon: 'cline',
    defaultMode: 'llm_only',
    setupType: 'generic',
    manualInstructions: 'In Cline settings: set API Provider to "OpenAI Compatible", set Base URL to {{BASE_URL}}, and enter your client secret as the API key.',
    docsUrl: 'https://docs.cline.bot',
    supportsMcp: false,
    supportsProxy: true,
    supportsLlm: true,
  },
  {
    id: 'roo-code',
    name: 'Roo Code',
    description: 'AI coding assistant VS Code extension (fork of Cline).',
    category: 'ide_extensions',
    icon: 'roo-code',
    defaultMode: 'llm_only',
    setupType: 'generic',
    manualInstructions: 'In Roo Code settings: set API Provider to "OpenAI Compatible", set Base URL to {{BASE_URL}}, and enter your client secret as the API key.',
    docsUrl: 'https://github.com/RooVetGit/Roo-Code',
    supportsMcp: false,
    supportsProxy: true,
    supportsLlm: true,
  },
  {
    id: 'vscode-continue',
    name: 'VS Code + Continue',
    description: 'Continue extension for VS Code with OpenAI-compatible providers.',
    category: 'ide_extensions',
    icon: 'vscode-continue',
    defaultMode: 'llm_only',
    setupType: 'generic',
    manualInstructions: 'In Continue settings, add an OpenAI-compatible provider with base URL {{BASE_URL}} and API key set to your client secret.',
    docsUrl: 'https://docs.continue.dev',
    supportsMcp: false,
    supportsProxy: true,
    supportsLlm: true,
  },

  // === IDEs & Editors ===
  // NOTE: Windsurf removed — does not support custom OpenAI-compatible base URLs,
  // only BYOK for specific models. See: https://docs.windsurf.com/windsurf/models
  {
    id: 'cursor',
    name: 'Cursor',
    description: 'AI-first code editor built on VS Code.',
    category: 'ides',
    icon: 'cursor',
    defaultMode: 'both',
    setupType: 'config_file',
    configFile: {
      path: '{{CONFIG_DIR}}/Cursor/User/settings.json',
      jsonSnippet: JSON.stringify({
        'openai.apiBaseUrl': '{{BASE_URL}}',
        'openai.apiKey': '{{CLIENT_SECRET}}',
      }, null, 2),
      description: 'Configures Cursor to use LocalRouter as its OpenAI-compatible backend.',
    },
    docsUrl: 'https://cursor.com',
    supportsMcp: true,
    supportsLlm: true,
    binaryNames: ['cursor'],
  },
  {
    id: 'zed',
    name: 'Zed',
    description: 'Modern code editor with built-in LLM provider support.',
    category: 'ides',
    icon: 'zed',
    defaultMode: 'llm_only',
    setupType: 'generic',
    manualInstructions: 'In Zed: click the star icon > Configure > LLM Providers > add an OpenAI-compatible provider with host URL {{BASE_URL}} and your client secret as the API key.',
    docsUrl: 'https://zed.dev',
    supportsMcp: false,
    supportsProxy: true,
    supportsLlm: true,
    binaryNames: ['zed'],
  },
  {
    id: 'jetbrains',
    name: 'JetBrains',
    description: 'IntelliJ, PyCharm, and other JetBrains IDEs with AI assistant.',
    category: 'ides',
    icon: 'jetbrains',
    defaultMode: 'llm_only',
    setupType: 'generic',
    manualInstructions: 'In your JetBrains IDE: open the AI chat sidebar > Set up Local Models > add an OpenAI-compatible provider with host URL {{BASE_URL}} and your client secret as the API key.',
    docsUrl: 'https://www.jetbrains.com/ai',
    supportsMcp: false,
    supportsLlm: true,
  },
  {
    id: 'xcode',
    name: 'Xcode',
    description: 'Apple\'s IDE with AI intelligence features (macOS only).',
    category: 'ides',
    icon: 'xcode',
    defaultMode: 'llm_only',
    setupType: 'generic',
    manualInstructions: 'In Xcode 26+: Settings > Intelligence > Internet Hosted > enter URL {{BASE_URL}} and your client secret as the API key, then click Add.',
    docsUrl: 'https://developer.apple.com/xcode',
    supportsMcp: false,
    supportsLlm: true,
  },

  // === Chat UIs ===
  {
    id: 'open-webui',
    name: 'Open WebUI',
    description: 'Self-hosted web UI for LLMs with OpenAI-compatible API.',
    category: 'chat',
    icon: 'open-webui',
    defaultMode: 'llm_only',
    setupType: 'generic',
    manualInstructions: 'In Open WebUI settings, add an OpenAI-compatible connection. Set the API URL to {{BASE_URL}} and the API key to your client secret.',
    docsUrl: 'https://openwebui.com',
    supportsMcp: false,
    supportsLlm: true,
  },
  {
    id: 'lobechat',
    name: 'LobeChat',
    description: 'Modern chat UI with multi-provider support.',
    category: 'chat',
    icon: 'lobechat',
    defaultMode: 'llm_only',
    setupType: 'generic',
    // Audit: LobeChat uses env vars for OpenAI-compatible proxies, not an in-UI provider flow.
    // See: https://lobehub.com/docs/self-hosting/environment-variables/model-provider
    manualInstructions: 'In your LobeChat deployment, set the environment variable OPENAI_API_KEY to your client secret and OPENAI_PROXY_URL to {{BASE_URL}} to route OpenAI requests through LocalRouter.',
    docsUrl: 'https://lobechat.com',
    supportsMcp: false,
    supportsLlm: true,
  },
  {
    id: 'onyx',
    name: 'Onyx',
    description: 'Self-hosted chat with agents, RAG, and MCP support.',
    category: 'chat',
    icon: 'onyx',
    defaultMode: 'both',
    setupType: 'generic',
    manualInstructions: 'In Onyx setup: select an OpenAI-compatible LLM provider, set the API URL to {{BASE_URL}} and the API key to your client secret.',
    docsUrl: 'https://docs.onyx.app',
    supportsMcp: true,
    supportsLlm: true,
  },

  // === Automation & Notebooks ===
  {
    id: 'marimo',
    name: 'marimo',
    description: 'Reactive Python notebook with AI chat and code completion.',
    category: 'automation',
    icon: 'marimo',
    defaultMode: 'llm_only',
    setupType: 'generic',
    manualInstructions: 'In marimo: User Settings > AI tab > configure an OpenAI-compatible provider with base URL {{BASE_URL}} and your client secret as the API key.',
    docsUrl: 'https://marimo.io',
    supportsMcp: false,
    supportsLlm: true,
    binaryNames: ['marimo'],
  },
  {
    id: 'n8n',
    name: 'n8n',
    description: 'Low-code workflow automation with AI nodes.',
    category: 'automation',
    icon: 'n8n',
    defaultMode: 'llm_only',
    setupType: 'generic',
    // Audit: n8n uses an "OpenAI" credential type, not "OpenAI-compatible".
    manualInstructions: 'In n8n: Create Credential > select OpenAI > set API Key to your client secret, and set Base URL to {{BASE_URL}}.',
    docsUrl: 'https://docs.n8n.io',
    supportsMcp: false,
    supportsLlm: true,
  },
  // === Wrap a Local Provider (reverse proxy) ===
  {
    id: 'reverse-ollama',
    name: 'Ollama',
    description: 'Wrap your local Ollama so every app using it shows up in the Monitor.',
    category: 'local_providers',
    icon: 'ollama',
    defaultMode: 'llm_only',
    setupType: 'generic',
    manualInstructions:
      'Move Ollama to port 11435, then let LocalRouter listen on 11434. ' +
      'Apps keep using port 11434 exactly as before.',
    docsUrl: 'https://docs.ollama.com/',
    supportsMcp: false,
    supportsLlm: false,
    supportsReverseProxy: true,
    reverseProxy: { listenPort: 11434, upstreamPort: 11435 },
  },
  {
    id: 'reverse-lmstudio',
    name: 'LM Studio',
    description: 'Wrap LM Studio\'s local server and keep every connected app working.',
    category: 'local_providers',
    icon: 'lmstudio',
    defaultMode: 'llm_only',
    setupType: 'generic',
    manualInstructions:
      'Move LM Studio to port 1235, then let LocalRouter listen on 1234. ' +
      'Apps keep using port 1234 exactly as before.',
    docsUrl: 'https://lmstudio.ai/docs/app/api',
    supportsMcp: false,
    supportsLlm: false,
    supportsReverseProxy: true,
    reverseProxy: { listenPort: 1234, upstreamPort: 1235 },
  },
  {
    id: 'reverse-jan',
    name: 'Jan',
    description: 'Wrap Jan\'s local API server to monitor everything that talks to it.',
    category: 'local_providers',
    icon: 'jan',
    defaultMode: 'llm_only',
    setupType: 'generic',
    manualInstructions:
      'Move Jan to port 1338, then let LocalRouter listen on 1337. ' +
      'Apps keep using port 1337 exactly as before.',
    docsUrl: 'https://jan.ai/docs/api-server',
    supportsMcp: false,
    supportsLlm: false,
    supportsReverseProxy: true,
    reverseProxy: { listenPort: 1337, upstreamPort: 1338 },
  },
  {
    id: 'reverse-gpt4all',
    name: 'GPT4All',
    description: 'Wrap GPT4All\'s API server so its traffic is visible.',
    category: 'local_providers',
    icon: 'gpt4all',
    defaultMode: 'llm_only',
    setupType: 'generic',
    manualInstructions:
      'Move GPT4All to port 4892, then let LocalRouter listen on 4891. ' +
      'Apps keep using port 4891 exactly as before.',
    docsUrl: 'https://docs.gpt4all.io/gpt4all_api_server/home.html',
    supportsMcp: false,
    supportsLlm: false,
    supportsReverseProxy: true,
    reverseProxy: { listenPort: 4891, upstreamPort: 4892 },
  },
  {
    id: 'reverse-localai',
    name: 'LocalAI',
    description: 'Wrap LocalAI\'s endpoint and monitor every app that uses it.',
    category: 'local_providers',
    icon: 'localai',
    defaultMode: 'llm_only',
    setupType: 'generic',
    manualInstructions:
      'Move LocalAI to port 8081, then let LocalRouter listen on 8080. ' +
      'Apps keep using port 8080 exactly as before.',
    docsUrl: 'https://localai.io/basics/getting_started/',
    supportsMcp: false,
    supportsLlm: false,
    supportsReverseProxy: true,
    reverseProxy: { listenPort: 8080, upstreamPort: 8081 },
  },
  {
    id: 'reverse-llamacpp',
    name: 'llama.cpp',
    description: 'Wrap llama-server so its traffic runs through LocalRouter.',
    category: 'local_providers',
    icon: 'llamacpp',
    defaultMode: 'llm_only',
    setupType: 'generic',
    manualInstructions:
      'Move llama.cpp to port 8082, then let LocalRouter listen on 8080. ' +
      'Apps keep using port 8080 exactly as before.',
    docsUrl: 'https://github.com/ggml-org/llama.cpp/tree/master/tools/server',
    supportsMcp: false,
    supportsLlm: false,
    supportsReverseProxy: true,
    reverseProxy: { listenPort: 8080, upstreamPort: 8082 },
  },
  {
    id: 'reverse-laya',
    name: 'Laya',
    description: 'Wrap laya-serve so its System One decisions run through LocalRouter.',
    category: 'local_providers',
    icon: 'laya',
    defaultMode: 'llm_only',
    setupType: 'generic',
    manualInstructions:
      'Move laya-serve to port 8001, then let LocalRouter listen on 8000. ' +
      'Apps keep using port 8000 exactly as before.',
    docsUrl: 'https://huggingface.co/convaiinnovations/laya',
    supportsMcp: false,
    supportsLlm: false,
    supportsReverseProxy: true,
    reverseProxy: { listenPort: 8000, upstreamPort: 8001 },
  },
  {
    id: 'reverse-kev',
    name: 'Kev',
    description: 'Wrap kev.serve so its System One decisions run through LocalRouter.',
    category: 'local_providers',
    icon: 'kev',
    defaultMode: 'llm_only',
    setupType: 'generic',
    manualInstructions:
      'Move kev.serve to port 8010, then let LocalRouter listen on 8009. ' +
      'Apps keep using port 8009 exactly as before.',
    docsUrl: 'https://github.com/jaredpalmer/kev',
    supportsMcp: false,
    supportsLlm: false,
    supportsReverseProxy: true,
    reverseProxy: { listenPort: 8009, upstreamPort: 8010 },
  },
  {
    id: 'reverse-custom',
    name: 'Custom / Other',
    description: 'Wrap any local server: you choose the port to take over and the port it moves to.',
    category: 'local_providers',
    icon: 'custom',
    defaultMode: 'llm_only',
    setupType: 'generic',
    manualInstructions:
      'Pick the port your apps already use and the port the server should move to. ' +
      'Restart the server on the new port, then start the listener.',
    supportsMcp: false,
    supportsLlm: false,
    supportsReverseProxy: true,
    reverseProxy: { listenPort: 8000, upstreamPort: 8001 },
  },
]

export const CUSTOM_CLIENT_TEMPLATE: ClientTemplate = {
  id: 'custom',
  name: 'Custom',
  description: 'Manual setup for any OpenAI-compatible application.',
  category: 'cli',
  icon: 'custom',
  defaultMode: 'both',
  setupType: 'generic',
  supportsMcp: true,
  supportsLlm: true,
  supportsProxy: true,
}

// Category metadata for display
const CATEGORY_INFO: Record<ClientTemplateCategory, { title: string; description: string }> = {
  coding_assistants: { title: 'Coding Assistants', description: 'CLI-based AI coding tools' },
  ide_extensions: { title: 'IDE Extensions', description: 'AI coding extensions for VS Code' },
  ides: { title: 'IDEs & Editors', description: 'AI-powered code editors' },
  chat: { title: 'Chat UIs', description: 'Web-based chat interfaces' },
  automation: { title: 'Automation & Notebooks', description: 'Workflow automation and data science' },
  local_providers: {
    title: 'Wrap a Local Provider',
    description: 'Take over a local LLM server\'s port so every app using it is monitored — no app changes',
  },
  cli: { title: 'Other', description: 'Custom and generic clients' },
}

const CATEGORY_ORDER: ClientTemplateCategory[] = [
  'coding_assistants',
  'ide_extensions',
  'ides',
  'chat',
  'automation',
  'local_providers',
  'cli',
]

interface ClientTemplatesProps {
  onSelectTemplate: (template: ClientTemplate) => void
}

export const ClientTemplates: React.FC<ClientTemplatesProps> = ({ onSelectTemplate }) => {
  // Group templates by category
  const templatesByCategory = CATEGORY_ORDER.reduce((acc, category) => {
    const templates = CLIENT_TEMPLATES.filter(t => t.category === category)
    if (templates.length > 0) {
      acc[category] = templates
    }
    return acc
  }, {} as Record<ClientTemplateCategory, ClientTemplate[]>)

  const TemplateButton = ({ template }: { template: ClientTemplate }) => (
    <button
      onClick={() => onSelectTemplate(template)}
      className="flex flex-col items-center gap-2 p-4 rounded-lg border-2 border-muted hover:border-primary hover:bg-accent transition-colors focus:outline-none focus:ring-2 focus:ring-ring focus:ring-offset-2"
    >
      <ServiceIcon service={template.id} size={40} />
      <div className="text-center">
        <p className="font-medium text-sm">{template.name}</p>
        <p className="text-xs text-muted-foreground line-clamp-2 mt-0.5">
          {template.description}
        </p>
      </div>
    </button>
  )

  return (
    <div className="space-y-6">
      {CATEGORY_ORDER.map(category => {
        const templates = templatesByCategory[category]
        if (!templates) return null
        const info = CATEGORY_INFO[category]
        return (
          <div key={category} className="space-y-3">
            <div>
              <h3 className="text-sm font-semibold">{info.title}</h3>
              <p className="text-xs text-muted-foreground">{info.description}</p>
            </div>
            <div className="grid grid-cols-2 sm:grid-cols-3 gap-3">
              {templates.map((template) => (
                <TemplateButton key={template.id} template={template} />
              ))}
            </div>
          </div>
        )
      })}

    </div>
  )
}

/** Goose's configuration folder. The server's own folders tell its system. */
function gooseDir(configDir?: string): string {
  const isWindows = configDir !== undefined && /^([A-Za-z]:|\\\\)/.test(configDir)
  return isWindows ? '{{CONFIG_DIR}}\\Block\\goose\\config' : '{{HOME_DIR}}/.config/goose'
}

/** Resolve placeholders in template strings */
export function resolveTemplatePlaceholders(
  text: string,
  baseUrl: string,
  clientSecret: string,
  clientId: string,
  homeDir?: string,
  configDir?: string,
): string {
  let result = text
    .replace(/\{\{BASE_URL\}\}/g, baseUrl)
    .replace(/\{\{CLIENT_SECRET\}\}/g, clientSecret)
    .replace(/\{\{CLIENT_ID\}\}/g, clientId)
    .replace(/\{\{GOOSE_DIR\}\}/g, gooseDir(configDir))
  if (homeDir) {
    result = result.replace(/\{\{HOME_DIR\}\}/g, homeDir)
  }
  if (configDir) {
    result = result.replace(/\{\{CONFIG_DIR\}\}/g, configDir)
  }
  return result
}
