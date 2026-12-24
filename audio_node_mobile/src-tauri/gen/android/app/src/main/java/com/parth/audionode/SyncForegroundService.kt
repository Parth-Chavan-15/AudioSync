package com.parth.audionode

import android.annotation.SuppressLint
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.os.Build
import android.os.IBinder
import android.util.Log

/**
 * Keeps AudioSync networking and real-time audio playout/capture exempt from Android Doze /
 * Cached-App Freezer throttling when the screen turns off, manages AudioFocus +
 * ACTION_AUDIO_BECOMING_NOISY in NODE mode, and starts MediaProjection/Microphone capture
 * only after foreground promotion succeeds.
 */
class SyncForegroundService : Service() {

    companion object {
        private const val TAG = "AudioSyncFGS"
        private const val CHANNEL_ID = "audiosync_playback"
        private const val NOTIF_ID = 1001
        private const val EXTRA_MODE = "audiosync_mode"

        const val MODE_NODE = "NODE"
        const val MODE_HUB_PLAYBACK = "HUB_PLAYBACK"
        const val MODE_HUB_MIC = "HUB_MIC"

        @Volatile
        private var pendingResultCode: Int = 0
        @Volatile
        private var pendingProjectionData: Intent? = null

        @JvmStatic
        fun start(context: Context) {
            startMode(context, MODE_NODE)
        }

        @JvmStatic
        fun startMode(context: Context, mode: String) {
            try {
                val intent = Intent(context, SyncForegroundService::class.java).apply {
                    putExtra(EXTRA_MODE, mode)
                }
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    context.startForegroundService(intent)
                } else {
                    context.startService(intent)
                }
            } catch (e: Exception) {
                Log.w(TAG, "Failed to start SyncForegroundService ($mode)", e)
            }
        }

        @JvmStatic
        @Synchronized
        fun startMediaProjectionCapture(context: Context, resultCode: Int, data: Intent) {
            pendingResultCode = resultCode
            pendingProjectionData = data
            startMode(context, MODE_HUB_PLAYBACK)
        }

