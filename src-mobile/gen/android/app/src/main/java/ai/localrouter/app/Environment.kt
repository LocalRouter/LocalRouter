package ai.localrouter.app

import android.content.Context
import android.os.Build
import android.provider.Settings
import android.system.Os
import android.util.Base64
import java.io.File
import java.security.KeyStore

/** What the Rust code of all processes expects of a system. Set before it is loaded. */
object Environment {
  fun prepare(context: Context) {
    Servers.migrate(context)
    // Its settings are in a folder of the user's home.
    Os.setenv("HOME", context.filesDir.path, true)
    Os.setenv("TMPDIR", context.cacheDir.path, true)
    Os.setenv("LOCALROUTER_DEVICE_NAME", deviceName(context), true)
    rootCertificates(context)?.let { Os.setenv("SSL_CERT_FILE", it.path, true) }
  }

  private fun deviceName(context: Context): String =
    Settings.Global.getString(context.contentResolver, Settings.Global.DEVICE_NAME)
      ?.takeIf { it.isNotBlank() } ?: Build.MODEL

  /** The certificates this phone trusts, in the format OpenSSL reads. */
  private fun rootCertificates(context: Context): File? = try {
    val store = KeyStore.getInstance("AndroidCAStore").apply { load(null) }
    val pem = StringBuilder()
    for (alias in store.aliases()) {
      val certificate = store.getCertificate(alias) ?: continue
      pem.append("-----BEGIN CERTIFICATE-----\n")
        .append(Base64.encodeToString(certificate.encoded, Base64.DEFAULT))
        .append("-----END CERTIFICATE-----\n")
    }
    val file = File(context.cacheDir, "roots.pem")
    // Several processes may do this at once, and read it meanwhile.
    val part = File.createTempFile("roots", null, context.cacheDir)
    part.writeText(pem.toString())
    if (part.renameTo(file)) file else part
  } catch (e: Exception) {
    android.util.Log.e("LocalRouter", "The phone's certificates cannot be read", e)
    null
  }
}
