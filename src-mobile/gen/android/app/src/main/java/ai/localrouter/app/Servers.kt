package ai.localrouter.app

import android.content.Context
import android.content.Intent
import java.io.File

/**
 * Which servers are off, shared by all three processes of the app: a file for
 * each, named after the server. `src-tauri/src/backend/store.rs` has the same.
 */
object Servers {
  const val BUILTIN = "builtin"
  /** Sent to the app when a server was turned off in a notification. */
  const val ACTION_CHANGED = "ai.localrouter.app.SERVERS_CHANGED"

  private fun mark(context: Context, id: String) = File(File(context.filesDir, "servers-off"), id)

  fun isOff(context: Context, id: String) = mark(context, id).exists()

  /** Turns the server off. The caller stops what belongs to it. */
  fun turnOff(context: Context, id: String) {
    mark(context, id).apply { parentFile?.mkdirs() }.createNewFile()
    context.sendBroadcast(Intent(ACTION_CHANGED).setPackage(context.packageName))
  }

  /** Before servers could be turned off, stopping the built-in one left another file. */
  fun migrate(context: Context) {
    val stopped = File(context.noBackupFilesDir, "server-stopped")
    if (!stopped.exists()) return
    mark(context, BUILTIN).apply { parentFile?.mkdirs() }.createNewFile()
    stopped.delete()
  }
}
