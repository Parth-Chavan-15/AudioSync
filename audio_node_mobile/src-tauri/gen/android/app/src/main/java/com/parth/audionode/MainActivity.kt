package com.parth.audionode

import android.content.Context
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Bundle
import android.os.PowerManager
import java.net.Inet4Address
import java.net.NetworkInterface

class MainActivity : TauriActivity() {

    private var wakeLock: PowerManager.WakeLock? = null
    private var wifiLock: WifiManager.WifiLock? = null
    private var multicastLock: WifiManager.MulticastLock? = null

    companion object {
        init {
            // Must load BEFORE Rust.kt's static initializer runs so libc++_shared is
            // already in global process memory before libaudio_node_mobile_lib.so loads.
            System.loadLibrary("c++_shared")
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
    }

    override fun onDestroy() {
        releaseSyncLocks()
        super.onDestroy()
    }

    @Synchronized
    fun acquireSyncLocks() {
        try {
            if (wakeLock == null) {
                val pm = applicationContext.getSystemService(Context.POWER_SERVICE) as? PowerManager
                wakeLock = pm?.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "AudioSync:SyncWakeLock")
                wakeLock?.setReferenceCounted(false)
            }
            if (wakeLock?.isHeld == false) {
                wakeLock?.acquire(4 * 60 * 60 * 1000L) // 4h bounded failsafe wake lock
            }
        } catch (_: Throwable) {
        }

        try {
            val wm = applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
            if (wm != null) {
                if (wifiLock == null) {
                    val mode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                        WifiManager.WIFI_MODE_FULL_LOW_LATENCY
                    } else {
                        @Suppress("DEPRECATION")
                        WifiManager.WIFI_MODE_FULL_HIGH_PERF
                    }
                    wifiLock = wm.createWifiLock(mode, "AudioSync:LowLatencyWifi")
                    wifiLock?.setReferenceCounted(false)
                }
                if (wifiLock?.isHeld == false) {
                    wifiLock?.acquire()
                }

                if (multicastLock == null) {
                    multicastLock = wm.createMulticastLock("AudioSync:MulticastDiscovery")
                    multicastLock?.setReferenceCounted(false)
                }
                if (multicastLock?.isHeld == false) {
                    multicastLock?.acquire()
                }
            }
        } catch (_: Throwable) {
        }
    }

    @Synchronized
    fun releaseSyncLocks() {
        try {
            if (multicastLock?.isHeld == true) {
                multicastLock?.release()
            }
        } catch (_: Throwable) {
        }
        try {
            if (wifiLock?.isHeld == true) {
                wifiLock?.release()
            }
        } catch (_: Throwable) {
        }
        try {
            if (wakeLock?.isHeld == true) {
                wakeLock?.release()
            }
        } catch (_: Throwable) {
        }
    }

    /**
     * Enumerates active non-cellular IPv4 LAN/Hotspot/USB-tether discovery targets:
     * subnet broadcast addresses plus common hotspot/USB gateway `.1` fallbacks.
     */
    fun getLanBroadcastTargets(): Array<String> {
        val targets = linkedSetOf<String>()
        try {
            val ifaces = NetworkInterface.getNetworkInterfaces() ?: return emptyArray()
            while (ifaces.hasMoreElements()) {
                val nif = ifaces.nextElement()
                if (!nif.isUp || nif.isLoopback || nif.isPointToPoint) continue
                val name = (nif.name ?: "").lowercase()
                // Skip cellular carrier data interfaces so discovery stays strictly on LAN/Wi-Fi/USB
                if (name.startsWith("rmnet") || name.startsWith("ccmni") || name.startsWith("pdp")) {
                    continue
                }
                for (ifAddr in nif.interfaceAddresses) {
                    val addr = ifAddr.address as? Inet4Address ?: continue
                    if (addr.isLoopbackAddress || addr.isLinkLocalAddress) continue

                    ifAddr.broadcast?.hostAddress?.let { bcast ->
                        targets.add("$bcast:8080")
                    }
                    val oct = addr.address
                    val a = oct[0].toInt() and 0xFF
                    val b = oct[1].toInt() and 0xFF
                    val c = oct[2].toInt() and 0xFF
                    targets.add("$a.$b.$c.255:8080")
                    // Probe hotspot/router gateway IP directly if OEM AP drops broadcast packets
                    targets.add("$a.$b.$c.1:8080")
                }
            }
        } catch (_: Throwable) {
        }
        return targets.toTypedArray()
    }
}
