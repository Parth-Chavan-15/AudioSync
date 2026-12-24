package com.parth.audionode

import android.annotation.SuppressLint
import android.content.Context
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioPlaybackCaptureConfiguration
import android.media.AudioRecord
import android.media.MediaRecorder
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.Process
import android.os.SystemClock
import android.util.Log
import androidx.annotation.RequiresApi
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.math.abs
import kotlin.math.max

/**
 * Captures 48 kHz device audio (via Android 10+ AudioPlaybackCaptureConfiguration) or
 * microphone audio (API 24+ AudioRecord fallback), streams normalized float PCM slices
 * to Rust via JNI, and monitors for silent DRM-blocked playback streams.
 */
object AudioCaptureEngine {

    private const val TAG = "AudioCaptureEngine"
    private const val SAMPLE_RATE = 48000
    private const val CHUNK_FRAMES = 320
    private const val DRM_SILENCE_MS = 3000L

    private val running = AtomicBoolean(false)
    @Volatile
    private var captureThread: Thread? = null
    @Volatile
    private var activeProjection: MediaProjection? = null
    @Volatile
    private var projectionCallback: MediaProjection.Callback? = null

    @JvmStatic
    private external fun nativeOnCapturedPcm(
        samples: FloatArray,
        count: Int,
        sampleRate: Int,
        channels: Int
    )

    @JvmStatic
    private external fun nativeOnDrmSilenceDetected(active: Boolean)

    @JvmStatic
    private external fun nativeOnCaptureError(message: String)

    @JvmStatic
    fun isRunning(): Boolean = running.get()