        @JvmStatic
        @Synchronized
        fun stop(context: Context) {
            pendingResultCode = 0
            pendingProjectionData = null
            AudioCaptureEngine.stop()
            try {
                context.stopService(Intent(context, SyncForegroundService::class.java))
            } catch (e: Exception) {
                Log.w(TAG, "Failed to stop SyncForegroundService", e)
            }
        }
    }

    private external fun nativeOnAudioFocusChange(focusChange: Int)
    private external fun nativeOnBecomingNoisy()

    private var audioManager: AudioManager? = null
    private var focusRequest: AudioFocusRequest? = null
    private var hasAudioFocus = false
    private var noisyReceiverRegistered = false

    private val focusChangeListener = AudioManager.OnAudioFocusChangeListener { focusChange ->
        try {
            nativeOnAudioFocusChange(focusChange)
        } catch (_: UnsatisfiedLinkError) {
        }
    }

    private val becomingNoisyReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            if (intent?.action == AudioManager.ACTION_AUDIO_BECOMING_NOISY) {
                try {
                    nativeOnBecomingNoisy()
                } catch (_: UnsatisfiedLinkError) {
                }
            }
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    @SuppressLint("UnspecifiedRegisterReceiverFlag")
    override fun onCreate() {
        super.onCreate()
        val filter = IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            registerReceiver(becomingNoisyReceiver, filter, Context.RECEIVER_NOT_EXPORTED)
        } else {
            registerReceiver(becomingNoisyReceiver, filter)
        }
        noisyReceiverRegistered = true
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val mode = intent?.getStringExtra(EXTRA_MODE) ?: MODE_NODE
        ensureNotificationChannel()

        if (mode == MODE_NODE) {
            AudioCaptureEngine.stop()
            ensureAudioFocus()
        } else {
            abandonAudioFocus()
        }

        val launchIntent = Intent(this, MainActivity::class.java).apply {
            addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP)
        }
        val piFlags = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        } else {
            PendingIntent.FLAG_UPDATE_CURRENT
        }
        val pendingIntent = PendingIntent.getActivity(this, 0, launchIntent, piFlags)

        val builder = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            Notification.Builder(this, CHANNEL_ID)
        } else {
            @Suppress("DEPRECATION")
            Notification.Builder(this)
        }

        val iconRes = resources.getIdentifier("ic_launcher", "mipmap", packageName)
            .takeIf { it != 0 }
            ?: applicationInfo.icon.takeIf { it != 0 }
            ?: android.R.drawable.ic_media_play

        val (title, body) = when (mode) {
            MODE_HUB_PLAYBACK -> "AudioSync Hub Broadcasting" to "Streaming device audio to synced speakers"
            MODE_HUB_MIC -> "AudioSync Mic Broadcasting" to "Streaming microphone audio to synced speakers"
            else -> "AudioSync Active" to "Synchronized wireless audio playback running"
        }

        val notification = builder
            .setSmallIcon(iconRes)
            .setContentTitle(title)
            .setContentText(body)
            .setOngoing(true)
            .setContentIntent(pendingIntent)
            .build()

        // Must enter foreground with MEDIA_PROJECTION / MICROPHONE type BEFORE creating MediaProjection or AudioRecord.
        when {
            mode == MODE_HUB_PLAYBACK && Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q -> {
                startForeground(NOTIF_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION)
            }
            mode == MODE_HUB_MIC && Build.VERSION.SDK_INT >= Build.VERSION_CODES.R -> {
                startForeground(NOTIF_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE)
            }
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q -> {
                startForeground(NOTIF_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK)
            }
            else -> {
                startForeground(NOTIF_ID, notification)
            }
        }

        if (mode == MODE_HUB_PLAYBACK) {
            val (rc, data) = synchronized(Companion) {
                val c = pendingResultCode
                val d = pendingProjectionData
                pendingResultCode = 0
                pendingProjectionData = null
                c to d
            }
            if (data != null) {
                val ok = AudioCaptureEngine.startPlaybackCapture(applicationContext, rc, data)
                if (!ok) {
                    stopSelf()
                }
            } else {
                Log.w(TAG, "HUB_PLAYBACK started without MediaProjection data")
                stopSelf()
            }
        } else if (mode == MODE_HUB_MIC) {
            val ok = AudioCaptureEngine.startMicCapture(applicationContext)
            if (!ok) {
                stopSelf()
            }
        }

        return START_NOT_STICKY
    }

    override fun onDestroy() {
        AudioCaptureEngine.stop()
        abandonAudioFocus()
        if (noisyReceiverRegistered) {
            try {
                unregisterReceiver(becomingNoisyReceiver)
            } catch (_: Exception) {
            }
            noisyReceiverRegistered = false
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
            stopForeground(STOP_FOREGROUND_REMOVE)
        } else {
            @Suppress("DEPRECATION")
            stopForeground(true)
        }
        super.onDestroy()
    }

    private fun ensureAudioFocus() {
        if (hasAudioFocus) return
        val am = audioManager ?: (getSystemService(Context.AUDIO_SERVICE) as? AudioManager)
        audioManager = am
        if (am == null) return

        val result = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val attrs = AudioAttributes.Builder()
                .setUsage(AudioAttributes.USAGE_MEDIA)
                .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                .build()
            val req = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                .setAudioAttributes(attrs)
                .setAcceptsDelayedFocusGain(true)
                .setOnAudioFocusChangeListener(focusChangeListener)
                .build()
            focusRequest = req
            am.requestAudioFocus(req)
        } else {
            @Suppress("DEPRECATION")
            am.requestAudioFocus(
                focusChangeListener,
                AudioManager.STREAM_MUSIC,
                AudioManager.AUDIOFOCUS_GAIN
            )
        }

        if (result == AudioManager.AUDIOFOCUS_REQUEST_GRANTED) {
            hasAudioFocus = true
        } else {
            hasAudioFocus = (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
                result == AudioManager.AUDIOFOCUS_REQUEST_DELAYED)
            try {
                nativeOnAudioFocusChange(AudioManager.AUDIOFOCUS_LOSS_TRANSIENT)
            } catch (_: UnsatisfiedLinkError) {
            }
        }
    }

    private fun abandonAudioFocus() {
        if (!hasAudioFocus) return
        val am = audioManager ?: return
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            focusRequest?.let { am.abandonAudioFocusRequest(it) }
        } else {
            @Suppress("DEPRECATION")
            am.abandonAudioFocus(focusChangeListener)
        }
        hasAudioFocus = false
    }

    private fun ensureNotificationChannel() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val nm = getSystemService(NotificationManager::class.java) ?: return
            val existing = nm.getNotificationChannel(CHANNEL_ID)
            if (existing == null) {
                val ch = NotificationChannel(
                    CHANNEL_ID,
                    "AudioSync Playback",
                    NotificationManager.IMPORTANCE_LOW
                ).apply {
                    description = "Keeps multi-device wireless audio synchronized with the screen off"
                    setSound(null, null)
                    enableVibration(false)
                }
                nm.createNotificationChannel(ch)
            }
        }
    }
}
