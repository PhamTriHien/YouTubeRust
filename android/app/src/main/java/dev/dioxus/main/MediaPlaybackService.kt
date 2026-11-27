package dev.dioxus.main

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Intent
import android.content.pm.ServiceInfo
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.support.v4.media.MediaMetadataCompat
import android.support.v4.media.session.MediaSessionCompat
import android.support.v4.media.session.PlaybackStateCompat
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.media.app.NotificationCompat.MediaStyle
import androidx.media.session.MediaButtonReceiver
import java.net.HttpURLConnection
import java.net.URL
import java.util.concurrent.Executors

class MediaPlaybackService : Service() {

    private var wakeLock: PowerManager.WakeLock? = null
    private var mediaSession: MediaSessionCompat? = null
    private val mainHandler = Handler(Looper.getMainLooper())
    private val artworkExecutor = Executors.newSingleThreadExecutor()

    @Volatile
    private var serviceDestroyed = false

    private var currentTitle: String = "YouTubeRust"
    private var currentAuthor: String = ""
    private var currentPlaying: Boolean = false
    private var currentDurationMs: Long = 0L
    private var currentPositionMs: Long = 0L
    private var lastThumbUrl: String = ""
    private var artworkBitmap: Bitmap? = null

    override fun onCreate() {
        super.onCreate()
        serviceDestroyed = false
        ensureNotificationChannel()
        mediaSession = MediaSessionCompat(this, "YouTubeRustPlayback").apply {
            setCallback(object : MediaSessionCompat.Callback() {
                override fun onPlay() {
                    MainActivity.dispatchMediaAction("play")
                }

                override fun onPause() {
                    MainActivity.dispatchMediaAction("pause")
                }

                override fun onSkipToPrevious() {
                    MainActivity.dispatchMediaAction("prev")
                }

                override fun onSkipToNext() {
                    MainActivity.dispatchMediaAction("next")
                }

                override fun onStop() {
                    MainActivity.dispatchMediaAction("stop")
                }
            })
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_STOP -> {
                stopPlaybackForeground()
                return START_NOT_STICKY
            }
            ACTION_MEDIA_PREV -> {
                MainActivity.dispatchMediaAction("prev")
                return START_NOT_STICKY
            }
            ACTION_MEDIA_PLAY_PAUSE -> {
                MainActivity.dispatchMediaAction("toggle")
                return START_NOT_STICKY
            }
            ACTION_MEDIA_NEXT -> {
                MainActivity.dispatchMediaAction("next")
                return START_NOT_STICKY
            }
            Intent.ACTION_MEDIA_BUTTON -> {
                mediaSession?.let { MediaButtonReceiver.handleIntent(it, intent) }
                return START_NOT_STICKY
            }
        }

        val hasActive = intent?.getBooleanExtra(EXTRA_HAS_ACTIVE, false) ?: false
        if (!hasActive) {
            stopPlaybackForeground()
            return START_NOT_STICKY
        }

        val playing = intent?.getBooleanExtra(EXTRA_PLAYING, false) ?: false
        val title = intent?.getStringExtra(EXTRA_TITLE)?.takeIf { it.isNotBlank() } ?: "YouTubeRust"
        val author = intent?.getStringExtra(EXTRA_AUTHOR).orEmpty()
        val thumbUrl = intent?.getStringExtra(EXTRA_THUMB_URL).orEmpty()
        val durationMs = intent?.getLongExtra(EXTRA_DURATION_MS, 0L)?.coerceAtLeast(0L) ?: 0L
        val positionMs = intent?.getLongExtra(EXTRA_POSITION_MS, 0L)?.coerceAtLeast(0L) ?: 0L

        currentTitle = title
        currentAuthor = author
        currentPlaying = playing
        currentDurationMs = durationMs
        currentPositionMs = positionMs

        if (playing) {
            acquireWakeLock()
        } else {
            releaseWakeLock()
        }

        mediaSession?.isActive = true
        updatePlaybackState(playing, positionMs)
        updateMediaMetadata(title, author, durationMs, artworkBitmap)

        if (thumbUrl != lastThumbUrl) {
            lastThumbUrl = thumbUrl
            artworkBitmap = null
            updateMediaMetadata(title, author, durationMs, null)
            if (thumbUrl.isNotBlank()) {
                fetchArtworkAsync(thumbUrl)
            }
        }

        val notification = buildNotification(title, author, playing, artworkBitmap)
        val serviceType = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK
        } else {
            0
        }
        ServiceCompat.startForeground(this, NOTIFICATION_ID, notification, serviceType)

