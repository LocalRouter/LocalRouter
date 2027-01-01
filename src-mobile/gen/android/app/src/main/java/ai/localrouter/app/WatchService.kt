package ai.localrouter.app

import android.app.ActivityManager
import android.app.ActivityManager.RunningAppProcessInfo
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.ServiceConnection
import android.content.pm.ServiceInfo
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Paint
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import androidx.annotation.Keep
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.os.postDelayed
import org.json.JSONArray
import org.json.JSONObject

/**
 * Shows what `src-tauri/src/watch.rs` says about the servers that are on: a
 * lasting notification with the state and usage of each, and one for each request that
 * waits for an approval. In a process of its own (`:watch`), which stays when
 * the app is closed.
 */
class WatchService : Service() {
  companion object {
    /** The server a notification is about, for [MainActivity]. */
    const val EXTRA_SERVER = "ai.localrouter.app.SERVER"
    const val EXTRA_KIND = "kind"
    const val EXTRA_REQUEST = "request"
    private const val EXTRA_ANSWER = "answer"
    private const val EXTRA_TAGS = "tag"
    private const val ACTION_ANSWER = "ai.localrouter.app.ANSWER"
    private const val ACTION_TURN_OFF = "ai.localrouter.app.TURN_OFF"
    private const val ACTION_HOLD_APP = "ai.localrouter.app.HOLD_APP"
    private const val ACTION_SWIPED = "ai.localrouter.app.SWIPED"

    private const val STATUS_CHANNEL = "status"
    private const val APPROVAL_CHANNEL = "approval-requests"
    private const val PROBLEM_CHANNEL = "problems"
    /** Until the state of a server is known. */
    private const val STARTING = 2
    private const val APPROVAL = 3
    private const val PROBLEM = 4
    /** After the phone is online again, for the servers to answer. */
    private const val SETTLE_MS = 30_000L
    /** A problem that returns sooner after it was solved makes no sound. */
    private const val QUIET_MS = 3_600_000L
    /** More swiped requests than this never wait at once. */
    private const val MAX_SWIPED = 100
    /** Long enough to ask the server for details and show them. */
    private const val AWAKE_MS = 20_000L
    /** As long as `SIGN_IN` in `backend/relay.rs`. */
    private const val HOLD_MS = 900_000L

    /** Watches the servers as they are saved now. The service ends if none is on. */
    fun refresh(context: Context) {
      context.startForegroundService(Intent(context, WatchService::class.java))
    }

    /**
     * Keeps the app itself running for a while when it is not on screen. The
     * system pauses such an app, and with it what waits for the browser to
     * return from a sign-in, unless a service like this one uses it.
     */
    fun holdApp(context: Context) {
      context.startForegroundService(Intent(context, WatchService::class.java).setAction(ACTION_HOLD_APP))
    }

    /** Prepares the other calls; watches nothing yet. */
    @JvmStatic private external fun watch()

    @JvmStatic private external fun reload()

    @JvmStatic private external fun retry(anew: Boolean)

    @JvmStatic private external fun answer(server: String, kind: String, request: String, action: String)

    private val main = Handler(Looper.getMainLooper())
    private var service: WatchService? = null
    private var loaded = false

    /** Called by the Rust code, on any thread, with a `Message` of `watch/cards.rs`. */
    @JvmStatic
    @Keep
    fun show(json: String) {
      val message = JSONObject(json)
      if (message.getString("type") == "busy") service?.stayAwake()
      else main.post { service?.receive(message) }
    }

    /** Also for the notification of [ServerService]. */
    fun createStatusChannel(context: Context): String {
      val channel =
        NotificationChannel(
          STATUS_CHANNEL, context.getString(R.string.status_channel), NotificationManager.IMPORTANCE_LOW)
      channel.setShowBadge(false)
      context.getSystemService(NotificationManager::class.java).createNotificationChannel(channel)
      return STATUS_CHANNEL
    }
  }

