import { invoke } from '@tauri-apps/api/core'
import type { DownloadEvent, Update } from '@tauri-apps/plugin-updater'

/**
 * Downloads and installs an update. The background service runs the same
 * program, which has to be free before an installer can replace it.
 */
export async function installUpdate(update: Update, onEvent?: (event: DownloadEvent) => void): Promise<void> {
  await update.download(onEvent)
  try {
    await invoke('prepare_update')
    await update.install()
  } catch (error) {
    await invoke('resume_after_failed_update').catch(console.error)
    throw error
  }
}