        return START_NOT_STICKY
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onDestroy() {
        serviceDestroyed = true
        artworkExecutor.shutdownNow()
        mediaSession?.apply {
            isActive = false
            release()
        }
        mediaSession = null
        releaseWakeLock()
        ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
        super.onDestroy()
    }

    private fun stopPlaybackForeground() {
        lastThumbUrl = ""
        artworkBitmap = null
        mediaSession?.isActive = false
        releaseWakeLock()
        ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    private fun updatePlaybackState(playing: Boolean, positionMs: Long) {
        val state = if (playing) {
            PlaybackStateCompat.STATE_PLAYING
        } else {
            PlaybackStateCompat.STATE_PAUSED
        }
        val speed = if (playing) 1.0f else 0.0f
        val actions = PlaybackStateCompat.ACTION_PLAY or
            PlaybackStateCompat.ACTION_PAUSE or
            PlaybackStateCompat.ACTION_PLAY_PAUSE or
            PlaybackStateCompat.ACTION_SKIP_TO_PREVIOUS or
            PlaybackStateCompat.ACTION_SKIP_TO_NEXT or
            PlaybackStateCompat.ACTION_STOP

        val playbackState = PlaybackStateCompat.Builder()
            .setActions(actions)
            .setState(state, positionMs, speed)
            .build()
        mediaSession?.setPlaybackState(playbackState)
    }

    private fun updateMediaMetadata(
        title: String,
        author: String,
        durationMs: Long,
        artwork: Bitmap?
    ) {
        val builder = MediaMetadataCompat.Builder()
            .putString(MediaMetadataCompat.METADATA_KEY_TITLE, title)
            .putString(MediaMetadataCompat.METADATA_KEY_ARTIST, author)
            .putLong(MediaMetadataCompat.METADATA_KEY_DURATION, durationMs)
        if (artwork != null) {
            builder.putBitmap(MediaMetadataCompat.METADATA_KEY_ALBUM_ART, artwork)
            builder.putBitmap(MediaMetadataCompat.METADATA_KEY_DISPLAY_ICON, artwork)
        }
        mediaSession?.setMetadata(builder.build())
    }

    private fun fetchArtworkAsync(thumbUrl: String) {
        try {
            artworkExecutor.execute {
                val decoded = downloadAndScaleBitmap(thumbUrl) ?: return@execute
                mainHandler.post {
                    if (serviceDestroyed || lastThumbUrl != thumbUrl) {
                        return@post
                    }
                    artworkBitmap = decoded
                    updateMediaMetadata(currentTitle, currentAuthor, currentDurationMs, decoded)
                    val notification = buildNotification(
                        currentTitle,
                        currentAuthor,
                        currentPlaying,
                        decoded
                    )
                    val manager = getSystemService(NotificationManager::class.java)
                    manager?.notify(NOTIFICATION_ID, notification)
                }
            }
        } catch (ex: Exception) {
            Logger.warn("Failed to schedule artwork fetch: ${ex.message}")
        }
    }

    private fun downloadAndScaleBitmap(thumbUrl: String): Bitmap? {
        var connection: HttpURLConnection? = null
        return try {
            connection = (URL(thumbUrl).openConnection() as HttpURLConnection).apply {
                connectTimeout = 5000
                readTimeout = 5000
                instanceFollowRedirects = true
            }
            if (connection.responseCode !in 200..299) {
                return null
            }
            val raw = connection.inputStream.use { BitmapFactory.decodeStream(it) } ?: return null
            val maxDim = maxOf(raw.width, raw.height)
            if (maxDim <= MAX_ARTWORK_DIM_PX || maxDim <= 0) {
                raw
            } else {
                val scale = MAX_ARTWORK_DIM_PX.toFloat() / maxDim.toFloat()
                val targetW = (raw.width * scale).toInt().coerceAtLeast(1)
                val targetH = (raw.height * scale).toInt().coerceAtLeast(1)
                val scaled = Bitmap.createScaledBitmap(raw, targetW, targetH, true)
                if (scaled !== raw) {
                    raw.recycle()
                }
                scaled
            }
        } catch (_: Exception) {
            null
        } finally {
            connection?.disconnect()
        }
    }

    private fun ensureNotificationChannel() {
        val manager = getSystemService(NotificationManager::class.java) ?: return
        if (manager.getNotificationChannel(CHANNEL_ID) == null) {
            val channel = NotificationChannel(
                CHANNEL_ID,
                "Media Playback",
                NotificationManager.IMPORTANCE_LOW
            ).apply {
                setShowBadge(false)
                setSound(null, null)
            }
            manager.createNotificationChannel(channel)
        }
    }

    private fun serviceActionPendingIntent(action: String, requestCode: Int): PendingIntent {
        val actionIntent = Intent(this, MediaPlaybackService::class.java).apply {
            this.action = action
        }
        return PendingIntent.getService(
            this,
            requestCode,
            actionIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )
    }

    private fun buildNotification(
        title: String,
        author: String,
        playing: Boolean,
        artwork: Bitmap?
    ): Notification {
        val launchIntent = Intent(this, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val contentIntent = PendingIntent.getActivity(
            this,
            0,
            launchIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )

        val prevIntent = serviceActionPendingIntent(ACTION_MEDIA_PREV, 1)
        val playPauseIntent = serviceActionPendingIntent(ACTION_MEDIA_PLAY_PAUSE, 2)
        val nextIntent = serviceActionPendingIntent(ACTION_MEDIA_NEXT, 3)

        val toggleIcon = if (playing) {
            android.R.drawable.ic_media_pause
        } else {
            android.R.drawable.ic_media_play
        }
        val toggleLabel = if (playing) "Pause" else "Play"

        val mediaStyle = MediaStyle()
            .setShowActionsInCompactView(0, 1, 2)
        mediaSession?.sessionToken?.let { token ->
            mediaStyle.setMediaSession(token)
        }

        val builder = NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_launcher_foreground)
            .setContentTitle(title)
            .setLargeIcon(artwork)
            .setOngoing(playing)
            .setOnlyAlertOnce(true)
            .setCategory(NotificationCompat.CATEGORY_TRANSPORT)
            .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
            .setContentIntent(contentIntent)
            .setStyle(mediaStyle)
            .addAction(android.R.drawable.ic_media_previous, "Previous", prevIntent)
            .addAction(toggleIcon, toggleLabel, playPauseIntent)
            .addAction(android.R.drawable.ic_media_next, "Next", nextIntent)

        if (author.isNotBlank()) {
            builder.setContentText(author)
        }

        return builder.build()
    }

    private fun acquireWakeLock() {
        if (wakeLock?.isHeld == true) {
            return
        }
        val powerManager = getSystemService(PowerManager::class.java) ?: return
        val lock = powerManager.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, WAKELOCK_TAG).apply {
            setReferenceCounted(false)
            acquire(WAKELOCK_TIMEOUT_MS)
        }
        wakeLock = lock
    }

