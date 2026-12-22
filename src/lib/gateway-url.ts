import { invoke } from '@tauri-apps/api/core'
import type { ServerConfigInfo } from '../types/tauri-commands'

/**
 * Where this window reaches the server's gateway, without a trailing slash.
 * For a server elsewhere, the app passes requests on to it.
 */
export async function reachableGatewayUrl(config: Pick<ServerConfigInfo, 'port' | 'actual_port'>): Promise<string> {
  const relayed = await invoke<string | null>('get_gateway_base_url')
  return relayed ?? `http://localhost:${config.actual_port ?? config.port}`
}
