package ai.localrouter.app

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import android.os.Process
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import java.io.File
import kotlin.concurrent.thread

/**
 * Runs the built-in server, in a process of its own (`:server`). The app
 * controls it through its control API; see `src-tauri/src/backend/phone.rs`.
 */
class ServerService : Service() {
  companion object {
    private const val ACTION_STOP = "ai.localrouter.app.STOP_SERVER"
    private const val CHANNEL = "server"
    private const val NOTIFICATION = 1

    private var worker: Thread? = null
    private var stopping = false
    /** Asked to start again before the previous server had stopped. */
    private var again = false

    /** Exists after the user stopped the server. A file, because two processes use it. */
    private fun stoppedByUser(context: Context) = File(context.noBackupFilesDir, "server-stopped")

    fun start(context: Context) {
      stoppedByUser(context).delete()
      context.startForegroundService(Intent(context, ServerService::class.java))
    }

    /** Starts the server unless the user stopped it. */
    fun resume(context: Context) {
      if (!stoppedByUser(context).exists()) start(context)
    }

    /** Runs the server until [requestStop], or returns when it cannot start. */
    @JvmStatic private external fun serve()

    @JvmStatic private external fun requestStop()
  }

  override fun onBind(intent: Intent?): IBinder? = null

  override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
    if (intent?.action == ACTION_STOP) {
      stoppedByUser(this).createNewFile()
      stopSelf()
      return START_NOT_STICKY
    }
    val type =
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE)
        ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
      else 0
    ServiceCompat.startForeground(this, NOTIFICATION, notification(), type)
    synchronized(Companion) {
      if (worker == null) worker = thread(name = "server") { run() } else if (stopping) again = true
    }
    // The system starts it again if it had to end the process.
    return START_STICKY
  }

  private fun run() {
    Environment.prepare(this)
    System.loadLibrary("localrouter_mobile_lib")
    serve()
    synchronized(Companion) { if (!again) stopSelf() }
    // The server leaves nothing behind that the next one could trip over. If
    // it was started again, the system does so in a new process.
    Process.killProcess(Process.myPid())
  }

  override fun onDestroy() {
    synchronized(Companion) {
      if (worker == null || stopping) return
      stopping = true
    }
    // The main thread must not wait.
    thread { requestStop() }
  }

  private fun notification(): Notification {
    val channel =
      NotificationChannel(CHANNEL, getString(R.string.server_channel), NotificationManager.IMPORTANCE_LOW)
    channel.setShowBadge(false)
    getSystemService(NotificationManager::class.java).createNotificationChannel(channel)
    val open =
      PendingIntent.getActivity(
        this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE)
    val stop =
      PendingIntent.getService(
        this, 0, Intent(this, ServerService::class.java).setAction(ACTION_STOP),
        PendingIntent.FLAG_IMMUTABLE)
    return NotificationCompat.Builder(this, CHANNEL)
      .setSmallIcon(R.drawable.ic_server)
      .setContentTitle(getString(R.string.server_running))
      .setContentText(getString(R.string.server_running_detail))
      .setContentIntent(open)
      .addAction(0, getString(R.string.server_stop), stop)
      .setOngoing(true)
      .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
      .build()
  }
}
