import type { McpServerListing } from '@/types/tauri-commands'
import { joinCommand } from './mcp-create-transport'

const LISTING_PREFIX = 'listing/'

/** The tab of the MCP page that opens its add dialog for a marketplace listing. */
export function addListingTab(listing: McpServerListing): string {
  return `add/${LISTING_PREFIX}${encodeURIComponent(JSON.stringify(listing))}`
}

/** What follows `add/` in a tab of the MCP page: a listing or the id of a template. */
export function parseAddRequest(request: string): { listing: McpServerListing } | { templateId: string } {
  if (!request.startsWith(LISTING_PREFIX)) return { templateId: request }
  return { listing: JSON.parse(decodeURIComponent(request.slice(LISTING_PREFIX.length))) as McpServerListing }
}

/** How the add dialog is filled in for a listing. */
export function listingTransport(
  listing: McpServerListing,
  serverOnPhone: boolean,
): { transport: 'Stdio' | 'Sse'; command: string; url: string } | null {
  const remote = listing.remotes[0]
  if (listing.available_transports.includes('stdio') && !(serverOnPhone && remote)) {
    const pkg = listing.packages[0]
    const command = pkg?.runtime === 'node' || pkg?.registry === 'npm' ? joinCommand(['npx', '-y', pkg.name])
      : pkg?.runtime === 'python' || pkg?.registry === 'pypi' ? joinCommand(['uvx', pkg.name])
      : ''
    return { transport: 'Stdio', command, url: '' }
  }
  return remote ? { transport: 'Sse', command: '', url: remote.url } : null
}
