package ai.localrouter.app

import android.Manifest
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.view.View
import android.webkit.WebView
import androidx.activity.addCallback
import androidx.activity.enableEdgeToEdge
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat

class MainActivity : TauriActivity() {
  override fun onCreate(savedInstanceState: Bundle?) {
    Environment.prepare(this)
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)
    keepClearOfSystemBars()
    askForNotifications()
  }

  /** The page gets the area between the status bar and the keyboard or navigation bar. */
  private fun keepClearOfSystemBars() {
    val content = findViewById<View>(android.R.id.content)
    ViewCompat.setOnApplyWindowInsetsListener(content) { view, insets ->
      val bars = insets.getInsets(
        WindowInsetsCompat.Type.systemBars() or
          WindowInsetsCompat.Type.displayCutout() or
          WindowInsetsCompat.Type.ime())
      view.setPadding(bars.left, bars.top, bars.right, bars.bottom)
      WindowInsetsCompat.CONSUMED
    }
  }

  /** The page decides what the back button does. The app stays open when it has nothing to go back to. */
  override fun onWebViewCreate(webView: WebView) {
    onBackPressedDispatcher.addCallback(this) {
      // src/lib/back.ts
      webView.evaluateJavascript("window.__LOCALROUTER_BACK__?.() ?? false") { handled ->
        if (handled != "true") moveTaskToBack(true)
      }
    }
  }

  /** For the server's notification with its Stop button, and approvals. */
  private fun askForNotifications() {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return
    val permission = Manifest.permission.POST_NOTIFICATIONS
    if (checkSelfPermission(permission) != PackageManager.PERMISSION_GRANTED) {
      requestPermissions(arrayOf(permission), 0)
    }
  }
}
