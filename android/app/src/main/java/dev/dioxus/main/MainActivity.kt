package dev.dioxus.main

import android.Manifest
import android.annotation.SuppressLint
import android.app.Dialog
import android.app.PendingIntent
import android.app.PictureInPictureParams
import android.app.RemoteAction
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ActivityInfo
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.drawable.Icon
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.ProxyInfo
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.OpenableColumns
import android.provider.Settings
import android.util.Rational
import android.view.Gravity
import android.view.KeyEvent
import android.view.ViewGroup
import android.webkit.CookieManager
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebResourceRequest
import android.webkit.WebSettings
import android.webkit.WebStorage
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.Button
import android.widget.LinearLayout
import android.widget.Toast
import androidx.activity.OnBackPressedCallback
import androidx.activity.result.contract.ActivityResultContracts
import androidx.annotation.RequiresApi
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import java.io.File
import java.io.FileOutputStream
import java.lang.ref.WeakReference
import java.util.UUID
import java.util.concurrent.atomic.AtomicBoolean
import org.json.JSONObject

class MainActivity : WryActivity() {

    override val handleBackNavigation: Boolean = false

    private var activeWebView: RustWebView? = null
    private var notificationPermissionRequested = false
    private var pipReceiverRegistered = false
    private var pendingInstallApkPath: String? = null
    private var awaitingUnknownSourcesResult = false
    private var connectivityManager: ConnectivityManager? = null
    private var networkCallback: ConnectivityManager.NetworkCallback? = null

    private val networkCacheLock = Any()
    private val mainHandler = Handler(Looper.getMainLooper())
    private var pendingNetworkNotify: Runnable? = null
    private var hasEstablishedNetwork = false

    @Volatile
    private var lastNetworkFingerprint: String? = null

    private var lastLinkProperties: LinkProperties? = null
    private var lastLinkPropertiesNetwork: Network? = null
    private var lastNetworkCaps: NetworkCapabilities? = null
    private var lastNetworkCapsNetwork: Network? = null
    private var lastPipPlaying: Boolean? = null
    private var lastPipAudioOnly: Boolean? = null

