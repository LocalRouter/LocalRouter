package ai.localrouter.app

import android.app.Activity
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.webkit.WebView
import androidx.appcompat.app.AppCompatActivity
import androidx.core.content.ContextCompat
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Channel
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin

@InvokeArg
class ListenArgs {
  lateinit var channel: Channel
}

/** Lets the Rust code of the app control the services; see `src-tauri/src/mobile.rs`. */
@TauriPlugin
class ServerPlugin(private val activity: Activity) : Plugin(activity) {
  private var channel: Channel? = null

  private val changed =
    object : BroadcastReceiver() {
      override fun onReceive(context: Context, intent: Intent) {
        channel?.send(JSObject().put("changed", true))
      }
    }

  private val network = DefaultNetwork { changed ->
    if (changed) channel?.send(JSObject().put("network", true))
  }

  override fun load(webView: WebView) {
    network.follow(activity)
    ContextCompat.registerReceiver(
      activity, changed, IntentFilter(Servers.ACTION_CHANGED), ContextCompat.RECEIVER_NOT_EXPORTED)
  }

  override fun onDestroy(activity: AppCompatActivity) {
    runCatching { activity.unregisterReceiver(changed) }
    runCatching { network.leave(activity) }
  }

  @Command
  fun start(invoke: Invoke) = answer(invoke) { ServerService.start(activity) }

  @Command
  fun stop(invoke: Invoke) = answer(invoke) { ServerService.stop(activity) }

  @Command
  fun watch(invoke: Invoke) = answer(invoke) { WatchService.refresh(activity) }

  /** Keeps the app running while the user signs in with the browser. */
  @Command
  fun hold(invoke: Invoke) = answer(invoke) { WatchService.holdApp(activity) }

  /** Answers with the notification the app was opened from, and sends later ones. */
  @Command
  fun listen(invoke: Invoke) {
    channel = invoke.parseArgs(ListenArgs::class.java).channel
    invoke.resolve(opened(activity.intent) ?: JSObject())
  }

  override fun onNewIntent(intent: Intent) {
    opened(intent)?.let { channel?.send(it) }
  }

  /** What the notification behind `intent` was about, once. */
  private fun opened(intent: Intent?): JSObject? {
    val server = intent?.getStringExtra(WatchService.EXTRA_SERVER) ?: return null
    // Not again when the system restores the app.
    intent.removeExtra(WatchService.EXTRA_SERVER)
    val about = JSObject().put("open", server)
    val request = intent.getStringExtra(WatchService.EXTRA_REQUEST)
    if (request != null) {
      val approval = JSObject()
      approval.put("kind", intent.getStringExtra(WatchService.EXTRA_KIND))
      approval.put("request_id", request)
      about.put("approval", approval)
    }
    return about
  }

  private fun answer(invoke: Invoke, action: () -> Unit) {
    try {
      action()
      invoke.resolve()
    } catch (e: Exception) {
      invoke.reject("The phone refused: ${e.message}")
    }
  }
}
