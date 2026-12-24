package com.parth.audionode

import android.Manifest
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.media.AudioManager
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Bundle
import androidx.activity.result.ActivityResultLauncher
import androidx.activity.result.contract.ActivityResultContracts
import java.lang.ref.WeakReference

class MainActivity : TauriActivity() {

    companion object {
        private const val REQ_POST_NOTIFICATIONS = 1001
        private const val REQ_RECORD_AUDIO = 1002

        @Volatile
        private var currentActivity: WeakReference<MainActivity>? = null

        init {
            // Must load BEFORE Rust.kt's static initializer runs so libc++_shared is
            // already in global process memory before libaudio_node_mobile_lib.so loads.
            System.loadLibrary("c++_shared")
        }

        @JvmStatic
        fun requestHubCapture(mode: String) {
            val act = currentActivity?.get()
            if (act == null) {
                try {
                    nativeOnCaptureConsentResult(false, mode, "MainActivity is not active.")
                } catch (_: UnsatisfiedLinkError) {
                }
                return
            }
            act.runOnUiThread {
                act.beginHubCaptureRequest(mode)
            }
        }

        @JvmStatic
        private external fun nativeOnCaptureConsentResult(
            granted: Boolean,
            mode: String,
            error: String?
        )
    }

    private lateinit var mediaProjectionLauncher: ActivityResultLauncher<Intent>
    private var pendingCaptureMode: String? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        currentActivity = WeakReference(this)
        volumeControlStream = AudioManager.STREAM_MUSIC

        mediaProjectionLauncher = registerForActivityResult(
            ActivityResultContracts.StartActivityForResult()
        ) { result ->
            val data = result.data
            if (result.resultCode == Activity.RESULT_OK && data != null) {
                SyncForegroundService.startMediaProjectionCapture(
                    applicationContext,
                    result.resultCode,
                    data
                )
                notifyConsent(true, SyncForegroundService.MODE_HUB_PLAYBACK, null)
            } else {
                notifyConsent(
                    false,
                    SyncForegroundService.MODE_HUB_PLAYBACK,
                    "Internal audio capture permission was cancelled."
                )
            }
        }

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            if (checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS)
                != PackageManager.PERMISSION_GRANTED
            ) {
                requestPermissions(
                    arrayOf(Manifest.permission.POST_NOTIFICATIONS),
                    REQ_POST_NOTIFICATIONS
                )
            }
        }
    }

    override fun onDestroy() {
        if (currentActivity?.get() === this) {
            currentActivity = null
        }
        super.onDestroy()
    }

    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<out String>,
        grantResults: IntArray
    ) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode == REQ_RECORD_AUDIO) {
            val mode = pendingCaptureMode ?: SyncForegroundService.MODE_HUB_MIC
            pendingCaptureMode = null
            val granted = grantResults.isNotEmpty() &&
                grantResults[0] == PackageManager.PERMISSION_GRANTED
            if (!granted) {
                notifyConsent(
                    false,
                    mode,
                    "Microphone permission (RECORD_AUDIO) is required to capture audio."
                )
                return
            }
            proceedAfterRecordAudioGranted(mode)
        }
    }

    private fun beginHubCaptureRequest(mode: String) {
        if (mode == SyncForegroundService.MODE_HUB_PLAYBACK &&
            Build.VERSION.SDK_INT < Build.VERSION_CODES.Q
        ) {
            notifyConsent(
                false,
                mode,
                "Internal playback capture requires Android 10 (API 29) or newer. Switch to Microphone mode."
            )
            return
        }

        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO)
            != PackageManager.PERMISSION_GRANTED
        ) {
            pendingCaptureMode = mode
            requestPermissions(arrayOf(Manifest.permission.RECORD_AUDIO), REQ_RECORD_AUDIO)
            return
        }

        proceedAfterRecordAudioGranted(mode)
    }

    private fun proceedAfterRecordAudioGranted(mode: String) {
        if (mode == SyncForegroundService.MODE_HUB_PLAYBACK) {
            val mgr = getSystemService(Context.MEDIA_PROJECTION_SERVICE) as? MediaProjectionManager
            if (mgr == null) {
                notifyConsent(false, mode, "MediaProjectionManager unavailable on this device.")
                return
            }
            mediaProjectionLauncher.launch(mgr.createScreenCaptureIntent())
        } else {
            SyncForegroundService.startMode(applicationContext, SyncForegroundService.MODE_HUB_MIC)
            notifyConsent(true, SyncForegroundService.MODE_HUB_MIC, null)
        }
    }

    private fun notifyConsent(granted: Boolean, mode: String, error: String?) {
        try {
            nativeOnCaptureConsentResult(granted, mode, error)
        } catch (_: UnsatisfiedLinkError) {
        }
    }
}
