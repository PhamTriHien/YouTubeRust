package dev.dioxus.main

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
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.net.wifi.WifiManager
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
import androidx.core.content.ContextCompat
import androidx.media.app.NotificationCompat.MediaStyle
import androidx.media.session.MediaButtonReceiver
import java.net.HttpURLConnection
import java.net.URL
import java.util.concurrent.Executors
import kotlin.math.abs

class MediaPlaybackService : Service() {

    private var wakeLock: PowerManager.WakeLock? = null
    private var wifiLock: WifiManager.WifiLock? = null
    private var audioManager: AudioManager? = null
    private var audioFocusRequest: AudioFocusRequest? = null
    private var mediaSession: MediaSessionCompat? = null
    private val mainHandler = Handler(Looper.getMainLooper())
    private val artworkExecutor = Executors.newSingleThreadExecutor()

    @Volatile
    private var serviceDestroyed = false

    private var isForeground = false
    private var actionReceiverRegistered = false
    private var noisyReceiverRegistered = false

    private var currentTitle: String = "YouTubeRust"
    private var currentAuthor: String = ""
    private var currentPlaying: Boolean = false
    private var currentKeepAlive: Boolean = false
    private var currentDurationMs: Long = 0L
    private var currentPositionMs: Long = 0L
    private var currentPlaybackSpeed: Float = 1.0f
    private var lastThumbUrl: String = ""
    private var artworkBitmap: Bitmap? = null

    private var hasAudioFocus: Boolean = false
    private var resumeOnFocusGain: Boolean = false
    private var isDucked: Boolean = false

    private var lastMetaTitle: String? = null
    private var lastMetaAuthor: String? = null
    private var lastMetaDurationMs: Long = -1L
    private var lastMetaArtworkRef: Bitmap? = null

    private var lastNotifTitle: String? = null
    private var lastNotifAuthor: String? = null
    private var lastNotifPlaying: Boolean? = null
    private var lastNotifKeepAlive: Boolean? = null
    private var lastNotifArtworkRef: Bitmap? = null

    private var lastStatePlaying: Boolean? = null
    private var lastStateSpeed: Float = -1f
    private var lastStatePosMs: Long = Long.MIN_VALUE
    private var lastStateWasActive: Boolean = false

    private val releaseLocksRunnable = Runnable { releaseLocksImmediately() }

