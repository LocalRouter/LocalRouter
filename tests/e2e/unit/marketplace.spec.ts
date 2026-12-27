import { expect, test } from '@playwright/test'
import { componentRenderer } from './render-component'
import { nextHistory } from '../../../src/lib/back'
import type { McpServerListing } from '../../../src/types/tauri-commands'
import { addListingTab, listingTransport, parseAddRequest } from '../../../src/utils/mcp-add-request'

const listing: McpServerListing = {
  name: 'io.github.example/files 100%?', description: 'Files', source_id: 'mcp-registry',
  packages: [{ registry: 'npm', name: '@example/files', args: [], env: {} }],
  remotes: [{ transport: 'streamable-http', url: 'https://files.example/mcp' }],
  available_transports: ['stdio', 'streamable-http'],
}

test('adding a marketplace server hands its listing to the MCP page', () => {
  const tab = addListingTab(listing)
  expect(tab.startsWith('add/')).toBe(true)
  expect(parseAddRequest(tab.slice('add/'.length))).toEqual({ listing })
  expect(parseAddRequest('filesystem')).toEqual({ templateId: 'filesystem' })
})

test('the add dialog is filled in from the listing', () => {
  expect(listingTransport(listing, false)).toEqual({ transport: 'Stdio', command: 'npx -y @example/files', url: '' })
  expect(listingTransport(listing, true)).toEqual({ transport: 'Sse', command: '', url: 'https://files.example/mcp' })
  expect(listingTransport({ ...listing, packages: [{ registry: 'pypi', name: 'files --index evil', args: [], env: {} }] }, false)?.command)
    .toBe("uvx 'files --index evil'")
  expect(listingTransport({ ...listing, packages: [{ registry: 'oci', name: 'files', args: [], env: {} }] }, false)?.command).toBe('')
  expect(listingTransport({ ...listing, packages: [], remotes: [], available_transports: [] }, false)).toBeNull()
})

test('going back does not open an add dialog again', () => {
  const marketplace = { view: 'marketplace', subTab: null }
  const adding = { view: 'mcp-servers', subTab: addListingTab(listing) }
  const page = { view: 'mcp-servers', subTab: null }
  const history = nextHistory(nextHistory([], marketplace, adding), adding, page)
  expect(history).toEqual([marketplace])
  // From the page itself, as the command palette does.
  expect(nextHistory(nextHistory([marketplace], page, adding), adding, page)).toEqual([marketplace])
  // A page that stays at its add dialog is left like any other.
  expect(nextHistory([], { view: 'resources', subTab: 'providers/add/openai' }, marketplace))
    .toEqual([{ view: 'resources', subTab: 'providers' }])
})

test('a skill lists its files, and a preview says what it does not show', async () => {
  const list = await componentRenderer('src/views/marketplace/skill-file-list', 'SkillFileList')
  const html = list({ skill: { name: 'example', skill_md_url: 'https://raw.example/SKILL.md', files: [{ path: 'scripts/run.sh', url: 'https://raw.example/run' }] } })
  expect(html).toContain('SKILL.md')
  expect(html).toContain('scripts/run.sh')
  expect(html).not.toContain('disabled')

  const content = await componentRenderer('src/views/marketplace/skill-file-list', 'SkillFileContent')
  expect(content({ file: { content: 'echo hi', truncated: false } })).toMatch(/echo hi(?!.*only its start)/)
  expect(content({ file: { content: 'echo hi', truncated: true } })).toContain('only its start is shown')
  expect(content({ file: { error: "'tool.bin' is not a text file" } })).toMatch(/role="alert".*is not a text file/)
})
