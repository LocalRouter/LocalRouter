import { test, expect } from '@playwright/test'
import { sanitizeConfig } from '../../../src/utils/sanitize-config'

test('the configuration for a bug report holds no secrets', () => {
  const config = {
    server: { host: '127.0.0.1', port: 3625, enable_cors: true },
    providers: [
      { name: 'LM Studio', enabled: true, provider_config: { base_url: 'http://192.168.1.5:1234/v1', api_key: 'S3CR3T-a' } },
      { name: 'Gateway', provider_config: { base_url: 'https://user:S3CR3T-b@gateway.example/v1?key=S3CR3T-c#S3CR3T-d', custom_headers: '{"X-Key":"S3CR3T-e"}' } },
      { name: 'Old', headers: [['X-Key', 'S3CR3T-f']] },
    ],
    mcp_servers: [
      { name: 'GitHub', transport_config: { type: 'stdio', command: 'npx -y server --token S3CR3T-g', args: ['--key', 'S3CR3T-h'], env: { GITHUB_PERSONAL_ACCESS_TOKEN: 'S3CR3T-i', DB_PASSWORD: 'S3CR3T-j' } } },
      { name: 'Postgres', transport_config: { type: 'stdio', command: 'npx server-postgres postgresql://me:S3CR3T-k@db/app', env: {} } },
      { name: 'Prefixed', transport_config: { type: 'stdio', command: 'TOKEN=S3CR3T-l npx server' } },
      { name: 'Remote', transport_config: { type: 'http_sse', url: 'https://mcp.example/S3CR3T-m/sse?api_key=S3CR3T-n', headers: { Authorization: 'Bearer S3CR3T-o' } } },
    ],
    coding_agents: [{ agent_type: 'claude_code', env: { DATABASE_URL: 'S3CR3T-p' }, binary_path: '/usr/bin/claude' }],
    clients: [{
      name: 'Cursor',
      push_webhook_urls: ['https://hooks.slack.example/services/T0/S3CR3T-q'],
      secret_scanning: { action: 'ask', dismiss_salt: 'S3CR3T-r', dismissed_secrets: [] },
      session_cookie: 'S3CR3T-s',
      note: 'see https://me:S3CR3T-t@wiki.example/page for more',
    }],
    max_tokens: 4096,
  }
  const text = JSON.stringify(sanitizeConfig(config))
  expect(text).not.toContain('S3CR3T')

  // What helps to understand a problem stays.
  const clean = JSON.parse(text)
  expect(clean.server).toEqual(config.server)
  expect(clean.max_tokens).toBe(4096)
  expect(clean.providers[0].provider_config.base_url).toBe('http://192.168.1.5:1234/v1')
  expect(clean.providers[1].provider_config.base_url).toBe('https://gateway.example/v1?[REDACTED]')
  expect(clean.providers[2].headers).toEqual([['X-Key', '[REDACTED]']])
  expect(clean.mcp_servers[0].transport_config.command).toBe('npx [REDACTED]')
  expect(Object.keys(clean.mcp_servers[0].transport_config.env)).toEqual(['GITHUB_PERSONAL_ACCESS_TOKEN', 'DB_PASSWORD'])
  expect(clean.mcp_servers[3].transport_config.url).toBe('https://mcp.example/[REDACTED]')
  expect(clean.mcp_servers[3].transport_config.headers).toEqual({ Authorization: '[REDACTED]' })
  expect(clean.coding_agents[0].binary_path).toBe('/usr/bin/claude')
  expect(clean.clients[0].push_webhook_urls).toEqual(['https://hooks.slack.example/[REDACTED]'])
  expect(clean.clients[0].secret_scanning).toMatchObject({ action: 'ask', dismissed_secrets: [] })
})