    private val pipActionReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            when (intent?.action) {
                ACTION_PIP_PREV -> invokeMediaAction("prev")
                ACTION_PIP_TOGGLE -> invokeMediaAction("toggle")
                ACTION_PIP_NEXT -> invokeMediaAction("next")
            }
        }
    }

    private val mediaPickerLauncher =
        registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri: Uri? ->
            handlePickedMediaUri(uri)
        }

    private val unknownSourcesLauncher =
        registerForActivityResult(ActivityResultContracts.StartActivityForResult()) {
            awaitingUnknownSourcesResult = false
            tryResumePendingApkInstall(clearIfNotGranted = true)
        }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        instanceRef = WeakReference(this)

        val filter = IntentFilter().apply {
            addAction(ACTION_PIP_PREV)
            addAction(ACTION_PIP_TOGGLE)
            addAction(ACTION_PIP_NEXT)
        }
        ContextCompat.registerReceiver(
            this,
            pipActionReceiver,
            filter,
            ContextCompat.RECEIVER_NOT_EXPORTED
        )
        pipReceiverRegistered = true

        try {
            val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
            if (cm != null) {
                synchronized(networkCacheLock) {
                    hasEstablishedNetwork = cm.activeNetwork == null
                }
                val callback = object : ConnectivityManager.NetworkCallback() {
                    override fun onAvailable(network: Network) {
                    }

                    override fun onCapabilitiesChanged(
                        network: Network,
                        networkCapabilities: NetworkCapabilities
                    ) {
                        synchronized(networkCacheLock) {
                            lastNetworkCaps = networkCapabilities
                            lastNetworkCapsNetwork = network
                        }
                        scheduleNetworkNotify(cm, network)
                    }

                    override fun onLinkPropertiesChanged(
                        network: Network,
                        linkProperties: LinkProperties
                    ) {
                        synchronized(networkCacheLock) {
                            lastLinkProperties = linkProperties
                            lastLinkPropertiesNetwork = network
                        }
                        scheduleNetworkNotify(cm, network)
                    }

                    override fun onLost(network: Network) {
                        var lostTracked = false
                        synchronized(networkCacheLock) {
                            if (lastLinkPropertiesNetwork == network) {
                                lastLinkProperties = null
                                lastLinkPropertiesNetwork = null
                                lostTracked = true
                            }
                            if (lastNetworkCapsNetwork == network) {
                                lastNetworkCaps = null
                                lastNetworkCapsNetwork = null
                                lostTracked = true
                            }
                            if (lostTracked || (lastLinkPropertiesNetwork == null && lastNetworkCapsNetwork == null)) {
                                lastNetworkFingerprint = null
                                pendingNetworkNotify?.let { mainHandler.removeCallbacks(it) }
                                pendingNetworkNotify = null
                            }
                        }
                    }
                }
                cm.registerDefaultNetworkCallback(callback)
                connectivityManager = cm
                networkCallback = callback
            }
        } catch (ex: Exception) {
            Logger.warn("Failed to register network callback: ${ex.message}")
        }

        onBackPressedDispatcher.addCallback(
            this,
            object : OnBackPressedCallback(true) {
                override fun handleOnBackPressed() {
                    val handled = try {
                        onNativeBack()
                    } catch (_: UnsatisfiedLinkError) {
                        false
                    }
                    if (!handled) {
                        isEnabled = false
                        onBackPressedDispatcher.onBackPressed()
                        isEnabled = true
                    }
                }
            }
        )
    }

    override fun onWebViewCreate(webView: WebView) {
        if (webView is RustWebView) {
            activeWebView = webView
        }
        webView.settings.mixedContentMode = WebSettings.MIXED_CONTENT_ALWAYS_ALLOW
        val cookieManager = CookieManager.getInstance()
        cookieManager.setAcceptCookie(true)
        cookieManager.setAcceptThirdPartyCookies(webView, true)
    }

    override fun onStart() {
        super.onStart()
        isActivityInForeground = true
        notifyBackgroundChanged(false)
    }

    override fun onResume() {
        super.onResume()
        tryResumePendingApkInstall(clearIfNotGranted = !awaitingUnknownSourcesResult)
    }

    override fun onPause() {
        super.onPause()
        if (keepBackgroundAlive) {
            activeWebView?.onResume()
            activeWebView?.resumeTimers()
        }
    }

    override fun onStop() {
        super.onStop()
        isActivityInForeground = false
        notifyBackgroundChanged(!isInPictureInPictureMode)
        if (keepBackgroundAlive) {
            activeWebView?.onResume()
            activeWebView?.resumeTimers()
        }
    }

    override fun onUserLeaveHint() {
        super.onUserLeaveHint()
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S &&
            isMediaPlaying &&
            !isAudioOnly &&
            !isInPictureInPictureMode
        ) {
            enterPipMode()
        }
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        activeWebView?.applySystemFontScale(newConfig)
    }

    override fun onPictureInPictureModeChanged(
        isInPictureInPictureMode: Boolean,
        newConfig: Configuration
    ) {
        super.onPictureInPictureModeChanged(isInPictureInPictureMode, newConfig)
        notifyBackgroundChanged(!isInPictureInPictureMode && !isActivityInForeground)
        if (!isInPictureInPictureMode && keepBackgroundAlive && !isActivityInForeground) {
            activeWebView?.onResume()
            activeWebView?.resumeTimers()
            activeWebView?.syncBackgroundVisibility(true)
        }
        try {
            onPipModeChanged(isInPictureInPictureMode)
        } catch (_: UnsatisfiedLinkError) {
        }
    }

    override fun onDestroy() {
        val cb = networkCallback
        val cm = connectivityManager
        if (cb != null && cm != null) {
            try {
                cm.unregisterNetworkCallback(cb)
            } catch (_: Exception) {
            }
        }
        networkCallback = null
        connectivityManager = null
        synchronized(networkCacheLock) {
            pendingNetworkNotify?.let { mainHandler.removeCallbacks(it) }
            pendingNetworkNotify = null
            lastLinkProperties = null
            lastLinkPropertiesNetwork = null
            lastNetworkCaps = null
            lastNetworkCapsNetwork = null
            lastNetworkFingerprint = null
            hasEstablishedNetwork = false
        }
        lastPipPlaying = null
        lastPipAudioOnly = null
        if (pipReceiverRegistered) {
            try {
                unregisterReceiver(pipActionReceiver)
            } catch (_: IllegalArgumentException) {
            }
            pipReceiverRegistered = false
        }
        if (instanceRef?.get() === this || isFinishing) {
            isMediaPlaying = false
            keepBackgroundAlive = false
            hasActiveMedia = false
            isAudioOnly = false
            isActivityInForeground = false
            MediaPlaybackService.stopIfRunning(this)
        }
        if (instanceRef?.get() === this) {
            instanceRef = null
        }
        super.onDestroy()
    }

    fun filesDirPath(): String = filesDir.absolutePath

    private fun formatProxyInfo(proxy: ProxyInfo?): String {
        if (proxy == null) return ""
        val pac = proxy.pacFileUrl
        if (pac != null && pac != Uri.EMPTY) return ""
        val host = proxy.host?.trim().orEmpty()
        if (host.isEmpty()) return ""
        val port = proxy.port
        if (port <= 0) return ""
        val formattedHost = if (host.contains(":") && !host.startsWith("[")) {
            "[$host]"
        } else {
            host
        }
        return "http://$formattedHost:$port"
    }

    fun defaultSystemProxy(): String {
        return try {
            val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
            formatProxyInfo(cm?.defaultProxy)
        } catch (_: Exception) {
            ""
        }
    }

    private fun buildNetworkFingerprint(
        network: Network,
        caps: NetworkCapabilities,
        proxyUrl: String,
        linkProps: LinkProperties?
    ): String {
        val handle = try {
            network.networkHandle
        } catch (_: Exception) {
            0L
        }
        val hasVpn = caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN)
        val hasWifi = caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)
        val hasCell = caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR)
        val addrs = linkProps
            ?.linkAddresses
            ?.filter { it.address?.isLinkLocalAddress != true }
            ?.mapNotNull { it.address?.hostAddress }
            ?.sorted()
            ?.joinToString(",")
            .orEmpty()
        return "$handle|$hasVpn|$hasWifi|$hasCell|$proxyUrl|$addrs"
    }

    private fun scheduleNetworkNotify(cm: ConnectivityManager, network: Network) {
        lateinit var task: Runnable
        task = Runnable {
            val snapshot = synchronized(networkCacheLock) {
                if (pendingNetworkNotify === task) {
                    pendingNetworkNotify = null
                }
                if (lastNetworkCapsNetwork == network && lastLinkPropertiesNetwork == network) {
                    Pair(lastNetworkCaps, lastLinkProperties)
                } else {
                    null
                }
            } ?: return@Runnable
            val caps = snapshot.first ?: return@Runnable
            val linkProps = snapshot.second ?: return@Runnable
            notifyNetworkChange(cm, network, caps, linkProps)
        }
        synchronized(networkCacheLock) {
            pendingNetworkNotify?.let { mainHandler.removeCallbacks(it) }
            pendingNetworkNotify = task
        }
        mainHandler.postDelayed(task, 300L)
    }

    private fun notifyNetworkChange(
        cm: ConnectivityManager,
        network: Network,
        caps: NetworkCapabilities,
        linkProps: LinkProperties
    ) {
        if (isFinishing || isDestroyed) return
        if (!caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)) {
            return
        }
        val proxyUrl = try {
            formatProxyInfo(cm.defaultProxy)
        } catch (_: Exception) {
            ""
        }
        val fp = buildNetworkFingerprint(network, caps, proxyUrl, linkProps)
        val shouldEmit = synchronized(networkCacheLock) {
            if (!hasEstablishedNetwork) {
                hasEstablishedNetwork = true
                lastNetworkFingerprint = fp
                false
            } else if (lastNetworkFingerprint != fp) {
                lastNetworkFingerprint = fp
                true
            } else {
                false
            }
        }
        if (shouldEmit) {
            try {
                onNetworkChanged(proxyUrl)
            } catch (_: UnsatisfiedLinkError) {
            }
        }
    }

    fun openExternalUrl(url: String) {
        try {
            val intent = Intent(Intent.ACTION_VIEW, Uri.parse(url)).apply {
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            startActivity(intent)
        } catch (ex: Exception) {
            Logger.error("Failed to open external URL: $url", ex)
        }
    }

    fun shareFile(path: String, mime: String) {
        runOnUiThread {
            try {
                val file = File(path)
                if (!file.exists()) {
                    Logger.warn("shareFile: target does not exist: $path")
                    return@runOnUiThread
                }
                val uri = FileProvider.getUriForFile(
                    this,
                    "$packageName.fileprovider",
                    file
                )
                val resolvedMime = mime.ifBlank { "*/*" }
                val shareIntent = Intent(Intent.ACTION_SEND).apply {
                    type = resolvedMime
                    putExtra(Intent.EXTRA_STREAM, uri)
                    addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                }
                val chooser = Intent.createChooser(shareIntent, null).apply {
                    addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                }
                startActivity(chooser)
            } catch (ex: Exception) {
                Logger.error("Failed to share file: $path", ex)
            }
        }
    }

    fun setFullscreenMode(enabled: Boolean) {
        runOnUiThread {
            val controller = WindowCompat.getInsetsController(window, window.decorView)
            if (enabled) {
                controller.systemBarsBehavior =
                    WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
                controller.hide(WindowInsetsCompat.Type.systemBars())
                requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
            } else {
                controller.show(WindowInsetsCompat.Type.systemBars())
                requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
            }
        }
    }

    @Suppress("DEPRECATION")
    fun setSystemBarsAppearance(isLight: Boolean) {
        runOnUiThread {
            try {
                val barColor = if (isLight) {
                    Color.parseColor("#E9F2FB")
                } else {
                    Color.parseColor("#060A12")
                }
                window.statusBarColor = barColor
                window.navigationBarColor = barColor
                window.decorView.setBackgroundColor(barColor)
                val controller = WindowCompat.getInsetsController(window, window.decorView)
                controller.isAppearanceLightStatusBars = isLight
                controller.isAppearanceLightNavigationBars = isLight
            } catch (ex: Exception) {
                Logger.warn("Failed to update system bars appearance: ${ex.message}")
            }
        }
    }

    @RequiresApi(Build.VERSION_CODES.O)
    private fun buildPipParams(playing: Boolean, audioOnly: Boolean): PictureInPictureParams {
        val prevIntent = PendingIntent.getBroadcast(
            this,
            101,
            Intent(ACTION_PIP_PREV).setPackage(packageName),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )
        val toggleIntent = PendingIntent.getBroadcast(
            this,
            102,
            Intent(ACTION_PIP_TOGGLE).setPackage(packageName),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )
        val nextIntent = PendingIntent.getBroadcast(
            this,
            103,
            Intent(ACTION_PIP_NEXT).setPackage(packageName),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )

        val toggleIconRes = if (playing) {
            android.R.drawable.ic_media_pause
        } else {
            android.R.drawable.ic_media_play
        }
        val toggleLabel = if (playing) "Pause" else "Play"

        val actions = listOf(
            RemoteAction(
                Icon.createWithResource(this, android.R.drawable.ic_media_previous),
                "Previous",
                "Previous",
                prevIntent
            ),
            RemoteAction(
                Icon.createWithResource(this, toggleIconRes),
                toggleLabel,
                toggleLabel,
                toggleIntent
            ),
            RemoteAction(
                Icon.createWithResource(this, android.R.drawable.ic_media_next),
                "Next",
                "Next",
                nextIntent
            )
        )

        val builder = PictureInPictureParams.Builder()
            .setAspectRatio(Rational(16, 9))
            .setActions(actions)

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            builder.setAutoEnterEnabled(playing && !audioOnly)
            builder.setSeamlessResizeEnabled(true)
        }

        return builder.build()
    }

    fun enterPipMode() {
        runOnUiThread {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
                packageManager.hasSystemFeature(PackageManager.FEATURE_PICTURE_IN_PICTURE)
            ) {
                try {
                    enterPictureInPictureMode(buildPipParams(isMediaPlaying, isAudioOnly))
                } catch (ex: Exception) {
                    Logger.error("Failed to enter PiP mode", ex)
                }
            }
        }
    }

    fun updatePlaybackService(
        hasActive: Boolean,
        playing: Boolean,
        keepAlive: Boolean,
        audioOnly: Boolean,
        title: String,
        author: String,
        thumbUrl: String,
        durationMs: Long,
        positionMs: Long,
        playbackSpeed: Float
    ) {
        hasActiveMedia = hasActive
        isMediaPlaying = hasActive && playing
        keepBackgroundAlive = hasActive && (playing || keepAlive)
        isAudioOnly = audioOnly

        runOnUiThread {
            try {
                activeWebView?.setPlaybackRendererPinned(hasActive)
                activeWebView?.syncBackgroundVisibility(keepBackgroundAlive)
                if (keepBackgroundAlive && !isActivityInForeground) {
                    activeWebView?.onResume()
                    activeWebView?.resumeTimers()
                }

                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
                    packageManager.hasSystemFeature(PackageManager.FEATURE_PICTURE_IN_PICTURE)
                ) {
                    val pipPlaying = isMediaPlaying
                    val pipAudioOnly = isAudioOnly
                    if (lastPipPlaying != pipPlaying || lastPipAudioOnly != pipAudioOnly) {
                        try {
                            setPictureInPictureParams(buildPipParams(pipPlaying, pipAudioOnly))
                            lastPipPlaying = pipPlaying
                            lastPipAudioOnly = pipAudioOnly
                        } catch (_: Exception) {
                        }
                    }
                }

                if (!hasActive) {
                    MediaPlaybackService.stopIfRunning(this)
                    return@runOnUiThread
                }

                val running = MediaPlaybackService.activeInstance
                if (running != null) {
                    running.updateFromActivity(
                        playing = playing,
                        keepAlive = keepAlive,
                        title = title,
                        author = author,
                        thumbUrl = thumbUrl,
                        durationMs = durationMs,
                        positionMs = positionMs,
                        playbackSpeed = playbackSpeed
                    )
                } else {
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
                        isActivityInForeground &&
                        !notificationPermissionRequested &&
                        ContextCompat.checkSelfPermission(
                            this,
                            Manifest.permission.POST_NOTIFICATIONS
                        ) != PackageManager.PERMISSION_GRANTED
                    ) {
                        notificationPermissionRequested = true
                        ActivityCompat.requestPermissions(
                            this,
                            arrayOf(Manifest.permission.POST_NOTIFICATIONS),
                            REQ_POST_NOTIFICATIONS
                        )
                    }
                    val intent = Intent(this, MediaPlaybackService::class.java).apply {
                        action = MediaPlaybackService.ACTION_UPDATE
                        putExtra(MediaPlaybackService.EXTRA_HAS_ACTIVE, hasActive)
                        putExtra(MediaPlaybackService.EXTRA_PLAYING, playing)
                        putExtra(MediaPlaybackService.EXTRA_KEEP_ALIVE, keepAlive)
                        putExtra(MediaPlaybackService.EXTRA_TITLE, title)
                        putExtra(MediaPlaybackService.EXTRA_AUTHOR, author)
                        putExtra(MediaPlaybackService.EXTRA_THUMB_URL, thumbUrl)
                        putExtra(MediaPlaybackService.EXTRA_DURATION_MS, durationMs)
                        putExtra(MediaPlaybackService.EXTRA_POSITION_MS, positionMs)
                        putExtra(MediaPlaybackService.EXTRA_PLAYBACK_SPEED, playbackSpeed)
                    }
                    try {
                        ContextCompat.startForegroundService(this, intent)
                    } catch (ex: Exception) {
                        android.util.Log.e(
                            "YouTubeRust",
                            "Failed to start MediaPlaybackService: ${ex.message}",
                            ex
                        )
                    }
                }
            } catch (ex: Exception) {
                android.util.Log.e(
                    "YouTubeRust",
                    "Failed to update MediaPlaybackService: ${ex.message}",
                    ex
                )
            }
        }
    }

    @SuppressLint("SetJavaScriptEnabled")
    fun openGoogleLogin() {
        runOnUiThread {
            if (isFinishing || isDestroyed) {
                invokeGoogleLoginCancelled("activity_unavailable")
                return@runOnUiThread
            }

            val completed = AtomicBoolean(false)
            val dialog = Dialog(this, android.R.style.Theme_DeviceDefault_NoActionBar_Fullscreen)

            val root = LinearLayout(this).apply {
                orientation = LinearLayout.VERTICAL
                setBackgroundColor(Color.parseColor("#060A12"))
                layoutParams = ViewGroup.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT,
                    ViewGroup.LayoutParams.MATCH_PARENT
                )
            }

            val topBar = LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.END or Gravity.CENTER_VERTICAL
                setBackgroundColor(Color.parseColor("#0C1628"))
                val padH = (12 * resources.displayMetrics.density).toInt()
                val padV = (6 * resources.displayMetrics.density).toInt()
                setPadding(padH, padV, padH, padV)
                layoutParams = LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT,
                    ViewGroup.LayoutParams.WRAP_CONTENT
                )
            }

            val closeButton = Button(this).apply {
                text = "Close"
                setTextColor(Color.WHITE)
                setBackgroundColor(Color.TRANSPARENT)
                isAllCaps = false
                setOnClickListener {
                    dialog.cancel()
                }
            }
            topBar.addView(closeButton)

            val loginWebView = WebView(this).apply {
                layoutParams = LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT,
                    0,
                    1f
                )
            }

            val settings = loginWebView.settings
            settings.javaScriptEnabled = true
            settings.domStorageEnabled = true
            settings.databaseEnabled = true
            val sanitizedUa = settings.userAgentString
                .replace("; wv", "")
                .replace(";wv", "")
            settings.userAgentString = sanitizedUa

            val cookieManager = CookieManager.getInstance()
            cookieManager.setAcceptCookie(true)
            cookieManager.setAcceptThirdPartyCookies(loginWebView, true)

            fun tryExtractSessionCookies(currentUrl: String?) {
                if (!isSettledYouTubeUrl(currentUrl)) return
                val cookies = cookieManager.getCookie(YOUTUBE_COOKIE_URL) ?: return
                val hasLoginInfo = cookies.contains("LOGIN_INFO=")
                val hasSapisid = cookies.contains("SAPISID=") ||
                    cookies.contains("__Secure-3PAPISID=") ||
                    cookies.contains("__Secure-1PAPISID=")
                if (hasLoginInfo && hasSapisid && completed.compareAndSet(false, true)) {
                    cookieManager.flush()
                    dialog.dismiss()
                    cleanupWebView(loginWebView)
                    invokeGoogleLoginCookies(cookies)
                    cookieManager.removeAllCookies(null)
                    cookieManager.flush()
                }
            }

            loginWebView.webViewClient = object : WebViewClient() {
                override fun shouldOverrideUrlLoading(
                    view: WebView,
                    request: WebResourceRequest
                ): Boolean {
                    tryExtractSessionCookies(request.url?.toString())
                    return completed.get()
                }

                override fun onPageFinished(view: WebView, url: String) {
                    super.onPageFinished(view, url)
                    tryExtractSessionCookies(url)
                }

                override fun onRenderProcessGone(
                    view: WebView,
                    detail: RenderProcessGoneDetail
                ): Boolean {
                    android.util.Log.e("YouTubeRust", "Login WebView renderer gone (didCrash=${detail.didCrash()})")
                    if (completed.compareAndSet(false, true)) {
                        try {
                            dialog.dismiss()
                        } catch (_: Exception) {
                        }
                        cleanupWebView(loginWebView)
                        invokeGoogleLoginCancelled("renderer_gone")
                    }
                    return true
                }
            }

            root.addView(topBar)
            root.addView(loginWebView)
            dialog.setContentView(root)

            dialog.setOnKeyListener { _, keyCode, event ->
                if (keyCode == KeyEvent.KEYCODE_BACK && event.action == KeyEvent.ACTION_UP) {
                    if (loginWebView.canGoBack()) {
                        loginWebView.goBack()
                    } else {
                        dialog.cancel()
                    }
                    true
                } else {
                    false
                }
            }

            dialog.setOnDismissListener {
                if (completed.compareAndSet(false, true)) {
                    cleanupWebView(loginWebView)
                    invokeGoogleLoginCancelled("cancelled")
                }
            }

            dialog.show()
            cookieManager.removeAllCookies { _ ->
                cookieManager.flush()
                WebStorage.getInstance().deleteAllData()
                if (!completed.get() && !isFinishing && !isDestroyed) {
                    loginWebView.loadUrl(GOOGLE_LOGIN_URL)
                }
            }
        }
    }

    private fun isSettledYouTubeUrl(url: String?): Boolean {
        if (url.isNullOrBlank()) return false
        val uri = try {
            Uri.parse(url)
        } catch (_: Exception) {
            return false
        }
        val host = uri.host?.lowercase() ?: return false
        if (host != "youtube.com" && host != "www.youtube.com" && host != "m.youtube.com") {
            return false
        }
        val path = uri.path.orEmpty()
        return !path.startsWith("/signin", ignoreCase = true) &&
            !path.startsWith("/ServiceLogin", ignoreCase = true) &&
            !path.startsWith("/AccountChooser", ignoreCase = true) &&
            !path.startsWith("/logout", ignoreCase = true)
    }

    private fun setPendingInstallApkPath(path: String?) {
        pendingInstallApkPath = path
        val prefs = getSharedPreferences(UPDATER_PREFS_NAME, Context.MODE_PRIVATE)
        if (path.isNullOrBlank()) {
            prefs.edit().remove(KEY_PENDING_INSTALL_APK_PATH).apply()
        } else {
            prefs.edit().putString(KEY_PENDING_INSTALL_APK_PATH, path).apply()
        }
    }

    private fun getPendingInstallApkPath(): String? {
        val mem = pendingInstallApkPath
        if (!mem.isNullOrBlank()) {
            return mem
        }
        val persisted = getSharedPreferences(UPDATER_PREFS_NAME, Context.MODE_PRIVATE)
            .getString(KEY_PENDING_INSTALL_APK_PATH, null)
        if (!persisted.isNullOrBlank()) {
            pendingInstallApkPath = persisted
            return persisted
        }
        return null
    }

    private fun tryResumePendingApkInstall(clearIfNotGranted: Boolean) {
        val pending = getPendingInstallApkPath()
        if (pending.isNullOrBlank() || isFinishing || isDestroyed) {
            return
        }
        if (packageManager.canRequestPackageInstalls()) {
            awaitingUnknownSourcesResult = false
            setPendingInstallApkPath(null)
            launchApkInstallIntent(File(pending))
        } else if (clearIfNotGranted) {
            setPendingInstallApkPath(null)
        }
    }

    fun installApk(path: String) {
        runOnUiThread {
            if (isFinishing || isDestroyed) {
                return@runOnUiThread
            }
            val apkFile = File(path)
            if (!apkFile.exists() || !apkFile.isFile) {
                Logger.warn("installApk: target APK does not exist: $path")
                setPendingInstallApkPath(null)
                Toast.makeText(this, "Update APK file not found", Toast.LENGTH_LONG).show()
                return@runOnUiThread
            }
            try {
                if (!packageManager.canRequestPackageInstalls()) {
                    setPendingInstallApkPath(path)
                    awaitingUnknownSourcesResult = true
                    val intent = Intent(
                        Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                        Uri.parse("package:$packageName")
                    )
                    unknownSourcesLauncher.launch(intent)
                } else {
                    setPendingInstallApkPath(null)
                    launchApkInstallIntent(apkFile)
                }
            } catch (ex: Exception) {
                awaitingUnknownSourcesResult = false
                setPendingInstallApkPath(null)
                Logger.error("Failed to start APK install flow: $path", ex)
                Toast.makeText(
                    this,
                    "Unable to open APK installer: ${ex.localizedMessage ?: "unknown error"}",
                    Toast.LENGTH_LONG
                ).show()
            }
        }
    }

    private fun launchApkInstallIntent(apkFile: File) {
        try {
            if (!apkFile.exists() || !apkFile.isFile) {
                Logger.warn("launchApkInstallIntent: target APK does not exist: ${apkFile.absolutePath}")
                Toast.makeText(this, "Update APK file not found", Toast.LENGTH_LONG).show()
                return
            }
            val uri = FileProvider.getUriForFile(
                this,
                "$packageName.fileprovider",
                apkFile
            )
            val intent = Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(uri, "application/vnd.android.package-archive")
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            startActivity(intent)
        } catch (ex: Exception) {
            Logger.error("Failed to launch APK installer: ${apkFile.absolutePath}", ex)
            Toast.makeText(
                this,
                "Unable to launch APK installer: ${ex.localizedMessage ?: "unknown error"}",
                Toast.LENGTH_LONG
            ).show()
        }
    }

    private fun cleanupWebView(webView: WebView) {
        try {
            webView.stopLoading()
            (webView.parent as? ViewGroup)?.removeView(webView)
            webView.destroy()
        } catch (ex: Exception) {
            Logger.warn("Failed to destroy login WebView: ${ex.message}")
        }
    }

    fun pickMediaFile(mimeType: String) {
        runOnUiThread {
            if (isFinishing || isDestroyed) {
                invokeMediaPickedError("activity_unavailable")
                return@runOnUiThread
            }
            try {
                mediaPickerLauncher.launch(arrayOf(mimeType.ifBlank { "*/*" }))
            } catch (ex: Exception) {
                Logger.error("Failed to launch media file picker", ex)
                invokeMediaPickedError(ex.message?.takeIf { it.isNotBlank() } ?: "picker_failed")
            }
        }
    }

    private fun handlePickedMediaUri(uri: Uri?) {
        if (uri == null) {
            invokeMediaPickedError("cancelled")
            return
        }
        Thread({
            var destFile: File? = null
            try {
                var displayName = "media"
                var queriedSize = -1L
                contentResolver.query(
                    uri,
                    arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE),
                    null,
                    null,
                    null
                )?.use { cursor ->
                    if (cursor.moveToFirst()) {
                        val nameIndex = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                        if (nameIndex >= 0 && !cursor.isNull(nameIndex)) {
                            val candidate = cursor.getString(nameIndex)?.trim()
                            if (!candidate.isNullOrEmpty()) {
                                displayName = candidate
                            }
                        }
                        val sizeIndex = cursor.getColumnIndex(OpenableColumns.SIZE)
                        if (sizeIndex >= 0 && !cursor.isNull(sizeIndex)) {
                            queriedSize = cursor.getLong(sizeIndex)
                        }
                    }
                }

                val leafName = displayName.substringAfterLast('/').substringAfterLast('\\')
                val sanitized = leafName.replace(Regex("[^A-Za-z0-9._-]"), "_")
                val safeNameRaw = if (sanitized.any { it in 'a'..'z' || it in 'A'..'Z' || it in '0'..'9' }) {
                    sanitized.trimStart('.')
                } else {
                    val ext = sanitized.substringAfterLast('.', "")
                    if (ext.isNotEmpty() && ext.any { it in 'a'..'z' || it in 'A'..'Z' || it in '0'..'9' }) {
                        "media.$ext"
                    } else {
                        "media"
                    }
                }
                val safeName = (if (safeNameRaw.length > 180) {
                    safeNameRaw.takeLast(180).trimStart('.')
                } else {
                    safeNameRaw
                }).ifBlank { "media" }

                val mimeType = contentResolver.getType(uri)?.takeIf { it.isNotBlank() }
                    ?: "application/octet-stream"

                val stagingDir = File(File(filesDir, "YouTubeRust"), "upload_staging").apply {
                    mkdirs()
                }
                if (!stagingDir.isDirectory) {
                    throw IllegalStateException("Failed to create upload staging directory")
                }

                val targetFile = File(stagingDir, "${UUID.randomUUID()}_$safeName")
                destFile = targetFile

                val input = contentResolver.openInputStream(uri)
                    ?: throw IllegalStateException("Unable to open selected media stream")
                var bytesCopied = 0L
                input.use { src ->
                    FileOutputStream(targetFile).use { dst ->
                        val buffer = ByteArray(128 * 1024)
                        while (true) {
                            val read = src.read(buffer)
                            if (read < 0) break
                            if (read > 0) {
                                dst.write(buffer, 0, read)
                                bytesCopied += read
                            }
                        }
                        dst.flush()
                    }
                }
                if (bytesCopied <= 0L) {
                    throw IllegalStateException("Selected media file is empty")
                }

                val diskSize = targetFile.length()
                val finalSize = if (diskSize > 0L) {
                    diskSize
                } else if (queriedSize > 0L) {
                    queriedSize
                } else {
                    bytesCopied
                }

                val json = JSONObject().apply {
                    put("path", targetFile.absolutePath)
                    put("name", displayName)
                    put("mime", mimeType)
                    put("size", finalSize)
                }
                invokeMediaPicked(json.toString())
            } catch (ex: Exception) {
                destFile?.delete()
                Logger.error("Failed to stage picked media file", ex)
                invokeMediaPickedError(ex.message?.takeIf { it.isNotBlank() } ?: "copy_failed")
            }
        }, "yt-media-picker").start()
    }

    private fun invokeMediaPicked(payloadJson: String) {
        try {
            onMediaPicked(payloadJson)
        } catch (ex: UnsatisfiedLinkError) {
            Logger.error("onMediaPicked native binding missing", ex)
        }
    }

    private fun invokeMediaPickedError(reason: String) {
        try {
            onMediaPickFailed(reason)
        } catch (ex: UnsatisfiedLinkError) {
            Logger.error("onMediaPickFailed native binding missing", ex)
        }
    }

    private fun invokeGoogleLoginCookies(cookies: String) {
        try {
            onGoogleLoginCookies(cookies)
        } catch (ex: UnsatisfiedLinkError) {
            Logger.error("onGoogleLoginCookies native binding missing", ex)
        }
    }

    private fun invokeGoogleLoginCancelled(reason: String) {
        try {
            onGoogleLoginCancelled(reason)
        } catch (ex: UnsatisfiedLinkError) {
            Logger.error("onGoogleLoginCancelled native binding missing", ex)
        }
    }

    private fun wakeWebViewForPlayback() {
        activeWebView?.syncBackgroundVisibility(true)
        activeWebView?.onResume()
        activeWebView?.resumeTimers()
    }

    private fun notifyBackgroundChanged(backgrounded: Boolean) {
        try {
            onAppBackgroundChanged(backgrounded)
        } catch (_: UnsatisfiedLinkError) {
        }
    }

    fun invokeMediaAction(action: String) {
        try {
            onMediaAction(action)
        } catch (ex: UnsatisfiedLinkError) {
            Logger.error("onMediaAction native binding missing", ex)
        }
    }

    private external fun onNativeBack(): Boolean
    private external fun onGoogleLoginCookies(cookies: String)
    private external fun onGoogleLoginCancelled(reason: String)
    private external fun onPipModeChanged(isInPip: Boolean)
    private external fun onMediaAction(action: String)
    private external fun onMediaPicked(payloadJson: String)
    private external fun onMediaPickFailed(reason: String)
    private external fun onNetworkChanged(systemProxyUrl: String)
    private external fun onAppBackgroundChanged(backgrounded: Boolean)

    companion object {
        @Volatile
        var isMediaPlaying: Boolean = false

        @Volatile
        var keepBackgroundAlive: Boolean = false

        @Volatile
        var hasActiveMedia: Boolean = false

        @Volatile
        var isAudioOnly: Boolean = false

        @Volatile
        var isActivityInForeground: Boolean = false

        @Volatile
        private var instanceRef: WeakReference<MainActivity>? = null

        fun isAlive(): Boolean =
            instanceRef?.get()?.let { !it.isFinishing && !it.isDestroyed } == true

        fun dispatchMediaAction(action: String) {
            val activity = instanceRef?.get() ?: return
            val shouldWake = when (action) {
                "play", "next", "prev", "focus_resume" -> true
                "toggle" -> !isMediaPlaying
                else -> false
            }
            if (shouldWake) {
                keepBackgroundAlive = true
                activity.runOnUiThread {
                    activity.wakeWebViewForPlayback()
                }
            }
            activity.invokeMediaAction(action)
        }

        const val ACTION_PIP_PREV = "dev.dioxus.main.action.PIP_PREV"
        const val ACTION_PIP_TOGGLE = "dev.dioxus.main.action.PIP_TOGGLE"
        const val ACTION_PIP_NEXT = "dev.dioxus.main.action.PIP_NEXT"
        private const val UPDATER_PREFS_NAME = "yt_updater_prefs"
        private const val KEY_PENDING_INSTALL_APK_PATH = "pending_install_apk_path"
        private const val REQ_POST_NOTIFICATIONS = 4001
        private const val YOUTUBE_COOKIE_URL = "https://www.youtube.com"
        private const val GOOGLE_LOGIN_URL =
            "https://accounts.google.com/AccountChooser?service=youtube&continue=https%3A%2F%2Fwww.youtube.com%2Fsignin%3Faction_handle_signin%3Dtrue%26app%3Ddesktop%26next%3Dhttps%253A%252F%252Fwww.youtube.com%252F"
    }
}
