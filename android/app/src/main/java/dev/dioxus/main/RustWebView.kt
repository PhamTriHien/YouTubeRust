// Copyright 2020-2023 Tauri Programme within The Commons Conservancy
// SPDX-License-Identifier: Apache-2.0
// SPDX-License-Identifier: MIT

@file:Suppress("unused", "SetJavaScriptEnabled")

package dev.dioxus.main

import android.annotation.SuppressLint
import android.content.Context
import android.content.res.Configuration
import android.os.Build
import android.webkit.*
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import kotlin.collections.Map
import kotlin.math.roundToInt

@SuppressLint("RestrictedApi")
class RustWebView(context: Context, val initScripts: Array<String>, val id: String): WebView(context) {
    val isDocumentStartScriptEnabled: Boolean
    private var realWindowVisibility: Int = android.view.View.VISIBLE

    init {
        settings.javaScriptEnabled = true
        settings.domStorageEnabled = true
        settings.setGeolocationEnabled(true)
        settings.databaseEnabled = true
        settings.mediaPlaybackRequiresUserGesture = false
        settings.javaScriptCanOpenWindowsAutomatically = true
        settings.useWideViewPort = true
        settings.loadWithOverviewMode = true
        applySystemFontScale(context.resources.configuration)

        if (WebViewFeature.isFeatureSupported(WebViewFeature.DOCUMENT_START_SCRIPT)) {
            isDocumentStartScriptEnabled = true
            for (script in initScripts) {
                WebViewCompat.addDocumentStartJavaScript(this, script, setOf("*"))
            }
        } else {
            isDocumentStartScriptEnabled = false
        }
    }

    fun loadUrlMainThread(url: String) {
        post {
          loadUrl(url)
        }
    }

    fun loadUrlMainThread(url: String, additionalHttpHeaders: Map<String, String>) {
        post {
          loadUrl(url, additionalHttpHeaders)
        }
    }

    override fun loadUrl(url: String) {
        if (!shouldOverride(url)) {
            super.loadUrl(url)
        }
    }

    override fun loadUrl(url: String, additionalHttpHeaders: Map<String, String>) {
        if (!shouldOverride(url)) {
            super.loadUrl(url, additionalHttpHeaders)
        }
    }

    fun loadHTMLMainThread(html: String) {
        post {
          super.loadData(html, "text/html", null)
        }
    }

    fun evalScript(id: Int, script: String) {
        post {
            super.evaluateJavascript(script) { result ->
                onEval(id, result)
            }
        }
    }

    fun clearAllBrowsingData() {
        try {
            super.getContext().deleteDatabase("webviewCache.db")
            super.getContext().deleteDatabase("webview.db")
            super.clearCache(true)
            super.clearHistory()
            super.clearFormData()
        } catch (ex: Exception) {
            Logger.error("Unable to clear browsing data: " + ex.message)
        }
    }

    fun getCookies(url: String): String {
        val cookieManager = CookieManager.getInstance()
        return cookieManager.getCookie(url)
    }

    fun applySystemFontScale(config: Configuration = context.resources.configuration) {
        val widthDp = config.screenWidthDp
        val maxZoom = when {
            widthDp in 1..360 -> 100
            widthDp in 361..410 -> 108
            else -> 120
        }
        val zoom = (config.fontScale * 100f).roundToInt().coerceIn(85, maxZoom)
        if (settings.textZoom != zoom) {
            settings.textZoom = zoom
        }
    }

    override fun onWindowVisibilityChanged(visibility: Int) {
        realWindowVisibility = visibility
        if (visibility != android.view.View.VISIBLE && MainActivity.keepBackgroundAlive) {
            super.onWindowVisibilityChanged(android.view.View.VISIBLE)
            return
        }
        super.onWindowVisibilityChanged(visibility)
    }

    fun syncBackgroundVisibility(keepAlive: Boolean) {
        if (realWindowVisibility != android.view.View.VISIBLE) {
            super.onWindowVisibilityChanged(
                if (keepAlive) android.view.View.VISIBLE else realWindowVisibility
            )
        }
    }

    fun setPlaybackRendererPinned(pinned: Boolean) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            setRendererPriorityPolicy(WebView.RENDERER_PRIORITY_IMPORTANT, !pinned)
        }
    }

    private external fun shouldOverride(url: String): Boolean
    private external fun onEval(id: Int, result: String)
}
