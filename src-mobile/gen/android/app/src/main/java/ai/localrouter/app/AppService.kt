package ai.localrouter.app

import android.app.Service
import android.content.Intent
import android.os.Binder
import android.os.IBinder

/** Does nothing. While [WatchService] is bound to it, the system lets the app run. */
class AppService : Service() {
  override fun onBind(intent: Intent?): IBinder = Binder()
}