    private fun releaseWakeLock() {
        try {
            wakeLock?.let { lock ->
                if (lock.isHeld) {
                    lock.release()
                }
            }
        } catch (ex: Exception) {
            Logger.warn("Failed to release wake lock: ${ex.message}")
        } finally {
            wakeLock = null
        }
    }

    companion object {
        const val CHANNEL_ID = "playback"
        const val NOTIFICATION_ID = 1001
        const val ACTION_UPDATE = "dev.dioxus.main.action.PLAYBACK_UPDATE"
        const val ACTION_STOP = "dev.dioxus.main.action.PLAYBACK_STOP"
        const val ACTION_MEDIA_PREV = "dev.dioxus.main.action.MEDIA_PREV"
        const val ACTION_MEDIA_PLAY_PAUSE = "dev.dioxus.main.action.MEDIA_PLAY_PAUSE"
        const val ACTION_MEDIA_NEXT = "dev.dioxus.main.action.MEDIA_NEXT"
        const val EXTRA_HAS_ACTIVE = "has_active"
        const val EXTRA_PLAYING = "playing"
        const val EXTRA_TITLE = "title"
        const val EXTRA_AUTHOR = "author"
        const val EXTRA_THUMB_URL = "thumb_url"
        const val EXTRA_DURATION_MS = "duration_ms"
        const val EXTRA_POSITION_MS = "position_ms"
        private const val MAX_ARTWORK_DIM_PX = 512
        private const val WAKELOCK_TAG = "YouTubeRust:MediaPlayback"
        private const val WAKELOCK_TIMEOUT_MS = 4 * 60 * 60 * 1000L
    }
}