    private val mediaActionReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            when (intent?.action) {
                ACTION_MEDIA_PREV -> MainActivity.dispatchMediaAction("prev")
                ACTION_MEDIA_PLAY_PAUSE -> MainActivity.dispatchMediaAction("toggle")
                ACTION_MEDIA_NEXT -> MainActivity.dispatchMediaAction("next")
                ACTION_STOP -> MainActivity.dispatchMediaAction("stop")
            }
        }
    }

    private val noisyAudioReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            if (intent?.action == AudioManager.ACTION_AUDIO_BECOMING_NOISY) {
                MainActivity.dispatchMediaAction("pause")
            }
        }
    }

    private val audioFocusChangeListener = AudioManager.OnAudioFocusChangeListener { focusChange ->
        when (focusChange) {
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> {
                hasAudioFocus = false
                resumeOnFocusGain = currentPlaying || currentKeepAlive
                MainActivity.dispatchMediaAction("focus_pause")
            }
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> {
                isDucked = true
                MainActivity.dispatchMediaAction("duck_start")
            }
            AudioManager.AUDIOFOCUS_GAIN -> {
                hasAudioFocus = true
                if (isDucked) {
                    isDucked = false
                    MainActivity.dispatchMediaAction("duck_end")
                }
                if (resumeOnFocusGain) {
                    resumeOnFocusGain = false
                    MainActivity.dispatchMediaAction("focus_resume")
                }
            }
            AudioManager.AUDIOFOCUS_LOSS -> {
                abandonAudioFocus()
                MainActivity.dispatchMediaAction("pause")
            }
        }
    }

    override fun onCreate() {
        super.onCreate()
        serviceDestroyed = false
        activeInstance = this
        audioManager = getSystemService(AudioManager::class.java)
        ensureNotificationChannel()

        val actionFilter = IntentFilter().apply {
            addAction(ACTION_MEDIA_PREV)
            addAction(ACTION_MEDIA_PLAY_PAUSE)
            addAction(ACTION_MEDIA_NEXT)
            addAction(ACTION_STOP)
        }
        ContextCompat.registerReceiver(
            this,
            mediaActionReceiver,
            actionFilter,
            ContextCompat.RECEIVER_NOT_EXPORTED
        )
        actionReceiverRegistered = true

        ContextCompat.registerReceiver(
            this,
            noisyAudioReceiver,
            IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY),
            ContextCompat.RECEIVER_NOT_EXPORTED
        )
        noisyReceiverRegistered = true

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

                override fun onSeekTo(pos: Long) {
                    MainActivity.dispatchMediaAction("seek:${pos.coerceAtLeast(0L)}")
                }

                override fun onStop() {
                    MainActivity.dispatchMediaAction("stop")
                }
            })
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        activeInstance = this
        when (intent?.action) {
            ACTION_STOP -> {
                if (!ensureStartedForeground(currentNotification())) {
                    return START_NOT_STICKY
                }
                stopPlaybackForeground()
                return START_NOT_STICKY
            }
            ACTION_MEDIA_PREV -> {
                if (!ensureStartedForeground(currentNotification())) {
                    return START_NOT_STICKY
                }
                MainActivity.dispatchMediaAction("prev")
                return START_NOT_STICKY
            }
            ACTION_MEDIA_PLAY_PAUSE -> {
                if (!ensureStartedForeground(currentNotification())) {
                    return START_NOT_STICKY
                }
                MainActivity.dispatchMediaAction("toggle")
                return START_NOT_STICKY
            }
            ACTION_MEDIA_NEXT -> {
                if (!ensureStartedForeground(currentNotification())) {
                    return START_NOT_STICKY
                }
                MainActivity.dispatchMediaAction("next")
                return START_NOT_STICKY
            }
            Intent.ACTION_MEDIA_BUTTON -> {
                if (!ensureStartedForeground(currentNotification())) {
                    return START_NOT_STICKY
                }
                mediaSession?.let { MediaButtonReceiver.handleIntent(it, intent) }
                return START_NOT_STICKY
            }
        }

        val hasActive = intent?.getBooleanExtra(EXTRA_HAS_ACTIVE, false) ?: false
        if (!hasActive) {
            if (!ensureStartedForeground(currentNotification())) {
                return START_NOT_STICKY
            }
            stopPlaybackForeground()
            return START_NOT_STICKY
        }

        val playing = intent?.getBooleanExtra(EXTRA_PLAYING, false) ?: false
        val keepAlive = intent?.getBooleanExtra(EXTRA_KEEP_ALIVE, playing) ?: playing
        val title = intent?.getStringExtra(EXTRA_TITLE)?.takeIf { it.isNotBlank() } ?: "YouTubeRust"
        val author = intent?.getStringExtra(EXTRA_AUTHOR).orEmpty()
        val thumbUrl = intent?.getStringExtra(EXTRA_THUMB_URL).orEmpty()
        val durationMs = intent?.getLongExtra(EXTRA_DURATION_MS, 0L)?.coerceAtLeast(0L) ?: 0L
        val positionMs = intent?.getLongExtra(EXTRA_POSITION_MS, 0L)?.coerceAtLeast(0L) ?: 0L
        val playbackSpeed = intent?.getFloatExtra(EXTRA_PLAYBACK_SPEED, 1.0f) ?: 1.0f

        applyStateUpdate(
            playing = playing,
            keepAlive = keepAlive,
            title = title,
            author = author,
            thumbUrl = thumbUrl,
            durationMs = durationMs,
            positionMs = positionMs,
            playbackSpeed = playbackSpeed
        )

        return START_NOT_STICKY
    }

    fun updateFromActivity(
        playing: Boolean,
        keepAlive: Boolean,
        title: String,
        author: String,
        thumbUrl: String,
        durationMs: Long,
        positionMs: Long,
        playbackSpeed: Float
    ) {
        if (serviceDestroyed) return
        applyStateUpdate(
            playing = playing,
            keepAlive = keepAlive,
            title = title.ifBlank { "YouTubeRust" },
            author = author,
            thumbUrl = thumbUrl,
            durationMs = durationMs.coerceAtLeast(0L),
            positionMs = positionMs.coerceAtLeast(0L),
            playbackSpeed = playbackSpeed
        )
    }

    private fun applyStateUpdate(
        playing: Boolean,
        keepAlive: Boolean,
        title: String,
        author: String,
        thumbUrl: String,
        durationMs: Long,
        positionMs: Long,
        playbackSpeed: Float
    ): Boolean {
        val safeSpeed = if (playbackSpeed.isFinite() && playbackSpeed > 0f) playbackSpeed else 1.0f
        val becamePlaying = playing && !currentPlaying

        currentTitle = title
        currentAuthor = author
        currentPlaying = playing
        currentKeepAlive = keepAlive
        currentDurationMs = durationMs
        currentPositionMs = positionMs
        currentPlaybackSpeed = safeSpeed

        if (becamePlaying) {
            requestAudioFocus()
        }

        if (keepAlive) {
            acquireOrRefreshLocks()
        } else {
            scheduleReleaseLocks()
        }

        if (thumbUrl != lastThumbUrl) {
            lastThumbUrl = thumbUrl
            artworkBitmap = null
            if (thumbUrl.isNotBlank()) {
                fetchArtworkAsync(thumbUrl)
            }
        }

        mediaSession?.isActive = true
        updatePlaybackStateIfChanged(playing, positionMs, if (playing) safeSpeed else 0.0f)
        updateMediaMetadataIfChanged(title, author, durationMs, artworkBitmap)

        if (!isForeground) {
            val notification = buildNotification(title, author, playing, keepAlive, artworkBitmap)
            if (!ensureStartedForeground(notification)) {
                return false
            }
            recordNotificationState(title, author, playing, keepAlive, artworkBitmap)
        } else {
            notifyIfChanged(title, author, playing, keepAlive, artworkBitmap)
        }
        return true
    }

    override fun onTaskRemoved(rootIntent: Intent?) {
        if (!MainActivity.isAlive()) {
            stopPlaybackForeground()
        }
        super.onTaskRemoved(rootIntent)
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onDestroy() {
        serviceDestroyed = true
        isForeground = false
        if (activeInstance === this) {
            activeInstance = null
        }
        mainHandler.removeCallbacksAndMessages(null)
        if (actionReceiverRegistered) {
            try {
                unregisterReceiver(mediaActionReceiver)
            } catch (_: IllegalArgumentException) {
            }
            actionReceiverRegistered = false
        }
        if (noisyReceiverRegistered) {
            try {
                unregisterReceiver(noisyAudioReceiver)
            } catch (_: IllegalArgumentException) {
            }
            noisyReceiverRegistered = false
        }
        artworkExecutor.shutdownNow()
        abandonAudioFocus()
        mediaSession?.apply {
            isActive = false
            release()
        }
        mediaSession = null
        resetDedupState()
        lastThumbUrl = ""
        artworkBitmap = null
        releaseLocksImmediately()
        ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
        super.onDestroy()
    }

    private fun ensureStartedForeground(notification: Notification): Boolean {
        if (isForeground) return true
        val serviceType = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK
        } else {
            0
        }
        return try {
            ServiceCompat.startForeground(this, NOTIFICATION_ID, notification, serviceType)
            isForeground = true
            true
        } catch (ex: Exception) {
            android.util.Log.e("YouTubeRust", "startForeground failed: ${ex.message}", ex)
            if (activeInstance === this) {
                activeInstance = null
            }
            stopSelf()
            false
        }
    }

    private fun stopPlaybackForeground() {
        isForeground = false
        currentPlaying = false
        currentKeepAlive = false
        if (activeInstance === this) {
            activeInstance = null
        }
        lastThumbUrl = ""
        artworkBitmap = null
        resetDedupState()
        abandonAudioFocus()
        mediaSession?.isActive = false
        releaseLocksImmediately()
        ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    private fun resetDedupState() {
        lastMetaTitle = null
        lastMetaAuthor = null
        lastMetaDurationMs = -1L
        lastMetaArtworkRef = null
        lastNotifTitle = null
        lastNotifAuthor = null
        lastNotifPlaying = null
        lastNotifKeepAlive = null
        lastNotifArtworkRef = null
        lastStatePlaying = null
        lastStateSpeed = -1f
        lastStatePosMs = Long.MIN_VALUE
        lastStateWasActive = false
    }

    private fun requestAudioFocus() {
        if (hasAudioFocus) return
        val am = audioManager
            ?: getSystemService(AudioManager::class.java)?.also { audioManager = it }
            ?: return
        val request = audioFocusRequest ?: AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                    .build()
            )
            .setAcceptsDelayedFocusGain(true)
            .setWillPauseWhenDucked(false)
            .setOnAudioFocusChangeListener(audioFocusChangeListener, mainHandler)
            .build()
            .also { audioFocusRequest = it }
        try {
            val result = am.requestAudioFocus(request)
            when (result) {
                AudioManager.AUDIOFOCUS_REQUEST_GRANTED -> {
                    hasAudioFocus = true
                    resumeOnFocusGain = false
                    isDucked = false
                }
                AudioManager.AUDIOFOCUS_REQUEST_DELAYED -> {
                    hasAudioFocus = false
                    resumeOnFocusGain = true
                    android.util.Log.w("YouTubeRust", "AudioFocus request delayed")
                }
                else -> {
                    hasAudioFocus = false
                    android.util.Log.w("YouTubeRust", "AudioFocus request failed: $result")
                }
            }
        } catch (ex: Exception) {
            android.util.Log.e("YouTubeRust", "requestAudioFocus failed: ${ex.message}", ex)
        }
    }

    private fun abandonAudioFocus() {
        val am = audioManager
        val request = audioFocusRequest
        if (am != null && request != null) {
            try {
                am.abandonAudioFocusRequest(request)
            } catch (ex: Exception) {
                android.util.Log.w("YouTubeRust", "abandonAudioFocus failed: ${ex.message}")
            }
        }
        hasAudioFocus = false
        resumeOnFocusGain = false
        isDucked = false
    }

    private fun updatePlaybackStateIfChanged(
        playing: Boolean,
        positionMs: Long,
        speed: Float
    ) {
        if (lastStateWasActive &&
            playing == lastStatePlaying &&
            speed == lastStateSpeed &&
            abs(positionMs - lastStatePosMs) <= 2000L
        ) {
            return
        }
        lastStateWasActive = true
        lastStatePlaying = playing
        lastStateSpeed = speed
        lastStatePosMs = positionMs

        val state = if (playing) {
            PlaybackStateCompat.STATE_PLAYING
        } else {
            PlaybackStateCompat.STATE_PAUSED
        }
        val actions = PlaybackStateCompat.ACTION_PLAY or
            PlaybackStateCompat.ACTION_PAUSE or
            PlaybackStateCompat.ACTION_PLAY_PAUSE or
            PlaybackStateCompat.ACTION_SKIP_TO_PREVIOUS or
            PlaybackStateCompat.ACTION_SKIP_TO_NEXT or
            PlaybackStateCompat.ACTION_SEEK_TO or
            PlaybackStateCompat.ACTION_STOP

        val playbackState = PlaybackStateCompat.Builder()
            .setActions(actions)
            .setState(state, positionMs, speed)
            .build()
        mediaSession?.setPlaybackState(playbackState)
    }

    private fun updateMediaMetadataIfChanged(
        title: String,
        author: String,
        durationMs: Long,
        artwork: Bitmap?
    ) {
        if (title == lastMetaTitle &&
            author == lastMetaAuthor &&
            durationMs == lastMetaDurationMs &&
            artwork === lastMetaArtworkRef
        ) {
            return
        }
        lastMetaTitle = title
        lastMetaAuthor = author
        lastMetaDurationMs = durationMs
        lastMetaArtworkRef = artwork

        val builder = MediaMetadataCompat.Builder()
            .putString(MediaMetadataCompat.METADATA_KEY_TITLE, title)
            .putString(MediaMetadataCompat.METADATA_KEY_ARTIST, author)
            .putLong(MediaMetadataCompat.METADATA_KEY_DURATION, durationMs)
        if (artwork != null && !artwork.isRecycled) {
            builder.putBitmap(MediaMetadataCompat.METADATA_KEY_ALBUM_ART, artwork)
        }
        mediaSession?.setMetadata(builder.build())
    }

    private fun recordNotificationState(
        title: String,
        author: String,
        playing: Boolean,
        keepAlive: Boolean,
        artwork: Bitmap?
    ) {
        lastNotifTitle = title
        lastNotifAuthor = author
        lastNotifPlaying = playing
        lastNotifKeepAlive = keepAlive
        lastNotifArtworkRef = artwork
    }

    private fun notifyIfChanged(
        title: String,
        author: String,
        playing: Boolean,
        keepAlive: Boolean,
        artwork: Bitmap?
    ) {
        if (!isForeground) return
        if (title == lastNotifTitle &&
            author == lastNotifAuthor &&
            playing == lastNotifPlaying &&
            keepAlive == lastNotifKeepAlive &&
            artwork === lastNotifArtworkRef
        ) {
            return
        }
        recordNotificationState(title, author, playing, keepAlive, artwork)
        val notification = buildNotification(title, author, playing, keepAlive, artwork)
        getSystemService(NotificationManager::class.java)?.notify(NOTIFICATION_ID, notification)
    }

    private fun currentNotification(): Notification =
        buildNotification(currentTitle, currentAuthor, currentPlaying, currentKeepAlive, artworkBitmap)

    private fun fetchArtworkAsync(thumbUrl: String) {
        try {
            artworkExecutor.execute {
                val decoded = downloadAndScaleBitmap(thumbUrl) ?: return@execute
                mainHandler.post {
                    if (serviceDestroyed || lastThumbUrl != thumbUrl) {
                        decoded.recycle()
                        return@post
                    }
                    artworkBitmap = decoded
                    updateMediaMetadataIfChanged(currentTitle, currentAuthor, currentDurationMs, decoded)
                    notifyIfChanged(currentTitle, currentAuthor, currentPlaying, currentKeepAlive, decoded)
                }
            }
        } catch (ex: Exception) {
            android.util.Log.w("YouTubeRust", "Failed to schedule artwork fetch: ${ex.message}")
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
            val options = BitmapFactory.Options().apply {
                inPreferredConfig = Bitmap.Config.RGB_565
            }
            val raw = connection.inputStream.use { BitmapFactory.decodeStream(it, null, options) }
                ?: return null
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
        val actionIntent = Intent(action).setPackage(packageName)
        return PendingIntent.getBroadcast(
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
        keepAlive: Boolean,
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
            .setSmallIcon(R.drawable.ic_stat_playback)
            .setContentTitle(title)
            .setLargeIcon(artwork?.takeUnless { it.isRecycled })
            .setOngoing(playing || keepAlive)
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

    private fun acquireOrRefreshLocks() {
        mainHandler.removeCallbacks(releaseLocksRunnable)
        try {
            val lock = wakeLock ?: getSystemService(PowerManager::class.java)
                ?.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, WAKELOCK_TAG)
                ?.apply { setReferenceCounted(false) }
                ?.also { wakeLock = it }
            lock?.acquire(WAKELOCK_TIMEOUT_MS)
        } catch (ex: Exception) {
            android.util.Log.w("YouTubeRust", "Failed to acquire wake lock: ${ex.message}")
        }
        try {
            val wLock = wifiLock ?: applicationContext.getSystemService(WifiManager::class.java)
                ?.let { wifiManager ->
                    val lockMode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                        WifiManager.WIFI_MODE_FULL_LOW_LATENCY
                    } else {
                        @Suppress("DEPRECATION")
                        WifiManager.WIFI_MODE_FULL_HIGH_PERF
                    }
                    wifiManager.createWifiLock(lockMode, WIFILOCK_TAG).apply {
                        setReferenceCounted(false)
                    }
                }
                ?.also { wifiLock = it }
            if (wLock != null && !wLock.isHeld) {
                wLock.acquire()
            }
        } catch (ex: Exception) {
            android.util.Log.w("YouTubeRust", "Failed to acquire wifi lock: ${ex.message}")
        }
    }

    private fun scheduleReleaseLocks() {
        mainHandler.removeCallbacks(releaseLocksRunnable)
        if (wakeLock?.isHeld == true || wifiLock?.isHeld == true) {
            mainHandler.postDelayed(releaseLocksRunnable, LOCK_RELEASE_DELAY_MS)
        }
    }

    private fun releaseLocksImmediately() {
        mainHandler.removeCallbacks(releaseLocksRunnable)
        try {
            wakeLock?.let { lock ->
                if (lock.isHeld) {
                    lock.release()
                }
            }
        } catch (ex: Exception) {
            android.util.Log.w("YouTubeRust", "Failed to release wake lock: ${ex.message}")
        } finally {
            wakeLock = null
        }
        try {
            wifiLock?.let { lock ->
                if (lock.isHeld) {
                    lock.release()
                }
            }
        } catch (ex: Exception) {
            android.util.Log.w("YouTubeRust", "Failed to release wifi lock: ${ex.message}")
        } finally {
            wifiLock = null
        }
    }

    companion object {
        @Volatile
        var activeInstance: MediaPlaybackService? = null

        fun stopIfRunning(context: Context) {
            val instance = activeInstance
            if (instance != null) {
                if (Looper.myLooper() == Looper.getMainLooper()) {
                    instance.stopPlaybackForeground()
                } else {
                    Handler(Looper.getMainLooper()).post {
                        activeInstance?.stopPlaybackForeground()
                    }
                }
            } else {
                try {
                    context.stopService(Intent(context, MediaPlaybackService::class.java))
                } catch (_: Exception) {
                }
            }
        }

        const val CHANNEL_ID = "playback"
        const val NOTIFICATION_ID = 1001
        const val ACTION_UPDATE = "dev.dioxus.main.action.PLAYBACK_UPDATE"
        const val ACTION_STOP = "dev.dioxus.main.action.PLAYBACK_STOP"
        const val ACTION_MEDIA_PREV = "dev.dioxus.main.action.MEDIA_PREV"
        const val ACTION_MEDIA_PLAY_PAUSE = "dev.dioxus.main.action.MEDIA_PLAY_PAUSE"
        const val ACTION_MEDIA_NEXT = "dev.dioxus.main.action.MEDIA_NEXT"
        const val EXTRA_HAS_ACTIVE = "has_active"
        const val EXTRA_PLAYING = "playing"
        const val EXTRA_KEEP_ALIVE = "keep_alive"
        const val EXTRA_TITLE = "title"
        const val EXTRA_AUTHOR = "author"
        const val EXTRA_THUMB_URL = "thumb_url"
        const val EXTRA_DURATION_MS = "duration_ms"
        const val EXTRA_POSITION_MS = "position_ms"
        const val EXTRA_PLAYBACK_SPEED = "playback_speed"
        private const val MAX_ARTWORK_DIM_PX = 256
        private const val WAKELOCK_TAG = "YouTubeRust:MediaPlayback"
        private const val WIFILOCK_TAG = "YouTubeRust:MediaWifi"
        private const val WAKELOCK_TIMEOUT_MS = 4 * 60 * 60 * 1000L
        private const val LOCK_RELEASE_DELAY_MS = 15_000L
    }
}