  private val notifications by lazy { getSystemService(NotificationManager::class.java) }
  private val awake by lazy {
    getSystemService(PowerManager::class.java)
      .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "LocalRouter:watch")
      .apply { setReferenceCounted(false) }
  }
  /** The state of each server, by its id. The first one belongs to the service. */
  private val states = LinkedHashMap<String, Notification>()
  /** The newest problems of each server, by its id. */
  private val problems = HashMap<String, JSONObject>()
  /**
   * Servers whose notification the user swiped away. It returns when the user
   * opens the app.
   */
  private val hidden = HashSet<String>()
  /**
   * Tags of the requests and problems the user swiped away. They go on without
   * a notification, also after a restart of this process.
   */
  private val swiped by lazy {
    LinkedHashSet(JSONArray(settings.getString("swiped", "[]")).strings())
  }
  /**
   * Tags of the problems the user was told of, and when each was solved, or 0
   * while it lasts. Also kept over a restart of this process.
   */
  private val told by lazy {
    val saved = JSONObject(settings.getString("told", "{}")!!)
    saved.keys().asSequence().associateWithTo(HashMap()) { saved.getLong(it) }
  }
  private val settings by lazy { getSharedPreferences("watch", MODE_PRIVATE) }
  /** Id of the notification that belongs to the service, or 0. */
  private var own = 0
  private val updates = Updates(main)
  /** How often the list of servers was asked for and has not come yet. */
  private var reloads = 0

  private var holding = false
  private val app =
    object : ServiceConnection {
      override fun onServiceConnected(name: ComponentName, binder: IBinder) = Unit

      override fun onServiceDisconnected(name: ComponentName) = Unit
    }
  private val letGo = Runnable {
    if (holding) unbindService(app)
    holding = false
  }

  private val network = DefaultNetwork { changed ->
    retry(changed)
    main.postDelayed(SETTLE_MS) { if (service === this) problems.values.toList().forEach(::showProblems) }
  }

  private val screenOn =
    object : BroadcastReceiver() {
      override fun onReceive(context: Context, intent: Intent) {
        retry(false)
      }
    }

  override fun onBind(intent: Intent?): IBinder? = null

  override fun onCreate() {
    super.onCreate()
    service = this
    createChannels()
    // Left by a process that was killed. What still applies comes back, but for
    // problems that takes a while.
    cancelAll(except = PROBLEM)
    // The system expects this soon.
    belong(STARTING, starting())
    if (!loaded) {
      loaded = true
      Environment.prepare(this)
      System.loadLibrary("localrouter_mobile_lib")
      watch()
    }
    reloadServers()
    network.follow(this)
    registerReceiver(screenOn, IntentFilter(Intent.ACTION_SCREEN_ON))
  }

  private fun cancelAll(except: Int? = null) {
    for (shown in notifications.activeNotifications) {
      if (shown.id != ServerService.NOTIFICATION && shown.id != except) {
        notifications.cancel(shown.tag, shown.id)
      }
    }
  }

  private fun reloadServers() {
    reloads++
    reload()
  }

  override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
    // The system expects it of a start. Later it would only bring back a
    // notification the user swiped away.
    if (own == 0) belong(STARTING, starting())
    val server = intent?.getStringExtra(EXTRA_SERVER)
    when (intent?.action) {
      ACTION_TURN_OFF ->
        if (server != null) {
          Servers.turnOff(this, server)
          if (server == Servers.BUILTIN) ServerService.stop(this)
          reloadServers()
        }
      ACTION_ANSWER ->
        if (server != null) {
          stayAwake()
          answer(
            server,
            intent.getStringExtra(EXTRA_KIND).orEmpty(),
            intent.getStringExtra(EXTRA_REQUEST).orEmpty(),
            intent.getStringExtra(EXTRA_ANSWER).orEmpty())
        }
      ACTION_HOLD_APP -> {
        if (!holding) {
          holding = true
          bindService(Intent(this, AppService::class.java), app, BIND_AUTO_CREATE)
        }
        main.removeCallbacks(letGo)
        main.postDelayed(letGo, HOLD_MS)
      }
      ACTION_SWIPED -> {
        val tags = intent.getStringArrayExtra(EXTRA_TAGS)
        if (tags != null) rememberSwiped { addAll(tags) } else if (server != null) hidden += server
      }
      else -> {
        for (id in hidden.toList()) {
          hidden -= id
          if (id in states) showState(id)
        }
        reloadServers()
      }
    }
    return START_STICKY
  }

  override fun onDestroy() {
    main.removeCallbacks(letGo)
    letGo.run()
    network.leave(this)
    unregisterReceiver(screenOn)
    updates.clear()
    cancelAll()
    service = null
    super.onDestroy()
  }

  private fun receive(message: JSONObject) {
    when (message.getString("type")) {
      "servers" -> keepOnly(message.getJSONArray("ids").strings())
      "server" -> showServer(message)
      "problems" -> {
        problems[message.getString("server")] = message
        showProblems(message)
      }
      "approval" -> showApproval(message)
      "approval_gone" -> {
        val tag = tagOf(message)
        updates.drop(tag)
        notifications.cancel(tag, APPROVAL)
        if (tag in swiped) rememberSwiped { remove(tag) }
      }
    }
  }

  private fun showApproval(card: JSONObject) {
    val tag = tagOf(card)
    val show = { notifications.notify(tag, APPROVAL, approval(card)) }
    // Only one that is shown already gets a note, about the user's answer.
    if (!card.isNull("note")) updates.post(tag, show) else if (tag !in swiped) show()
  }

  /** One notification for each server, until its problems are solved. */
  private fun showProblems(card: JSONObject) {
    val server = card.getString("server")
    val all = "$server/problem/"
    val tags = card.getJSONArray("keys").strings().map { all + it }
    val unknown = card.getJSONArray("unknown").strings().map { all + it }
    val solved = { tag: String ->
      card.getBoolean("complete") && tag.startsWith(all) && tag !in tags && tag !in unknown
    }
    if (swiped.any(solved)) rememberSwiped { removeAll(solved) }
    val over = told.filter { it.value == 0L && solved(it.key) }.keys.toList()
    if (over.isNotEmpty()) rememberTold { over.forEach { put(it, System.currentTimeMillis()) } }

    if (tags.any { it !in swiped }) {
      // Without a network it is the phone that is away.
      if (card.getBoolean("down") && !network.online) return
      updates.post(all) {
        var quiet = false
        rememberTold {
          quiet = keys.containsAll(tags)
          tags.forEach { put(it, 0) }
        }
        notifications.notify(server, PROBLEM, problem(card, tags, quiet))
      }
    } else if (over.isNotEmpty() || lasting(server).all { it in swiped }) {
      // Otherwise it still says what is not known to be solved.
      updates.drop(all)
      notifications.cancel(server, PROBLEM)
    }
  }

  /** The problems of a server the user was told of and that are not solved. */
  private fun lasting(server: String) =
    told.filter { it.key.startsWith("$server/problem/") && it.value == 0L }.keys

  /** What was solved a while ago is news when it returns. */
  private fun rememberTold(change: HashMap<String, Long>.() -> Unit) {
    val old = System.currentTimeMillis() - QUIET_MS
    told.values.removeAll { it != 0L && it < old }
    told.change()
    settings.edit().putString("told", JSONObject(told as Map<*, *>).toString()).apply()
  }

  private fun rememberSwiped(change: LinkedHashSet<String>.() -> Unit) {
    swiped.change()
    while (swiped.size > MAX_SWIPED) swiped.remove(swiped.first())
    settings.edit().putString("swiped", JSONArray(swiped).toString()).apply()
  }

  private fun stayAwake() = awake.acquire(AWAKE_MS)

  private fun keepOnly(ids: List<String>) {
    for (id in states.keys - ids.toSet()) {
      states.remove(id)
      hidden.remove(id)
      updates.drop(id)
      if (idOf(id) != own) notifications.cancel(idOf(id))
    }
    problems.keys.retainAll(ids.toSet())
    rememberTold { keys.removeAll { it.substringBefore("/problem/") !in ids } }
    for (shown in notifications.activeNotifications) {
      if (shown.id == PROBLEM && shown.tag !in ids) {
        updates.drop("${shown.tag}/problem/")
        notifications.cancel(shown.tag, PROBLEM)
      }
    }
    adopt()
    reloads--
    // Another list is on its way if the servers changed again.
    if (ids.isEmpty() && reloads == 0) {
      ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
      own = 0
      stopSelf()
    }
  }

  private fun showServer(card: JSONObject) {
    val id = card.getString("id")
    states[id] = state(card)
    adopt()
    showState(id)
  }

  private fun showState(id: String) {
    if (id in hidden) return
    updates.post(id) {
      val state = states.getValue(id)
      if (id in hidden) return@post
      if (idOf(id) == own) belong(own, state) else notifications.notify(idOf(id), state)
    }
  }

  /** Makes the first notification the service's own, if its own one is gone. */
  private fun adopt() {
    if (states.keys.any { idOf(it) == own }) return
    val first = states.entries.firstOrNull()
    if (first != null) belong(idOf(first.key), first.value)
    else if (own != STARTING) belong(STARTING, starting())
  }

  private fun belong(id: Int, notification: Notification) {
    val type =
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE)
        ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
      else 0
    ServiceCompat.startForeground(this, id, notification, type)
    own = id
  }

  private fun idOf(server: String): Int =
    if (server == Servers.BUILTIN) ServerService.NOTIFICATION
    else 1000 + (server.hashCode() and 0x3fffffff)

  private fun tagOf(message: JSONObject) =
    listOf("server", "kind", "request_id").joinToString("/") { message.getString(it) }

  private fun createChannels() {
    createStatusChannel(this)
    // Of earlier versions. The second did not vibrate, which cannot be changed later.
    for (old in listOf("server", "approvals")) {
      runCatching { notifications.deleteNotificationChannel(old) }
    }
    val approvals =
      NotificationChannel(
        APPROVAL_CHANNEL, getString(R.string.approval_channel), NotificationManager.IMPORTANCE_HIGH)
    approvals.enableVibration(true)
    notifications.createNotificationChannel(approvals)
    notifications.createNotificationChannel(
      NotificationChannel(
        PROBLEM_CHANNEL, getString(R.string.problem_channel), NotificationManager.IMPORTANCE_DEFAULT))
  }

  private fun starting(): Notification =
    NotificationCompat.Builder(this, STATUS_CHANNEL)
      .setSmallIcon(R.drawable.ic_server)
      .setContentTitle(getString(R.string.app_name))
      .setContentText(getString(R.string.status_connecting))
      .setOngoing(true)
      .build()

  private fun state(card: JSONObject): Notification {
    val server = card.getString("id")
    val text = card.getString("text")
    val brief = if (card.isNull("brief")) text else card.getString("brief")
    val lines = card.getJSONArray("lines").strings()
    val since = card.optLong("since")
    val look =
      when (card.getString("tone")) {
        "ok" -> Look(R.drawable.ic_server, 0xFF22C55E)
        "problem" -> Look(R.drawable.ic_problem, 0xFFF59E0B)
        "down" -> Look(R.drawable.ic_down, 0xFFEF4444)
        else -> Look(R.drawable.ic_server, 0xFF6B7280)
      }
    val builder =
      NotificationCompat.Builder(this, STATUS_CHANNEL)
        .setSmallIcon(look.icon)
        .setContentTitle(card.getString("name"))
        .setContentText(brief)
        .setStyle(NotificationCompat.BigTextStyle().bigText((listOf(text) + lines).joinToString("\n")))
        .setColor(look.color.toInt())
        .setContentIntent(open(server))
        .setDeleteIntent(send(ACTION_SWIPED, server))
        .addAction(0, getString(R.string.status_turn_off), send(ACTION_TURN_OFF, server))
        .setShowWhen(since > 0)
        .setOngoing(true)
        .setOnlyAlertOnce(true)
        .setCategory(NotificationCompat.CATEGORY_STATUS)
        .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
        // Each on its own instead of folded into one.
        .setGroup(server)
    if (since > 0) builder.setWhen(since)
    if (look.icon != R.drawable.ic_server) builder.setLargeIcon(picture(look))
    return builder.build()
  }

  private fun problem(card: JSONObject, tags: List<String>, quiet: Boolean): Notification {
    val server = card.getString("server")
    val text = card.getString("text")
    val lines = card.getJSONArray("lines").strings().ifEmpty { listOf(text) }
    val look =
      if (card.getBoolean("down")) Look(R.drawable.ic_down, 0xFFEF4444)
      else Look(R.drawable.ic_problem, 0xFFF59E0B)
    // Swiping it away also counts for those that are only unknown for now.
    val lasting = lasting(server)
    return NotificationCompat.Builder(this, PROBLEM_CHANNEL)
      .setSmallIcon(look.icon)
      .setLargeIcon(picture(look))
      .setColor(look.color.toInt())
      .setContentTitle(card.getString("title"))
      .setContentText(text)
      .setStyle(NotificationCompat.BigTextStyle().bigText(lines.joinToString("\n")))
      .setContentIntent(open(server))
      .setDeleteIntent(
        send(ACTION_SWIPED, server, "$server/problem") {
          putExtra(EXTRA_TAGS, lasting.toTypedArray())
        })
      .setSilent(quiet || isAppOnScreen())
      .setCategory(NotificationCompat.CATEGORY_ERROR)
      .setGroup("$server/problem")
      .build()
  }

  private fun approval(card: JSONObject): Notification {
    val server = card.getString("server")
    val request = tagOf(card)
    val text = card.getString("text")
    val note = if (card.isNull("note")) null else card.getString("note")
    val details = card.getString("details")
    val more = listOf(note, text, details).filter { !it.isNullOrBlank() }.joinToString("\n")
    val look = lookOf(if (card.isNull("topic")) null else card.getString("topic"))
    val dialog =
      open(server, request) {
        putExtra(EXTRA_KIND, card.getString("kind"))
        putExtra(EXTRA_REQUEST, card.getString("request_id"))
      }
    val builder =
      NotificationCompat.Builder(this, APPROVAL_CHANNEL)
        .setSmallIcon(look.icon)
        .setLargeIcon(picture(look))
        .setColor(look.color.toInt())
        .setContentTitle(card.getString("title"))
        .setContentText(note ?: text)
        .setSubText(card.getString("server_name"))
        .setStyle(NotificationCompat.BigTextStyle().bigText(more))
        .setContentIntent(dialog)
        .setDeleteIntent(send(ACTION_SWIPED, server, request) { putExtra(EXTRA_TAGS, arrayOf(request)) })
        .setOnlyAlertOnce(true)
        .setPriority(NotificationCompat.PRIORITY_HIGH)
        .setGroup(request)
        // What it is about does not concern whoever finds the phone.
        .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
        .setPublicVersion(
          NotificationCompat.Builder(this, APPROVAL_CHANNEL)
            .setSmallIcon(R.drawable.ic_server)
            .setContentTitle(card.getString("server_name"))
            .setContentText(getString(R.string.approval_hidden))
            .build())
        // The app asks as well.
        .setSilent(card.getBoolean("active") && isAppOnScreen())
    if (!card.isNull("seconds_left")) builder.setTimeoutAfter(card.getLong("seconds_left") * 1000)
    val actions = card.getJSONArray("actions")
    for (i in 0 until actions.length()) {
      val action = actions.getJSONObject(i)
      val answer = action.getString("id")
      val unlock = action.getBoolean("unlock")
      // Android before 12 ignores setAuthenticationRequired and would send the
      // answer from the lock screen. An activity it only opens once unlocked.
      val intent =
        if (unlock && Build.VERSION.SDK_INT < Build.VERSION_CODES.S) dialog
        else
          send(ACTION_ANSWER, server, "$request/$answer") {
            putExtra(EXTRA_KIND, card.getString("kind"))
            putExtra(EXTRA_REQUEST, card.getString("request_id"))
            putExtra(EXTRA_ANSWER, answer)
          }
      builder.addAction(
        NotificationCompat.Action.Builder(0, action.getString("label"), intent)
          .setAuthenticationRequired(unlock)
          .build())
    }
    return builder.build()
  }

  /**
   * The icon on a disc of its color. Phones may show the app's icon instead of
   * the small one, which then tells nothing apart.
   */
  private fun picture(look: Look): Bitmap {
    val size = resources.getDimensionPixelSize(android.R.dimen.notification_large_icon_width)
    val bitmap = Bitmap.createBitmap(size, size, Bitmap.Config.ARGB_8888)
    val canvas = Canvas(bitmap)
    val disc = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = look.color.toInt() }
    canvas.drawCircle(size / 2f, size / 2f, size / 2f, disc)
    getDrawable(look.icon)?.run {
      val edge = size / 4
      setBounds(edge, edge, size - edge, size - edge)
      draw(canvas)
    }
    return bitmap
  }

  private fun isAppOnScreen(): Boolean =
    getSystemService(ActivityManager::class.java).runningAppProcesses.orEmpty().any {
      it.processName == packageName && it.importance == RunningAppProcessInfo.IMPORTANCE_FOREGROUND
    }

  /** Opens the app on this server. */
  private fun open(
    server: String, about: String = server, extras: Intent.() -> Unit = {}
  ): PendingIntent {
    val intent =
      Intent(this, MainActivity::class.java)
        .setData(Uri.fromParts("localrouter", about, null))
        .putExtra(EXTRA_SERVER, server)
        .apply(extras)
    return PendingIntent.getActivity(this, 0, intent, FLAGS)
  }

  /** `about` tells apart what differs only in its extras. */
  private fun send(
    action: String, server: String, about: String = server, extras: Intent.() -> Unit = {}
  ): PendingIntent {
    val intent =
      Intent(this, WatchService::class.java)
        .setAction(action)
        .setData(Uri.fromParts("localrouter", about, null))
        .putExtra(EXTRA_SERVER, server)
        .apply(extras)
    return PendingIntent.getForegroundService(this, 0, intent, FLAGS)
  }

  private fun JSONArray.strings(): List<String> = List(length()) { getString(it) }
}

