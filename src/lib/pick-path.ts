import { open } from '@tauri-apps/plugin-dialog'
import { serverConnection } from '@/hooks/useServerConnection'
import { phoneApp } from '@/lib/host'
import { PathPicker, type PickPathOptions } from '@/lib/path-picker'
import { isSameMachine } from '@/lib/server-connection'

export const pathPicker = new PathPicker({
  isSameMachine: async () => {
    await serverConnection.ready()
    // A phone's own picker gives no paths.
    return phoneApp() === null && isSameMachine(serverConnection.getSnapshot().status)
  },
  openNative: (options) => open(options),
})

/**
 * Lets the user pick a file or folder on the server's machine. Resolves like
 * `open` from @tauri-apps/plugin-dialog: null when cancelled, a list with
 * `multiple`, one path otherwise.
 */
export function pickPath(options: PickPathOptions & { multiple: true }): Promise<string[] | null>
export function pickPath(options?: PickPathOptions & { multiple?: false }): Promise<string | null>
export function pickPath(options: PickPathOptions = {}): Promise<string | string[] | null> {
  return pathPicker.pick(options)
}
