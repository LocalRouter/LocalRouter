import { invoke } from '@tauri-apps/api/core'
import { listenSafe } from '@/hooks/useTauriListener'

/**
 * Follow the health of providers and MCP servers. After events were missed the
 * event comes without the state, which is then asked for.
 */
export function listenHealth<T>(handler: (state: T) => void): { cleanup: () => void } {
  let cancelled = false
  const listener = listenSafe<T | null>('health-status-changed', ({ payload }) => {
    if (payload) return handler(payload)
    invoke<T>('get_health_cache')
      .then((state) => {
        if (!cancelled && state) handler(state)
      })
      .catch((error) => console.error('Failed to load health state:', error))
  })
  return {
    cleanup: () => {
      cancelled = true
      listener.cleanup()
    },
  }
}
