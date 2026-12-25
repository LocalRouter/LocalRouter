package ai.localrouter.app

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network

/**
 * Follows the network the phone uses. `used` gets whether it is another one
 * than before: connections through that one are dead, although nothing says so.
 */
class DefaultNetwork(private val used: (changed: Boolean) -> Unit) :
  ConnectivityManager.NetworkCallback() {
  private var current: Network? = null

  override fun onAvailable(network: Network) {
    val changed = current != null && current != network
    current = network
    used(changed)
  }

  fun follow(context: Context) = manager(context).registerDefaultNetworkCallback(this)

  fun leave(context: Context) = manager(context).unregisterNetworkCallback(this)

  private fun manager(context: Context) = context.getSystemService(ConnectivityManager::class.java)
}