private class Look(val icon: Int, val color: Long)

/** As the dialogs of the app look: `FirewallApprovalCard.tsx` and the views of the last two. */
private fun lookOf(topic: String?): Look =
  when (topic) {
    "tool",
    "resource",
    "prompt" -> Look(R.drawable.ic_mcp, 0xFF3B82F6)
    "marketplace" -> Look(R.drawable.ic_store, 0xFFEC4899)
    "skill" -> Look(R.drawable.ic_skills, 0xFFA855F7)
    "model" -> Look(R.drawable.ic_providers, 0xFFF59E0B)
    "auto_router" -> Look(R.drawable.ic_bot, 0xFF10B981)
    "free_tier_fallback" -> Look(R.drawable.ic_coins, 0xFFF59E0B)
    "guardrail" -> Look(R.drawable.ic_shield, 0xFFEF4444)
    "password_unlock",
    "password_use",
    "password_write" -> Look(R.drawable.ic_vault, 0xFF6366F1)
    "secret_scan",
    "secret_notice" -> Look(R.drawable.ic_key, 0xFFF97316)
    "push_event",
    "webhook_url" -> Look(R.drawable.ic_push, 0xFF0EA5E9)
    "sampling" -> Look(R.drawable.ic_providers, 0xFF3B82F6)
    "elicitation" -> Look(R.drawable.ic_message, 0xFFA855F7)
    else -> Look(R.drawable.ic_server, 0xFF6B7280)
  }

/**
 * Changes notifications that are shown already. The system drops changes that
 * come faster than about five in a second, the last one too, so they take
 * turns, and only the newest of each notification counts.
 */
private class Updates(private val handler: Handler) {
  private val waiting = LinkedHashMap<String, () -> Unit>()
  private var pausing = false

  fun post(key: String, update: () -> Unit) {
    waiting[key] = update
    if (!pausing) next()
  }

  fun drop(key: String) {
    waiting.remove(key)
  }

  fun clear() = waiting.clear()

  private fun next() {
    val key = waiting.keys.firstOrNull()
    pausing = key != null
    if (key == null) return
    waiting.remove(key)?.invoke()
    handler.postDelayed(::next, 250)
  }
}

private const val FLAGS = PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
