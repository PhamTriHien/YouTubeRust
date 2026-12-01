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
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.util.Rational
import android.view.Gravity
import android.view.KeyEvent
import android.view.ViewGroup
import android.webkit.CookieManager
import android.webkit.WebResourceRequest
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.Button
import android.widget.LinearLayout
import androidx.activity.OnBackPressedCallback
import androidx.annotation.RequiresApi
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import java.io.File
import java.lang.ref.WeakReference
import java.util.concurrent.atomic.AtomicBoolean

class MainActivity : WryActivity() {

    override val handleBackNavigation: Boolean = false

    private var activeWebView: RustWebView? = null
    private var notificationPermissionRequested = false
    private var pipReceiverRegistered = false

    private val pipActionReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            when (intent?.action) {
                ACTION_PIP_PREV -> invokeMediaAction("prev")
                ACTION_PIP_TOGGLE -> invokeMediaAction("toggle")
                ACTION_PIP_NEXT -> invokeMediaAction("next")
            }
        }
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

    override fun onPause() {
        super.onPause()
        if (isMediaPlaying && !isInPictureInPictureMode) {
            activeWebView?.onResume()
            activeWebView?.resumeTimers()
        }
    }

    override fun onStop() {
        super.onStop()
        if (isMediaPlaying && !isInPictureInPictureMode) {
            activeWebView?.onResume()
            activeWebView?.resumeTimers()
        }
    }

    override fun onUserLeaveHint() {
        super.onUserLeaveHint()
        if (isMediaPlaying && !isInPictureInPictureMode) {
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
        try {
            onPipModeChanged(isInPictureInPictureMode)
        } catch (_: UnsatisfiedLinkError) {
        }
    }

    override fun onDestroy() {
        if (pipReceiverRegistered) {
            try {
                unregisterReceiver(pipActionReceiver)
            } catch (_: IllegalArgumentException) {
            }
            pipReceiverRegistered = false
        }
        if (instanceRef?.get() === this) {
            instanceRef = null
        }
        super.onDestroy()
    }

    fun filesDirPath(): String = filesDir.absolutePath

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

    @RequiresApi(Build.VERSION_CODES.O)
    private fun buildPipParams(playing: Boolean): PictureInPictureParams {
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
            builder.setAutoEnterEnabled(playing)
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
                    enterPictureInPictureMode(buildPipParams(isMediaPlaying))
                } catch (ex: Exception) {
                    Logger.error("Failed to enter PiP mode", ex)
                }
            }
        }
    }

    fun updatePlaybackService(
        hasActive: Boolean,
        playing: Boolean,
        title: String,
        author: String,
        thumbUrl: String,
        durationMs: Long,
        positionMs: Long
    ) {
        runOnUiThread {
            try {
                isMediaPlaying = hasActive && playing
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
                    packageManager.hasSystemFeature(PackageManager.FEATURE_PICTURE_IN_PICTURE)
                ) {
                    try {
                        setPictureInPictureParams(buildPipParams(isMediaPlaying))
                    } catch (_: Exception) {
                    }
                }

                val intent = Intent(this, MediaPlaybackService::class.java)
                if (!hasActive) {
                    stopService(intent)
                } else {
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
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
                    intent.action = MediaPlaybackService.ACTION_UPDATE
                    intent.putExtra(MediaPlaybackService.EXTRA_HAS_ACTIVE, hasActive)
                    intent.putExtra(MediaPlaybackService.EXTRA_PLAYING, playing)
                    intent.putExtra(MediaPlaybackService.EXTRA_TITLE, title)
                    intent.putExtra(MediaPlaybackService.EXTRA_AUTHOR, author)
                    intent.putExtra(MediaPlaybackService.EXTRA_THUMB_URL, thumbUrl)
                    intent.putExtra(MediaPlaybackService.EXTRA_DURATION_MS, durationMs)
                    intent.putExtra(MediaPlaybackService.EXTRA_POSITION_MS, positionMs)
                    ContextCompat.startForegroundService(this, intent)
                }
            } catch (ex: Exception) {
                Logger.error("Failed to update MediaPlaybackService", ex)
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
                setBackgroundColor(Color.parseColor("#0F0F12"))
                layoutParams = ViewGroup.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT,
                    ViewGroup.LayoutParams.MATCH_PARENT
                )
            }

            val topBar = LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.END or Gravity.CENTER_VERTICAL
                setBackgroundColor(Color.parseColor("#18181B"))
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

            fun tryExtractSessionCookies() {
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
                }
            }

            loginWebView.webViewClient = object : WebViewClient() {
                override fun shouldOverrideUrlLoading(
                    view: WebView,
                    request: WebResourceRequest
                ): Boolean {
                    tryExtractSessionCookies()
                    return completed.get()
                }

                override fun onPageFinished(view: WebView, url: String) {
                    super.onPageFinished(view, url)
                    tryExtractSessionCookies()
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
            loginWebView.loadUrl(GOOGLE_LOGIN_URL)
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

    companion object {
        @Volatile
        var isMediaPlaying: Boolean = false

        @Volatile
        private var instanceRef: WeakReference<MainActivity>? = null

        fun dispatchMediaAction(action: String) {
            instanceRef?.get()?.invokeMediaAction(action)
        }

        const val ACTION_PIP_PREV = "dev.dioxus.main.action.PIP_PREV"
        const val ACTION_PIP_TOGGLE = "dev.dioxus.main.action.PIP_TOGGLE"
        const val ACTION_PIP_NEXT = "dev.dioxus.main.action.PIP_NEXT"
        private const val REQ_POST_NOTIFICATIONS = 4001
        private const val YOUTUBE_COOKIE_URL = "https://www.youtube.com"
        private const val GOOGLE_LOGIN_URL =
            "https://accounts.google.com/AccountChooser?service=youtube&continue=https%3A%2F%2Fwww.youtube.com%2Fsignin%3Faction_handle_signin%3Dtrue%26app%3Ddesktop%26next%3Dhttps%253A%252F%252Fwww.youtube.com%252F"
    }
}