    @JvmStatic
    @Synchronized
    fun startPlaybackCapture(
        context: Context,
        resultCode: Int,
        projectionData: android.content.Intent
    ): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) {
            emitError("Internal audio capture requires Android 10 (API 29) or newer.")
            return false
        }
        stop()

        val mgr = context.getSystemService(Context.MEDIA_PROJECTION_SERVICE) as? MediaProjectionManager
        if (mgr == null) {
            emitError("MediaProjectionManager unavailable on this device.")
            return false
        }

        val projection = try {
            mgr.getMediaProjection(resultCode, projectionData)
        } catch (e: Exception) {
            Log.e(TAG, "getMediaProjection failed", e)
            emitError("Failed to start screen/audio projection: ${e.message}")
            return false
        }

        if (projection == null) {
            emitError("MediaProjection permission token was null.")
            return false
        }

        val cb = object : MediaProjection.Callback() {
            override fun onStop() {
                Log.i(TAG, "MediaProjection stopped by system")
                if (running.get()) {
                    stop()
                    emitError("Device audio sharing stopped by system.")
                    SyncForegroundService.stop(context.applicationContext)
                }
            }
        }
        projection.registerCallback(cb, Handler(Looper.getMainLooper()))
        activeProjection = projection
        projectionCallback = cb

        val opened = openPlaybackRecord(projection)
        if (opened == null) {
            cleanupProjection()
            emitError("Failed to initialize 48 kHz AudioPlaybackCapture.")
            return false
        }

        val (record, encoding, channels) = opened
        launchCaptureLoop(
            appContext = context.applicationContext,
            record = record,
            encoding = encoding,
            channels = channels,
            isPlaybackCapture = true
        )
        return true
    }

    @JvmStatic
    @Synchronized
    fun startMicCapture(context: Context): Boolean {
        stop()

        val opened = openMicRecord()
        if (opened == null) {
            emitError("Failed to initialize microphone AudioRecord.")
            return false
        }

        val (record, encoding, channels) = opened
        launchCaptureLoop(
            appContext = context.applicationContext,
            record = record,
            encoding = encoding,
            channels = channels,
            isPlaybackCapture = false
        )
        return true
    }

    @JvmStatic
    @Synchronized
    fun stop() {
        running.set(false)
        val t = captureThread
        captureThread = null
        if (t != null && t !== Thread.currentThread()) {
            try {
                t.join(600)
            } catch (_: InterruptedException) {
            }
        }
        cleanupProjection()
        try {
            nativeOnDrmSilenceDetected(false)
        } catch (_: UnsatisfiedLinkError) {
        }
    }

    @SuppressLint("MissingPermission")
    @RequiresApi(Build.VERSION_CODES.Q)
    private fun openPlaybackRecord(projection: MediaProjection): Triple<AudioRecord, Int, Int>? {
        val config = AudioPlaybackCaptureConfiguration.Builder(projection)
            .addMatchingUsage(AudioAttributes.USAGE_MEDIA)
            .addMatchingUsage(AudioAttributes.USAGE_GAME)
            .addMatchingUsage(AudioAttributes.USAGE_UNKNOWN)
            .excludeUid(Process.myUid())
            .build()

        for (encoding in intArrayOf(AudioFormat.ENCODING_PCM_FLOAT, AudioFormat.ENCODING_PCM_16BIT)) {
            val minBytes = AudioRecord.getMinBufferSize(
                SAMPLE_RATE,
                AudioFormat.CHANNEL_IN_STEREO,
                encoding
            )
            if (minBytes <= 0) continue
            val bytesPerSample = if (encoding == AudioFormat.ENCODING_PCM_FLOAT) 4 else 2
            val bufBytes = max(minBytes * 2, CHUNK_FRAMES * 2 * bytesPerSample * 4)

            val record = try {
                AudioRecord.Builder()
                    .setAudioFormat(
                        AudioFormat.Builder()
                            .setEncoding(encoding)
                            .setSampleRate(SAMPLE_RATE)
                            .setChannelMask(AudioFormat.CHANNEL_IN_STEREO)
                            .build()
                    )
                    .setBufferSizeInBytes(bufBytes)
                    .setAudioPlaybackCaptureConfig(config)
                    .build()
            } catch (e: Exception) {
                Log.w(TAG, "AudioRecord.Builder playback failed for encoding=$encoding", e)
                null
            }

            if (record != null && record.state == AudioRecord.STATE_INITIALIZED) {
                return Triple(record, encoding, 2)
            }
            record?.release()
        }
        return null
    }

    @SuppressLint("MissingPermission")
    private fun openMicRecord(): Triple<AudioRecord, Int, Int>? {
        val sources = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
            intArrayOf(MediaRecorder.AudioSource.UNPROCESSED, MediaRecorder.AudioSource.MIC)
        } else {
            intArrayOf(MediaRecorder.AudioSource.MIC)
        }

        for (source in sources) {
            for (chConfig in intArrayOf(AudioFormat.CHANNEL_IN_STEREO, AudioFormat.CHANNEL_IN_MONO)) {
                val channels = if (chConfig == AudioFormat.CHANNEL_IN_STEREO) 2 else 1
                for (encoding in intArrayOf(AudioFormat.ENCODING_PCM_FLOAT, AudioFormat.ENCODING_PCM_16BIT)) {
                    val minBytes = AudioRecord.getMinBufferSize(SAMPLE_RATE, chConfig, encoding)
                    if (minBytes <= 0) continue
                    val bytesPerSample = if (encoding == AudioFormat.ENCODING_PCM_FLOAT) 4 else 2
                    val bufBytes = max(minBytes * 2, CHUNK_FRAMES * channels * bytesPerSample * 4)

                    val record = try {
                        AudioRecord.Builder()
                            .setAudioSource(source)
                            .setAudioFormat(
                                AudioFormat.Builder()
                                    .setEncoding(encoding)
                                    .setSampleRate(SAMPLE_RATE)
                                    .setChannelMask(chConfig)
                                    .build()
                            )
                            .setBufferSizeInBytes(bufBytes)
                            .build()
                    } catch (e: Exception) {
                        Log.w(TAG, "Mic AudioRecord failed src=$source ch=$channels enc=$encoding", e)
                        null
                    }

                    if (record != null && record.state == AudioRecord.STATE_INITIALIZED) {
                        return Triple(record, encoding, channels)
                    }
                    record?.release()
                }
            }
        }
        return null
    }

    private fun launchCaptureLoop(
        appContext: Context,
        record: AudioRecord,
        encoding: Int,
        channels: Int,
        isPlaybackCapture: Boolean
    ) {
        running.set(true)
        val thread = Thread({
            Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
            val sampleCount = CHUNK_FRAMES * channels
            val floatBuf = FloatArray(sampleCount)
            val shortBuf = if (encoding == AudioFormat.ENCODING_PCM_16BIT) ShortArray(sampleCount) else null
            val audioManager = appContext.getSystemService(Context.AUDIO_SERVICE) as? AudioManager

            var lastDrmCheckMs = SystemClock.elapsedRealtime()
            var silentMusicStartMs = 0L
            var drmWarningActive = false
            var windowMaxAbs = 0f

            try {
                record.startRecording()
                while (running.get()) {
                    val readCount = if (encoding == AudioFormat.ENCODING_PCM_FLOAT) {
                        record.read(floatBuf, 0, sampleCount, AudioRecord.READ_BLOCKING)
                    } else {
                        val sb = shortBuf!!
                        val n = record.read(sb, 0, sampleCount)
                        if (n > 0) {
                            for (i in 0 until n) {
                                floatBuf[i] = sb[i] / 32768.0f
                            }
                        }
                        n
                    }

                    if (readCount <= 0) {
                        if (readCount < 0 && running.get()) {
                            Log.w(TAG, "AudioRecord.read error: $readCount")
                            Thread.sleep(10)
                        }
                        continue
                    }

                    if (isPlaybackCapture) {
                        for (i in 0 until readCount) {
                            val a = abs(floatBuf[i])
                            if (a > windowMaxAbs) windowMaxAbs = a
                        }

                        val nowMs = SystemClock.elapsedRealtime()
                        if (nowMs - lastDrmCheckMs >= 200L) {
                            val musicActive = audioManager?.isMusicActive == true
                            if (musicActive && windowMaxAbs < 1e-6f) {
                                if (silentMusicStartMs == 0L) {
                                    silentMusicStartMs = nowMs
                                } else if (!drmWarningActive && (nowMs - silentMusicStartMs) >= DRM_SILENCE_MS) {
                                    drmWarningActive = true
                                    try {
                                        nativeOnDrmSilenceDetected(true)
                                    } catch (_: UnsatisfiedLinkError) {
                                    }
                                }
                            } else {
                                silentMusicStartMs = 0L
                                if (drmWarningActive && windowMaxAbs >= 1e-6f) {
                                    drmWarningActive = false
                                    try {
                                        nativeOnDrmSilenceDetected(false)
                                    } catch (_: UnsatisfiedLinkError) {
                                    }
                                }
                            }
                            windowMaxAbs = 0f
                            lastDrmCheckMs = nowMs
                        }
                    }

                    try {
                        nativeOnCapturedPcm(floatBuf, readCount, SAMPLE_RATE, channels)
                    } catch (_: UnsatisfiedLinkError) {
                    }
                }
            } catch (e: Exception) {
                if (running.get()) {
                    Log.e(TAG, "Capture loop failed", e)
                    emitError("Audio capture interrupted: ${e.message}")
                }
            } finally {
                try {
                    record.stop()
                } catch (_: Exception) {
                }
                record.release()
            }
        }, "AudioSync-Capture")

        captureThread = thread
        thread.start()
    }

    private fun cleanupProjection() {
        val proj = activeProjection
        val cb = projectionCallback
        activeProjection = null
        projectionCallback = null
        if (proj != null) {
            if (cb != null) {
                try {
                    proj.unregisterCallback(cb)
                } catch (_: Exception) {
                }
            }
            try {
                proj.stop()
            } catch (_: Exception) {
            }
        }
    }

    private fun emitError(message: String) {
        try {
            nativeOnCaptureError(message)
        } catch (_: UnsatisfiedLinkError) {
        }
    }
}
