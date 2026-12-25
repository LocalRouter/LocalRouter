package ai.localrouter.app

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

/** Brings back what was on before the phone restarted or the app was updated. */
class StartReceiver : BroadcastReceiver() {
  override fun onReceive(context: Context, intent: Intent) {
    if (intent.action !in setOf(Intent.ACTION_BOOT_COMPLETED, Intent.ACTION_MY_PACKAGE_REPLACED)) return
    Servers.migrate(context)
    if (!Servers.isOff(context, Servers.BUILTIN)) ServerService.start(context)
    // It ends by itself if there is nothing to watch.
    WatchService.refresh(context)
  }
}
