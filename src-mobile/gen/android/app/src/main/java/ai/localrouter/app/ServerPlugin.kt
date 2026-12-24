package ai.localrouter.app

import android.app.Activity
import app.tauri.annotation.Command
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.Plugin

/** Lets the Rust code start and stop [ServerService]; see `src-tauri/src/mobile.rs`. */
@TauriPlugin
class ServerPlugin(private val activity: Activity) : Plugin(activity) {
  @Command
  fun start(invoke: Invoke) = answer(invoke) { ServerService.start(activity) }

  @Command
  fun stop(invoke: Invoke) = answer(invoke) { ServerService.stop(activity) }

  private fun answer(invoke: Invoke, action: () -> Unit) {
    try {
      action()
      invoke.resolve()
    } catch (e: Exception) {
      invoke.reject("The server on this phone cannot be controlled: ${e.message}")
    }
  }
}
