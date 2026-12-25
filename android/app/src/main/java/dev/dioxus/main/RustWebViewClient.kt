// Copyright 2020-2023 Tauri Programme within The Commons Conservancy
// SPDX-License-Identifier: Apache-2.0
// SPDX-License-Identifier: MIT

package dev.dioxus.main

import android.net.Uri
import android.webkit.*
import android.content.Context
import android.graphics.Bitmap
import android.os.Handler
import android.os.Looper
import androidx.webkit.WebViewAssetLoader
import java.util.Collections
import java.util.LinkedHashMap

class RustWebViewClient(context: Context): WebViewClient() {
    private val interceptedState: MutableMap<String, Boolean> = Collections.synchronizedMap(
        object : LinkedHashMap<String, Boolean>(64, 0.75f, true) {
            override fun removeEldestEntry(
                eldest: MutableMap.MutableEntry<String, Boolean>?
            ): Boolean = size > 128
        }
    )
    @Volatile
    var currentUrl: String = "about:blank"
    @Volatile
    private var lastInterceptedUrl: Uri? = null
    @Volatile
    private var pendingUrlRedirect: String? = null

    private val assetLoader = WebViewAssetLoader.Builder()
        .setDomain(assetLoaderDomain())
        .addPathHandler("/", WebViewAssetLoader.AssetsPathHandler(context))
        .build()

    override fun shouldInterceptRequest(
        view: WebView,
        request: WebResourceRequest
    ): WebResourceResponse? {
        pendingUrlRedirect?.let { redirectUrl ->
            pendingUrlRedirect = null
            Handler(Looper.getMainLooper()).post {
                view.loadUrl(redirectUrl)
            }
            return null
        }

        if (request.isForMainFrame) {
            lastInterceptedUrl = request.url
        }
        return if (withAssetLoader()) {
            assetLoader.shouldInterceptRequest(request.url)
        } else {
            if (!request.isForMainFrame) {
                val host = request.url?.host?.lowercase(java.util.Locale.ROOT)
                if (host != null &&
                    host != "dioxus.localhost" &&
                    host != "wry.localhost" &&
                    (host == "127.0.0.1" ||
                        host == "localhost" ||
                        host.endsWith(".ytimg.com") ||
                        host.endsWith(".ggpht.com") ||
                        host.endsWith(".googleusercontent.com") ||
                        host.endsWith(".googlevideo.com"))
                ) {
                    return null
                }
            }
            val rustWebview = view as RustWebView
            val response = handleRequest(rustWebview.id, request, rustWebview.isDocumentStartScriptEnabled)
            if (request.isForMainFrame) {
                interceptedState[request.url.toString()] = response != null
            }
            return response
        }
    }

    override fun shouldOverrideUrlLoading(
        view: WebView,
        request: WebResourceRequest
    ): Boolean {
        return shouldOverride(request.url.toString())
    }

    override fun onPageStarted(view: WebView, url: String, favicon: Bitmap?) {
        currentUrl = url
        if (interceptedState[url] == false) {
            val webView = view as RustWebView
            for (script in webView.initScripts) {
                view.evaluateJavascript(script, null)
            }
        }
        return onPageLoading(url)
    }

    override fun onPageFinished(view: WebView, url: String) {
        onPageLoaded(url)
    }

    override fun onReceivedError(
        view: WebView,
        request: WebResourceRequest,
        error: WebResourceError
    ) {
        if (error.errorCode == ERROR_CONNECT && request.isForMainFrame && request.url != lastInterceptedUrl) {
            view.stopLoading()
            view.loadUrl(request.url.toString())
            pendingUrlRedirect = request.url.toString()
        } else {
            super.onReceivedError(view, request, error)
        }
    }

    override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
        android.util.Log.e(
            "YouTubeRust",
            "WebView renderer process gone (didCrash=${detail.didCrash()}, priority=${detail.rendererPriorityAtExit()})"
        )
        MediaPlaybackService.stopIfRunning(view.context)
        return false
    }

    companion object {
        init {
            System.loadLibrary("yt_app")
        }
    }

    private external fun assetLoaderDomain(): String
    private external fun withAssetLoader(): Boolean
    private external fun handleRequest(webviewId: String, request: WebResourceRequest, isDocumentStartScriptEnabled: Boolean): WebResourceResponse?
    private external fun shouldOverride(url: String): Boolean
    private external fun onPageLoading(url: String)
    private external fun onPageLoaded(url: String)
}
