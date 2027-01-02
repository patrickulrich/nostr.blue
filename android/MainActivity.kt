package dev.dioxus.main

import android.app.Activity
import android.app.KeyguardManager
import android.content.ContentResolver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.Message
import android.util.Log
import android.util.Base64
import android.util.Base64InputStream
import android.view.View
import android.view.ViewTreeObserver
import android.view.WindowManager
import androidx.lifecycle.Lifecycle
import androidx.activity.OnBackPressedCallback
import androidx.activity.result.ActivityResult
import androidx.activity.result.ActivityResultLauncher
import androidx.activity.result.IntentSenderRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.ContextCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.webkit.ProxyConfig
import androidx.webkit.ProxyController
import androidx.webkit.WebViewFeature
import java.io.File
import java.io.ByteArrayInputStream
import java.io.IOException
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PictureInPictureParams
import android.app.RemoteAction
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.IntentFilter
import android.graphics.Bitmap
import android.graphics.drawable.Icon
import android.util.Rational
import android.webkit.ConsoleMessage
import android.webkit.GeolocationPermissions
import android.webkit.JsPromptResult
import android.webkit.JsResult
import android.webkit.PermissionRequest
import android.webkit.ValueCallback
import android.webkit.WebChromeClient
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebView
import android.webkit.WebViewClient

import java.util.Locale
import java.util.UUID
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.security.KeyStore
import java.security.MessageDigest
import java.security.SecureRandom
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import org.json.JSONArray
import com.nostr.blue.R
import okhttp3.Credentials
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.MultipartBody
import okhttp3.RequestBody.Companion.toRequestBody

typealias BuildConfig = com.nostr.blue.BuildConfig

/**
 * NIP-55 Android Signer Bridge
 *
 * Provides JNI-callable static methods for Rust to communicate with
 * external Nostr signer apps (e.g. Amber) via Android ContentResolver
 * and Intent-based approval flows.
 *
 * Protocol reference: https://github.com/nostr-protocol/nips/blob/master/55.md
 */
class MainActivity : WryActivity() {

    // Disable WryActivity's default `onKeyDown(KEYCODE_BACK)` handler which
    // bypasses `onBackPressedDispatcher` (breaking overlay dismissal) and reads
    // `lateinit var mWebView` before `setWebView()` runs.
    override val handleBackNavigation: Boolean = false

    private val backPressedCallback = object : OnBackPressedCallback(true) {
        override fun handleOnBackPressed() {
            handleAndroidBackPressed()
        }
    }

    private var attachedWebView: WebView? = null
    @Volatile
    private var lastInsetTopPx: Int = 0
    @Volatile
    private var lastInsetBottomPx: Int = 0
    @Volatile
    private var lastInsetLeftPx: Int = 0
    @Volatile
    private var lastInsetRightPx: Int = 0

    private fun updateInsetsFromCompat(windowInsets: WindowInsetsCompat?) {
        if (windowInsets == null) return
        val bars = windowInsets.getInsets(
            WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout()
        )
        lastInsetTopPx = bars.top
        lastInsetBottomPx = bars.bottom
        lastInsetLeftPx = bars.left
        lastInsetRightPx = bars.right
    }

    private fun injectSafeAreaInsets(webView: WebView) {
        val density = resources.displayMetrics.density.coerceAtLeast(1f)
        val topPx = lastInsetTopPx
        val bottomPx = lastInsetBottomPx
        val leftPx = lastInsetLeftPx
        val rightPx = lastInsetRightPx
        val js = """
            (function() {
              var root = document.documentElement;
              if (!root) return;
              var dpr = (window.devicePixelRatio && window.devicePixelRatio > 0) ? window.devicePixelRatio : $density;
              var top = Math.max(0, Math.round(($topPx / dpr) * 100) / 100);
              var bottom = Math.max(0, Math.round(($bottomPx / dpr) * 100) / 100);
              var left = Math.max(0, Math.round(($leftPx / dpr) * 100) / 100);
              var right = Math.max(0, Math.round(($rightPx / dpr) * 100) / 100);
              root.style.setProperty('--safe-area-top', 'max(env(safe-area-inset-top, 0px), ' + top + 'px)');
              root.style.setProperty('--safe-area-bottom', 'max(env(safe-area-inset-bottom, 0px), ' + bottom + 'px)');
              root.style.setProperty('--safe-area-left', 'max(env(safe-area-inset-left, 0px), ' + left + 'px)');
              root.style.setProperty('--safe-area-right', 'max(env(safe-area-inset-right, 0px), ' + right + 'px)');
            })();
        """.trimIndent()
        webView.post {
            webView.evaluateJavascript(js, null)
        }
    }

    private fun syncSafeAreaInsets(webView: WebView) {
        updateInsetsFromCompat(ViewCompat.getRootWindowInsets(webView))
        injectSafeAreaInsets(webView)
        syncAppliedTheme(webView)
    }

    private fun injectThemeToWebView(webView: WebView, isDark: Boolean) {
        val darkJs = if (isDark) "true" else "false"
        val scheme = if (isDark) "dark" else "light"
        val js = """
            (function() {
              var root = document.documentElement;
              if (!root) return;
              root.classList.toggle('dark', $darkJs);
              root.style.colorScheme = '$scheme';
            })();
        """.trimIndent()
        webView.post {
            webView.evaluateJavascript(js, null)
        }
    }

    private fun syncAppliedTheme(webView: WebView) {
        val isDark = lastAppliedThemeDark ?: return
        injectThemeToWebView(webView, isDark)
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        val isDark = isUiModeNight(newConfig)
        try {
            notifySystemThemeChanged(isDark)
        } catch (_: UnsatisfiedLinkError) {}
    }

    override fun onWebViewCreate(webView: WebView) {
        super.onWebViewCreate(webView)
        attachedWebView = webView
        ViewCompat.setOnApplyWindowInsetsListener(webView) { _, windowInsets ->
            updateInsetsFromCompat(windowInsets)
            injectSafeAreaInsets(webView)
            // Return unmodified so IME (soft keyboard) and WebView inset handling continue normally.
            windowInsets
        }
        // WRY calls `activity.setWebView(webView)` just before attaching
        // `RustWebViewClient` on the same UI-thread turn; posting once lets us
        // wrap `RustWebViewClient` without replacing `Ipc`'s reference to it.
        webView.post {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                val current = webView.webViewClient
                if (current !is NsiteSubframeWebViewClient) {
                    webView.webViewClient = NsiteSubframeWebViewClient(current) { view ->
                        syncSafeAreaInsets(view)
                    }
                }
                val currentChrome = webView.webChromeClient
                if (currentChrome != null && currentChrome !is OriginGuardedWebChromeClient) {
                    webView.webChromeClient = OriginGuardedWebChromeClient(currentChrome, this)
                }
            }
            ViewCompat.requestApplyInsets(webView)
            syncSafeAreaInsets(webView)
        }
    }

    /**
     * Delegating WebViewClient that prevents Dioxus's `https://` navigation
     * handler from hijacking in-site `<a href>` navigations inside sandboxed
     * NIP-5A/5D nsite iframes (`https://nsite.s-<32hex>.localhost/...` or
     * legacy `https://nsite.localhost/s-<32hex>/...`) into an external browser.
     */
    private class NsiteSubframeWebViewClient(
        private val delegate: WebViewClient,
        private val onMainFrameInsetsSync: (WebView) -> Unit,
    ) : WebViewClient() {
        override fun shouldInterceptRequest(
            view: WebView,
            request: WebResourceRequest,
        ): WebResourceResponse? = delegate.shouldInterceptRequest(view, request)

        override fun shouldOverrideUrlLoading(
            view: WebView,
            request: WebResourceRequest,
        ): Boolean {
            if (!request.isForMainFrame && isNsiteSubframeUrl(request.url)) {
                return false
            }
            return delegate.shouldOverrideUrlLoading(view, request)
        }

        override fun onPageStarted(view: WebView?, url: String?, favicon: Bitmap?) {
            if (view != null && url != null) {
                delegate.onPageStarted(view, url, favicon)
                onMainFrameInsetsSync(view)
            }
        }

        override fun onPageFinished(view: WebView?, url: String?) {
            if (view != null && url != null) {
                delegate.onPageFinished(view, url)
                onMainFrameInsetsSync(view)
            }
        }

        override fun onReceivedError(
            view: WebView?,
            request: WebResourceRequest?,
            error: WebResourceError?,
        ) {
            if (view != null && request != null && error != null) {
                delegate.onReceivedError(view, request, error)
            }
        }
    }

    /**
     * Delegating [WebChromeClient] wrapping wry's `RustWebChromeClient` so
     * file chooser, geolocation, console logging, JS dialogs, custom views,
     * and title callbacks continue working identically, while strictly gating
     * `RESOURCE_AUDIO_CAPTURE` / `RESOURCE_VIDEO_CAPTURE` WebView permission
     * grants to trusted first-party app origins (`https://dioxus.localhost` /
     * `http://dioxus.localhost`) and immediately denying sandboxed nsite or
     * external origins.
     */
    private class OriginGuardedWebChromeClient(
        private val delegate: WebChromeClient,
        private val activity: MainActivity,
    ) : WebChromeClient() {
        override fun onPermissionRequest(request: PermissionRequest?) {
            if (request == null) return
            val origin = request.origin
            if (!isTrustedAppOrigin(origin)) {
                Log.w(TAG, "Denied WebView media permission request from untrusted origin: $origin")
                request.deny()
                return
            }
            val resources = request.resources ?: emptyArray()
            val mediaResources = resources.filter {
                it == PermissionRequest.RESOURCE_AUDIO_CAPTURE ||
                    it == PermissionRequest.RESOURCE_VIDEO_CAPTURE
            }.toTypedArray()
            if (mediaResources.isEmpty()) {
                Log.w(TAG, "Denied non-media WebView permission request from $origin")
                request.deny()
                return
            }
            val needsAudio = PermissionRequest.RESOURCE_AUDIO_CAPTURE in mediaResources
            val needsVideo = PermissionRequest.RESOURCE_VIDEO_CAPTURE in mediaResources
            val hasAudio = !needsAudio || ContextCompat.checkSelfPermission(
                activity,
                android.Manifest.permission.RECORD_AUDIO,
            ) == PackageManager.PERMISSION_GRANTED
            val hasVideo = !needsVideo || ContextCompat.checkSelfPermission(
                activity,
                android.Manifest.permission.CAMERA,
            ) == PackageManager.PERMISSION_GRANTED
            if (hasAudio && hasVideo) {
                request.grant(mediaResources)
            } else {
                // Delegate to wry's RustWebChromeClient so its registered runtime
                // permission launcher prompts cleanly for RECORD_AUDIO / CAMERA.
                delegate.onPermissionRequest(request)
            }
        }

        override fun onPermissionRequestCanceled(request: PermissionRequest?) {
            delegate.onPermissionRequestCanceled(request)
        }

        override fun onShowFileChooser(
            webView: WebView?,
            filePathCallback: ValueCallback<Array<Uri>>?,
            fileChooserParams: FileChooserParams?,
        ): Boolean {
            if (webView == null || filePathCallback == null || fileChooserParams == null) {
                return false
            }
            return delegate.onShowFileChooser(webView, filePathCallback, fileChooserParams)
        }

        override fun onGeolocationPermissionsShowPrompt(
            origin: String?,
            callback: GeolocationPermissions.Callback?,
        ) {
            if (origin == null || callback == null) return
            if (!isTrustedAppOrigin(Uri.parse(origin))) {
                Log.w(TAG, "Denied geolocation permission request from untrusted origin: $origin")
                callback.invoke(origin, false, false)
                return
            }
            delegate.onGeolocationPermissionsShowPrompt(origin, callback)
        }

        override fun onGeolocationPermissionsHidePrompt() {
            delegate.onGeolocationPermissionsHidePrompt()
        }

        override fun onConsoleMessage(consoleMessage: ConsoleMessage?): Boolean {
            if (consoleMessage == null) return false
            return delegate.onConsoleMessage(consoleMessage)
        }

        override fun onProgressChanged(view: WebView?, newProgress: Int) {
            delegate.onProgressChanged(view, newProgress)
        }

        override fun onReceivedTitle(view: WebView?, title: String?) {
            if (view != null && title != null) {
                delegate.onReceivedTitle(view, title)
            }
        }

        override fun onReceivedIcon(view: WebView?, icon: Bitmap?) {
            delegate.onReceivedIcon(view, icon)
        }

        override fun onReceivedTouchIconUrl(view: WebView?, url: String?, precomposed: Boolean) {
            delegate.onReceivedTouchIconUrl(view, url, precomposed)
        }

        override fun onShowCustomView(view: View?, callback: CustomViewCallback?) {
            if (view != null && callback != null) {
                delegate.onShowCustomView(view, callback)
            }
        }

        override fun onHideCustomView() {
            delegate.onHideCustomView()
        }

        override fun onJsAlert(
            view: WebView?,
            url: String?,
            message: String?,
            result: JsResult?,
        ): Boolean {
            if (view == null || url == null || message == null || result == null) {
                return false
            }
            return delegate.onJsAlert(view, url, message, result)
        }

        override fun onJsConfirm(
            view: WebView?,
            url: String?,
            message: String?,
            result: JsResult?,
        ): Boolean {
            if (view == null || url == null || message == null || result == null) {
                return false
            }
            return delegate.onJsConfirm(view, url, message, result)
        }

        override fun onJsPrompt(
            view: WebView?,
            url: String?,
            message: String?,
            defaultValue: String?,
            result: JsPromptResult?,
        ): Boolean {
            if (view == null || url == null || message == null || defaultValue == null || result == null) {
                return false
            }
            return delegate.onJsPrompt(view, url, message, defaultValue, result)
        }

        override fun onJsBeforeUnload(
            view: WebView?,
            url: String?,
            message: String?,
            result: JsResult?,
        ): Boolean = delegate.onJsBeforeUnload(view, url, message, result)

        override fun onCreateWindow(
            view: WebView?,
            isDialog: Boolean,
            isUserGesture: Boolean,
            resultMsg: Message?,
        ): Boolean = delegate.onCreateWindow(view, isDialog, isUserGesture, resultMsg)

        override fun onRequestFocus(view: WebView?) {
            delegate.onRequestFocus(view)
        }

        override fun onCloseWindow(window: WebView?) {
            delegate.onCloseWindow(window)
        }

        override fun getDefaultVideoPoster(): Bitmap? = delegate.defaultVideoPoster

        override fun getVideoLoadingProgressView(): View? = delegate.videoLoadingProgressView

        override fun getVisitedHistory(callback: ValueCallback<Array<String>>?) {
            delegate.getVisitedHistory(callback)
        }
    }

    // Property initializer — registered before STARTED state, safe for AndroidX lifecycle
    private val signerLauncher: ActivityResultLauncher<Intent> = registerForActivityResult(
        ActivityResultContracts.StartActivityForResult()
    ) { result ->
        synchronized(lock) {
            try {
                Log.d(TAG, "Signer activity result: resultCode=${result.resultCode}")
                val requestType = activeSignerRequest
                if (result.resultCode == Activity.RESULT_OK) {
                    if (requestType == REQUEST_LOGIN) {
                        val pubkey = result.data?.getStringExtra("result")
                        val pkg = result.data?.getStringExtra("package")
                        val maskedPubkey =
                            pubkey?.let { if (it.length > 8) "...${it.takeLast(4)}" else it }
                        Log.d(TAG, "Signer approved: pubkey=$maskedPubkey, package=$pkg")
                        when {
                            pubkey.isNullOrBlank() -> {
                                intentError = "Signer approval returned without a pubkey"
                                Log.e(TAG, "Signer approval missing pubkey for package=$pkg")
                            }
                            pkg.isNullOrBlank() -> {
                                intentError = "Signer approval returned without a package name"
                                Log.e(TAG, "Signer approval missing package for pubkey=$maskedPubkey")
                            }
                            else -> {
                                try {
                                    val validationError = validateSignerPackage(this@MainActivity, pkg)
                                    if (validationError != null) {
                                        intentError = validationError
                                        Log.e(
                                            TAG,
                                            "Signer approval package validation failed for package=$pkg: $validationError"
                                        )
                                    } else if (launchedSignerPackage != null && launchedSignerPackage != pkg) {
                                        intentError = "Signer approval returned mismatched package"
                                        Log.e(
                                            TAG,
                                            "Signer approval package mismatch: launched=$launchedSignerPackage returned=$pkg"
                                        )
                                    } else {
                                        pendingPubkey = pubkey
                                        pendingPackage = pkg
                                        intentError = null
                                    }
                                } catch (e: Exception) {
                                    val validationError =
                                        e.message ?: "Signer approval package validation failed"
                                    intentError = validationError
                                    Log.e(
                                        TAG,
                                        "Signer approval package validation threw for package=$pkg: $validationError",
                                        e
                                    )
                                }
                            }
                        }
                    } else {
                        val returnedPackage = result.data?.getStringExtra("package")
                        if (launchedSignerPackage != null && returnedPackage != null && launchedSignerPackage != returnedPackage) {
                            pendingOperationResult = null
                            pendingOperationEvent = null
                            pendingOperationPackage = null
                            pendingOperationRejected = null
                            pendingOperationNonce = null
                            intentError = "Signer operation returned mismatched package"
                            Log.e(
                                TAG,
                                "Signer operation package mismatch: launched=$launchedSignerPackage returned=$returnedPackage"
                            )
                        } else {
                            val rawResultsJson = result.data?.getStringExtra("results")
                            var matchedResult: String? = null
                            var matchedEvent: String? = null
                            var matchedRejected: Boolean? = null
                            var matchedId: String? = null
                            if (!rawResultsJson.isNullOrBlank()) {
                                try {
                                    val arr = JSONArray(rawResultsJson)
                                    for (i in 0 until arr.length()) {
                                        val obj = arr.optJSONObject(i) ?: continue
                                        val itemId = obj.optString("id", "").takeIf { it.isNotEmpty() }
                                        if (launchedOperationNonce == null || itemId == launchedOperationNonce) {
                                            matchedId = itemId
                                            matchedResult = obj.optString("result", "").takeIf { it.isNotEmpty() }
                                                ?: if (requestType == REQUEST_SIGN_PSBT) {
                                                    obj.optString("signature", "").takeIf { it.isNotEmpty() }
                                                } else {
                                                    null
                                                }
                                            matchedEvent = obj.optString("event", "").takeIf { it.isNotEmpty() }
                                            if (obj.has("rejected")) {
                                                matchedRejected = obj.optBoolean("rejected", false)
                                            }
                                            break
                                        }
                                    }
                                } catch (e: Exception) {
                                    Log.w(TAG, "Failed to parse NIP-55 batched results JSON: ${e.message}")
                                }
                            }
                            val unmatchedBatch = !rawResultsJson.isNullOrBlank()
                                && launchedOperationNonce != null
                                && matchedId == null
                            val echoedNonce = matchedId
                                ?: result.data?.getStringExtra("nb_nonce")?.takeIf { it.isNotEmpty() }
                                ?: result.data?.getStringExtra("id")?.takeIf { it.isNotEmpty() }
                            pendingOperationResult = if (unmatchedBatch) {
                                null
                            } else {
                                matchedResult
                                    ?: result.data?.getStringExtra("result")
                                        ?.takeIf { it.isNotEmpty() || requestType != REQUEST_SIGN_PSBT }
                                    ?: if (requestType == REQUEST_SIGN_PSBT) {
                                        result.data?.getStringExtra("signature")?.takeIf { it.isNotEmpty() }
                                    } else {
                                        null
                                    }
                            }
                            pendingOperationEvent = if (unmatchedBatch) {
                                null
                            } else {
                                matchedEvent ?: result.data?.getStringExtra("event")
                            }
                            pendingOperationPackage = returnedPackage
                            pendingOperationRejected = if (unmatchedBatch) {
                                null
                            } else {
                                matchedRejected ?: if (result.data?.extras?.containsKey("rejected") == true) {
                                    result.data?.getBooleanExtra("rejected", false)
                                } else {
                                    null
                                }
                            }
                            pendingOperationNonce = if (unmatchedBatch) null else echoedNonce
                            intentError = if (unmatchedBatch) {
                                "NIP-55 batched response did not contain matching request id"
                            } else {
                                null
                            }
                            Log.d(
                                TAG,
                                "Signer operation completed: request=$requestType package=${pendingOperationPackage} hasEvent=${pendingOperationEvent != null} hasResult=${pendingOperationResult != null} rejected=$pendingOperationRejected"
                            )
                        }
                    }
                } else {
                    val errorMsg = "User rejected or cancelled (resultCode=${result.resultCode})"
                    Log.w(TAG, errorMsg)
                    pendingPubkey = null
                    pendingPackage = null
                    pendingOperationResult = null
                    pendingOperationEvent = null
                    pendingOperationPackage = null
                    pendingOperationRejected = null
                    pendingOperationNonce = null
                    intentError = errorMsg
                }
            } finally {
                activeSignerRequest = null
                launchedOperationNonce = null
                intentInFlight = false
            }
        }
    }

    // File picker launcher - must be instance property registered before STARTED
    private val filePickerLauncher = registerForActivityResult(
        ActivityResultContracts.OpenDocument()
    ) { uri ->
        Log.d(TAG, "File picker result: uri=$uri")
        if (uri == null) {
            synchronized(lock) {
                filePickError = "No file selected"
                filePickInFlight = false
            }
            return@registerForActivityResult
        }
        val mimeType = contentResolver.getType(uri) ?: "application/octet-stream"
        val resolver = contentResolver
        try {
            Thread {
                processPickedContent(uri, mimeType, "file", resolver)
            }.start()
        } catch (e: Exception) {
            synchronized(lock) {
                filePickError = e.message ?: "Failed to process selected file"
                filePickInFlight = false
            }
            Log.e(TAG, "Failed to start file processing thread", e)
        }
    }

    // Image picker launcher - must be instance property registered before STARTED
    private val imagePickerLauncher = registerForActivityResult(
        ActivityResultContracts.GetContent()
    ) { uri ->
        Log.d(TAG, "Image picker result: uri=$uri")
        if (uri == null) {
            synchronized(lock) {
                filePickError = "No image selected"
                filePickInFlight = false
            }
            return@registerForActivityResult
        }
        val mimeType = contentResolver.getType(uri) ?: "image/*"
        val resolver = contentResolver
        try {
            Thread {
                processPickedContent(uri, mimeType, "image", resolver)
            }.start()
        } catch (e: Exception) {
            synchronized(lock) {
                filePickError = e.message ?: "Failed to process selected image"
                filePickInFlight = false
            }
            Log.e(TAG, "Failed to start image processing thread", e)
        }
    }

    // Google Drive OAuth consent resolution launcher - registered before STARTED
    // Used by the `playstore` flavor CloudAuthBridge; harmless no-op on `mobile`.
    private val driveAuthLauncher: ActivityResultLauncher<IntentSenderRequest> =
        registerForActivityResult(ActivityResultContracts.StartIntentSenderForResult()) { result ->
            CloudAuthBridge.onAuthIntentResult(result)
        }

    internal fun launchDriveConsentIntent(request: IntentSenderRequest) {
        driveAuthLauncher.launch(request)
    }

    // Note: `instance` can be briefly null during Activity recreation (e.g., config
    // changes). Callers like launchGetPublicKey() return "no_instance" so Rust callers
    // should retry or handle gracefully.
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (savedInstanceState == null) {
            cleanupTempShareFiles(cacheDir, TEMP_FILE_PRESERVE_MILLIS)
            IncomingIntentBridge.cleanupStaleBatches(cacheDir)
        }
        onBackPressedDispatcher.addCallback(this, backPressedCallback)
        val filter = IntentFilter().apply {
            addAction(ACTION_PIP_TOGGLE_MUTE)
            addAction(ACTION_PIP_LEAVE)
        }
        ContextCompat.registerReceiver(this, pipReceiver, filter, ContextCompat.RECEIVER_NOT_EXPORTED)
        synchronized(lock) {
            instance = this
            firstFrameDrawn = false
        }
        armFirstFrameWakeFlush()
        if (secureScreenEnabled) {
            window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        }
        BiometricLockHelper.setActiveActivity(this)
        val isLaunchFromHistory =
            ((intent?.flags ?: 0) and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0
        val hasSavedState = savedInstanceState != null
        val handledOAuthRedirect = CloudAuthBridge.handleOAuthRedirectIntent(
            intent = intent,
            isLaunchFromHistory = isLaunchFromHistory,
            hasSavedState = hasSavedState,
        )
        handleCallActionIntent(intent)
        handleNotificationIntent(intent)
        if (!handledOAuthRedirect) {
            handleScrupleDeepLinkIntent(
                intent = intent,
                isLaunchFromHistory = isLaunchFromHistory,
                hasSavedState = hasSavedState,
            )
            IncomingIntentBridge.handleIntent(
                activity = this,
                intent = intent,
                isLaunchFromHistory = isLaunchFromHistory,
                hasSavedState = hasSavedState,
            )
        }
        registerNetworkCallback()
        Log.d(TAG, "MainActivity created, instance stored")
    }

    private fun armFirstFrameWakeFlush() {
        val decor = window?.decorView
        if (decor == null) {
            flushFirstFrameDeferredWake()
            return
        }
        val listener = object : ViewTreeObserver.OnPreDrawListener {
            override fun onPreDraw(): Boolean {
                val observer = decor.viewTreeObserver
                if (observer.isAlive) {
                    observer.removeOnPreDrawListener(this)
                }
                decor.post { flushFirstFrameDeferredWake() }
                return true
            }
        }
        decor.viewTreeObserver.addOnPreDrawListener(listener)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        val isLaunchFromHistory =
            (intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0
        val handledOAuthRedirect = CloudAuthBridge.handleOAuthRedirectIntent(
            intent = intent,
            isLaunchFromHistory = isLaunchFromHistory,
            hasSavedState = false,
        )
        handleCallActionIntent(intent)
        handleNotificationIntent(intent)
        if (!handledOAuthRedirect) {
            handleScrupleDeepLinkIntent(
                intent = intent,
                isLaunchFromHistory = isLaunchFromHistory,
                hasSavedState = false,
            )
            IncomingIntentBridge.handleIntent(
                activity = this,
                intent = intent,
                isLaunchFromHistory = isLaunchFromHistory,
                hasSavedState = false,
            )
        }
    }

    private fun handleScrupleDeepLinkIntent(
        intent: Intent?,
        isLaunchFromHistory: Boolean = false,
        hasSavedState: Boolean = false,
    ) {
        if (!isFossFlavor()) return
        if (intent == null || isLaunchFromHistory || hasSavedState) return
        if ((intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0) return
        if (intent.action != Intent.ACTION_VIEW) return
        val data = intent.data ?: return
        val scheme = data.scheme?.lowercase(Locale.ROOT).orEmpty()
        if (scheme != "scruple" && scheme != "scash" && scheme != "scruple-ecash") return
        val rawUri = data.toString().trim()
        // Consume the deep-link intent immediately so configuration changes,
        // Activity recreation, or Android Recents relaunches never replay a
        // previously dispatched payment URI.
        intent.data = null
        intent.action = Intent.ACTION_MAIN
        val route = if (rawUri.isNotEmpty() && rawUri.length <= 4096) {
            val b64u = Base64.encodeToString(
                rawUri.toByteArray(Charsets.UTF_8),
                Base64.URL_SAFE or Base64.NO_PADDING or Base64.NO_WRAP,
            )
            "/scruplewallet?uri=b64u:$b64u"
        } else {
            "/scruplewallet"
        }
        synchronized(lock) {
            pendingNotificationRoute = route
        }
        try {
            notifyNotificationRoute(route)
        } catch (_: UnsatisfiedLinkError) {}
    }

    private fun handleCallActionIntent(intent: Intent?) {
        val action = intent?.getStringExtra(EXTRA_CALL_ACTION)?.trim()
        val callId = intent?.getStringExtra(EXTRA_CALL_ID)?.trim().orEmpty()
        val token = intent?.getStringExtra(EXTRA_CALL_ACTION_TOKEN)
        intent?.removeExtra(EXTRA_CALL_ACTION)
        intent?.removeExtra(EXTRA_CALL_ID)
        intent?.removeExtra(EXTRA_CALL_IS_VIDEO)
        intent?.removeExtra(EXTRA_CALL_ACTION_TOKEN)
        if (action.isNullOrEmpty() || token.isNullOrEmpty()) {
            return
        }
        val expectedToken = getOrCreateInternalRouteToken(applicationContext)
        val tokenValid = MessageDigest.isEqual(
            token.toByteArray(Charsets.UTF_8),
            expectedToken.toByteArray(Charsets.UTF_8),
        )
        if (!tokenValid) {
            Log.w(TAG, "Rejected unauthenticated call action intent")
            return
        }
        when (action) {
            CallForegroundService.ACTION_ACCEPT_CALL -> {
                val privacyLocked = try {
                    BiometricLockHelper.isLockedForNotificationRedaction(applicationContext)
                } catch (_: Throwable) {
                    true
                }
                if (privacyLocked) {
                    // P0-25: Never auto-accept a call while Privacy Lock is active; open
                    // the locked app to `/dms` so the user unlocks before answering.
                    Log.i(TAG, "Blocked ACTION_ACCEPT_CALL while Privacy Lock is engaged")
                    CallForegroundService.stopRingtoneOnly()
                    synchronized(lock) {
                        pendingNotificationRoute = "/dms"
                    }
                    try {
                        notifyNotificationRoute("/dms")
                    } catch (_: UnsatisfiedLinkError) {}
                    return
                }
                CallForegroundService.stopRingtoneOnly()
                dispatchNativeCallAction("accept", callId)
            }
            CallForegroundService.ACTION_DECLINE -> {
                dispatchNativeCallAction("decline", callId)
                notifyNativeCallEnded(applicationContext)
            }
            CallForegroundService.ACTION_END -> {
                dispatchNativeCallAction("hangup", callId)
                notifyNativeCallEnded(applicationContext)
            }
        }
    }

    private fun handleNotificationIntent(intent: Intent?) {
        val route = intent?.getStringExtra(EXTRA_INTERNAL_ROUTE)?.trim()
        val token = intent?.getStringExtra(EXTRA_INTERNAL_ROUTE_TOKEN)
        intent?.removeExtra(EXTRA_INTERNAL_ROUTE)
        intent?.removeExtra(EXTRA_INTERNAL_ROUTE_TOKEN)
        if (route.isNullOrEmpty() || token.isNullOrEmpty()) {
            return
        }
        val expectedToken = getOrCreateInternalRouteToken(applicationContext)
        val tokenValid = MessageDigest.isEqual(
            token.toByteArray(Charsets.UTF_8),
            expectedToken.toByteArray(Charsets.UTF_8)
        )
        if (!tokenValid || !isSafeInternalRoute(route)) {
            Log.w(TAG, "Rejected unauthenticated or invalid internal route intent")
            return
        }
        synchronized(lock) {
            pendingNotificationRoute = route
        }
        try {
            notifyNotificationRoute(route)
        } catch (_: UnsatisfiedLinkError) {}
    }

    override fun onStart() {
        super.onStart()
        isActivityForeground = true
        attachedWebView?.let { webView ->
            ViewCompat.requestApplyInsets(webView)
            syncSafeAreaInsets(webView)
        }
        try {
            notifyAppForegroundChanged(true)
        } catch (_: UnsatisfiedLinkError) {}
    }

    override fun onResume() {
        super.onResume()
        CloudAuthBridge.onActivityResumed()
    }

    override fun onPause() {
        CloudAuthBridge.onActivityPaused()
        super.onPause()
    }

    override fun onStop() {
        isActivityForeground = false
        try {
            notifyAppForegroundChanged(false)
        } catch (_: UnsatisfiedLinkError) {}
        super.onStop()
    }

    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        try {
            notifyTrimMemory(level)
        } catch (_: UnsatisfiedLinkError) {}
    }

    override fun onDestroy() {
        unregisterNetworkCallback()
        attachedWebView?.let { ViewCompat.setOnApplyWindowInsetsListener(it, null) }
        attachedWebView = null
        try {
            window?.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        } catch (_: Exception) {}
        TextToSpeechBridge.shutdown()
        BiometricLockHelper.clearActiveActivity(this)
        synchronized(lock) {
            if (instance === this) {
                instance = null
                isActivityForeground = false
                firstFrameDrawn = false
            }
        }
        CloudAuthBridge.onDestroy()
        try {
            unregisterReceiver(pipReceiver)
        } catch (_: Exception) {}
        Log.d(TAG, "MainActivity destroyed, instance cleared")
        super.onDestroy()
    }

    private var connectivityManager: ConnectivityManager? = null
    private var networkCallback: ConnectivityManager.NetworkCallback? = null

    private fun pushNetworkSnapshot(cm: ConnectivityManager, network: Network?) {
        val caps = if (network != null) cm.getNetworkCapabilities(network) else null
        val online = caps != null && caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
        val metered = caps == null || !caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED)
        val handle = if (online && network != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
            network.networkHandle
        } else {
            0L
        }
        try {
            notifyNetworkStateChanged(online, handle, metered)
        } catch (_: UnsatisfiedLinkError) {}
    }

    private fun registerNetworkCallback() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.N) return
        try {
            val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager ?: return
            connectivityManager = cm
            pushNetworkSnapshot(cm, cm.activeNetwork)
            val cb = object : ConnectivityManager.NetworkCallback() {
                override fun onAvailable(network: Network) {
                    pushNetworkSnapshot(cm, network)
                }
                override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) {
                    pushNetworkSnapshot(cm, network)
                }
                override fun onLost(network: Network) {
                    pushNetworkSnapshot(cm, cm.activeNetwork)
                }
            }
            cm.registerDefaultNetworkCallback(cb)
            networkCallback = cb
        } catch (e: Exception) {
            Log.w(TAG, "Failed to register network callback: ${e.message}")
        }
    }

    private fun unregisterNetworkCallback() {
        try {
            val cm = connectivityManager
            val cb = networkCallback
            if (cm != null && cb != null) {
                cm.unregisterNetworkCallback(cb)
            }
        } catch (_: Exception) {}
        networkCallback = null
        connectivityManager = null
    }

    // region PIP (Picture-in-Picture) for Nests

    @Volatile
    var isNestActive: Boolean = false
        private set

    @Volatile
    var isCallActive: Boolean = false
        private set

    @Volatile
    var isCallVideo: Boolean = false
        private set

    @Volatile
    var isInPipMode: Boolean = false
        private set

    private val pipLock = Any()

    private fun setNestActive(active: Boolean) {
        synchronized(pipLock) { isNestActive = active }
    }

    internal fun setCallActive(active: Boolean, isVideo: Boolean) {
        synchronized(pipLock) {
            isCallActive = active
            isCallVideo = active && isVideo
        }
    }

    private val ACTION_PIP_TOGGLE_MUTE = "dev.dioxus.main.PIP_TOGGLE_MUTE"
    private val ACTION_PIP_LEAVE = "dev.dioxus.main.PIP_LEAVE"
    private val PIP_MUTE_REQ = 1001
    private val PIP_LEAVE_REQ = 1002

    private val pipReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            when (intent.action) {
                ACTION_PIP_TOGGLE_MUTE -> {
                    notifyPipMuteToggled()
                }
                ACTION_PIP_LEAVE -> {
                    val activity = synchronized(lock) { instance }
                    activity?.setNestActive(false)
                    nestServiceActive = false
                    try {
                        context.stopService(Intent(context, NestForegroundService::class.java))
                    } catch (e: Exception) {
                        Log.w(TAG, "Failed to stop NestForegroundService on leave", e)
                    }
                    notifyPipLeaveRequested()
                }
            }
        }
    }

    override fun onUserLeaveHint() {
        super.onUserLeaveHint()
        val (nestActive, callActive) = synchronized(pipLock) { Pair(isNestActive, isCallActive) }
        if (callActive) {
            enterCallPip()
        } else if (nestActive) {
            enterPip()
        }
    }

    override fun onPictureInPictureModeChanged(
        isInPictureInPictureMode: Boolean,
        newConfig: android.content.res.Configuration,
    ) {
        super.onPictureInPictureModeChanged(isInPictureInPictureMode, newConfig)
        synchronized(pipLock) { isInPipMode = isInPictureInPictureMode }
        notifyPipModeChanged(isInPictureInPictureMode)
    }

    private fun enterPip() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
        if (!packageManager.hasSystemFeature(PackageManager.FEATURE_PICTURE_IN_PICTURE)) return
        try {
            val params = buildPipParams()
            enterPictureInPictureMode(params)
        } catch (e: Exception) {
            Log.e(TAG, "Failed to enter PIP mode", e)
        }
    }

    private fun enterCallPip() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
        if (!packageManager.hasSystemFeature(PackageManager.FEATURE_PICTURE_IN_PICTURE)) return
        try {
            val aspect = if (isCallVideo) Rational(9, 16) else Rational(16, 9)
            val hangupIntent = Intent(this, CallForegroundService::class.java).apply {
                action = CallForegroundService.ACTION_END
                putExtra(CallForegroundService.EXTRA_FROM_NOTIFICATION, true)
            }
            val hangupPi = PendingIntent.getService(
                this,
                4205,
                hangupIntent,
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
            val hangupAction = RemoteAction(
                Icon.createWithResource(this, R.drawable.ic_call_end),
                "Hang up",
                "Hang up call",
                hangupPi,
            )
            val params = PictureInPictureParams.Builder()
                .setAspectRatio(aspect)
                .setActions(listOf(hangupAction))
                .build()
            enterPictureInPictureMode(params)
        } catch (e: Exception) {
            Log.e(TAG, "Failed to enter call PIP mode", e)
        }
    }

    private fun buildPipParams(): PictureInPictureParams {
        val builder = PictureInPictureParams.Builder()
            .setAspectRatio(Rational(16, 9))

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            builder.setActions(buildPipActions())
        }

        return builder.build()
    }

    private fun buildPipActions(): List<RemoteAction> {
        val muteIntent = PendingIntent.getBroadcast(
            this, PIP_MUTE_REQ,
            Intent(ACTION_PIP_TOGGLE_MUTE).setPackage(packageName),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val leaveIntent = PendingIntent.getBroadcast(
            this, PIP_LEAVE_REQ,
            Intent(ACTION_PIP_LEAVE).setPackage(packageName),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val muteIcon = Icon.createWithResource(this, R.drawable.ic_mic_off)
        val muteLabel = "Mute"
        val leaveIcon = Icon.createWithResource(this, R.drawable.ic_call_end)
        val leaveLabel = "Leave"
        return listOf(
            RemoteAction(muteIcon, muteLabel, muteLabel, muteIntent),
            RemoteAction(leaveIcon, leaveLabel, leaveLabel, leaveIntent),
        )
    }

    // endregion

    companion object {
        @JvmStatic
        external fun handleAndroidBackPressed()

        @JvmStatic
        external fun notifySystemThemeChanged(isDark: Boolean)

        @JvmStatic
        external fun notifyPipModeChanged(isInPip: Boolean)

        @JvmStatic
        external fun notifyPipMuteToggled()

        @JvmStatic
        external fun notifyPipLeaveRequested()

        @JvmStatic
        external fun notifyNetworkStateChanged(online: Boolean, networkHandle: Long, metered: Boolean)

        @JvmStatic
        external fun notifyAppForegroundChanged(inForeground: Boolean)

        @JvmStatic
        external fun notifyNotificationRoute(route: String)

        @JvmStatic
        external fun notifyTrimMemory(level: Int)

        @JvmStatic
        external fun notifyIncomingDeepLink(seq: Long, uri: String)

        @JvmStatic
        external fun notifyIncomingShare(seq: Long, payloadJson: String)

        @JvmStatic
        external fun notifyNativeCallAction(action: String, callId: String)

        private val pendingNativeCallActions = ArrayDeque<Pair<String, String>>()

        internal fun dispatchNativeCallAction(action: String, callId: String) {
            var delivered = false
            try {
                notifyNativeCallAction(action, callId)
                delivered = true
            } catch (_: UnsatisfiedLinkError) {}
            if (!delivered) {
                synchronized(lock) {
                    if (pendingNativeCallActions.size >= 32) {
                        pendingNativeCallActions.removeFirst()
                    }
                    pendingNativeCallActions.addLast(Pair(action, callId))
                }
            }
        }

        @JvmStatic
        fun takePendingNativeCallActions(): String {
            val items = synchronized(lock) {
                val copy = pendingNativeCallActions.toList()
                pendingNativeCallActions.clear()
                copy
            }
            val arr = JSONArray()
            for ((action, callId) in items) {
                val pair = JSONArray()
                pair.put(action)
                pair.put(callId)
                arr.put(pair)
            }
            return arr.toString()
        }

        private var pendingNotificationRoute: String? = null

        @JvmStatic
        fun takePendingNotificationRoute(): String? {
            synchronized(lock) {
                val r = pendingNotificationRoute
                pendingNotificationRoute = null
                return r
            }
        }

        @JvmStatic
        fun takePendingDeepLink(): String? = IncomingIntentBridge.takePendingDeepLink()

        @JvmStatic
        fun takePendingIncomingShare(): String? = IncomingIntentBridge.takePendingIncomingShare()

        @JvmStatic
        fun cleanupIncomingShareBatch(context: Context, batchId: String) {
            IncomingIntentBridge.cleanupBatch(context.cacheDir, batchId)
        }

        @JvmStatic
        fun getCacheDirPath(context: Context): String = context.cacheDir.absolutePath

        private const val TAG = "NIP55"
        private val lock = Any()

        // Java package identifier regex: segments of [A-Za-z_][A-Za-z0-9_]* separated by dots
        private val PACKAGE_NAME_REGEX = Regex("^[A-Za-z][A-Za-z0-9_]*(\\.[A-Za-z][A-Za-z0-9_]*)+$")

        @Volatile
        private var instance: MainActivity? = null

        @Volatile
        private var isActivityForeground: Boolean = false

        @Volatile
        private var nestServiceActive: Boolean = false

        @Volatile
        private var callServiceActive: Boolean = false

        @Volatile
        private var notificationRelayServiceActive: Boolean = false

        private fun isTrustedAppOrigin(origin: Uri?): Boolean {
            if (origin == null) return false
            val scheme = origin.scheme?.lowercase(Locale.ROOT) ?: return false
            if (scheme != "https" && scheme != "http") return false
            val host = origin.host?.lowercase(Locale.ROOT) ?: return false
            return host == "dioxus.localhost"
        }

        private fun isValidNsiteKey(key: String): Boolean {
            if (!key.startsWith("s-") || key.length != 34) return false
            for (i in 2 until key.length) {
                val c = key[i]
                val isHex = (c in '0'..'9') || (c in 'a'..'f') || (c in 'A'..'F')
                if (!isHex) return false
            }
            return true
        }

        private fun isNsiteSubframeUrl(uri: Uri?): Boolean {
            if (uri == null) return false
            if (!uri.scheme.equals("https", ignoreCase = true)) return false
            val host = uri.host?.lowercase(Locale.ROOT) ?: return false
            if (host.startsWith("nsite.") && host.endsWith(".localhost")) {
                val candidate = host.removePrefix("nsite.").removeSuffix(".localhost")
                if (isValidNsiteKey(candidate)) {
                    return true
                }
            }
            if (host == "nsite.localhost") {
                val firstSegment = uri.pathSegments.firstOrNull().orEmpty()
                if (isValidNsiteKey(firstSegment)) {
                    return true
                }
            }
            return false
        }

        @Volatile
        private var pendingPubkey: String? = null

        @Volatile
        private var pendingPackage: String? = null

        @Volatile
        private var pendingOperationResult: String? = null

        @Volatile
        private var pendingOperationEvent: String? = null

        @Volatile
        private var pendingOperationPackage: String? = null

        @Volatile
        private var pendingOperationRejected: Boolean? = null

        @Volatile
        private var pendingOperationNonce: String? = null

        @Volatile
        private var launchedOperationNonce: String? = null

        @Volatile
        private var intentError: String? = null

        @Volatile
        private var intentInFlight: Boolean = false

        @Volatile
        private var activeSignerRequest: String? = null

        @Volatile
        private var launchedSignerPackage: String? = null

        // Storage for file picker results
        @Volatile
        private var pendingFileContent: String? = null
        @Volatile
        private var pendingFileMimeType: String? = null
        @Volatile
        private var filePickError: String? = null
        @Volatile
        private var filePickInFlight: Boolean = false
        private const val MAX_UPLOAD_BYTES = 10 * 1024 * 1024 // 10MB
        private const val SHARE_TEMP_PREFIX = "share_"
        private const val TEMP_FILE_PRESERVE_MILLIS = 5 * 60 * 1000L
        private const val REQUEST_LOGIN = "get_public_key"
        private const val REQUEST_SIGN_EVENT = "sign_event"
        private const val REQUEST_SIGN_PSBT = "sign_psbt"
        private const val REQUEST_NIP04_ENCRYPT = "nip04_encrypt"
        private const val REQUEST_NIP04_DECRYPT = "nip04_decrypt"
        private const val REQUEST_NIP44_ENCRYPT = "nip44_encrypt"
        private const val REQUEST_NIP44_DECRYPT = "nip44_decrypt"

        // NIP-55 permissions requested up front for first-party publish flows
        // shared across both FOSS (`mobile`) and Google Play (`playstore`) flavors.
        // Includes NIP-7D threads (11), NIP-59 seal (13), NIP-62 vanish (62),
        // Marmot MLS proofs/key packages (443/450/490/10051/30443), NIP-88 poll
        // votes (1018), NIP-03 OTS (1040), push control (3079..3083), NIP-29
        // moderation/group lists (9000..9010, 9021..9022, 10009), NIP-B1 BOLT12
        // zaps (9736..9737, 10058), NIP-39 identities (10011), NIP-54 wiki lists
        // (10101..10102), NIP-51 lists (10001/03/04/06/07/12, 10086..10089),
        // NIP-42 AUTH (22242), Blossom auth (24242), NIP-AC inner call signaling
        // (25050..25055), and NIP-98 HTTP auth (27235).
        private val NIP55_EVENT_KINDS = intArrayOf(
            0, 1, 3, 5, 6, 7, 8, 11, 13, 14, 16, 17, 20,
            30, 31, 32, 33, 52, 54, 62, 443, 450, 490, 818,
            1018, 1040, 1063, 1068, 1111, 1222, 1244, 1301, 1311,
            1617, 1618, 1619, 1620, 1621, 1622,
            1984, 1985, 1987,
            3079, 3080, 3081, 3082, 3083,
            4312, 4550, 4551, 4552, 4553, 4554,
            5300, 6969, 7001,
            9000, 9001, 9002, 9003, 9004, 9005, 9006, 9007, 9008, 9009, 9010,
            9021, 9022,
            9734, 9736, 9737, 9802, 9805, 9806, 9807,
            10000, 10001, 10002, 10003, 10004, 10006, 10007, 10008, 10009,
            10011, 10012, 10013,
            10030, 10050, 10051, 10054, 10058, 10063, 10073, 10086, 10087, 10088, 10089,
            10101, 10102, 10112, 10133, 10154, 10312, 10333,
            22242, 24242,
            25050, 25051, 25052, 25053, 25054, 25055,
            27235,
            30000, 30001, 30003, 30004, 30008, 30009, 30023, 30030, 30040, 30041,
            30042, 30044, 30045, 30054, 30067, 30078,
            30311, 30312, 30313,
            30402, 30405, 30443,
            30817, 30818, 30819,
            31234, 31237, 31555,
            31922, 31923, 31924, 31925, 31926, 31927,
            33169, 34139, 34550, 34551, 34552, 34553, 34554, 36787, 39067, 39701
        )

        // FOSS-only (`com.nostr.blue.foss`) wallet/payment/P2P NIP-55 kinds excluded
        // from Google Play (`com.nostr.blue`) to preserve variant isolation:
        // Cashu NIP-60/61 (7374..7376, 9321, 10019), NIP-BC on-chain zap (8333),
        // Scruple/BCH tips (9322..9323), CLINK Debit RPC (21002), and Mostro (38383).
        private val NIP55_FOSS_EVENT_KINDS = intArrayOf(
            7374, 7375, 7376, 8333, 9321, 9322, 9323, 10019, 21002, 38383
        )

        private val NIP55_PERMISSIONS: String by lazy {
            val effectiveKinds = if (isFossFlavor()) {
                (NIP55_EVENT_KINDS + NIP55_FOSS_EVENT_KINDS).sortedArray()
            } else {
                NIP55_EVENT_KINDS
            }
            val signPermissions = effectiveKinds.joinToString(",") {
                """{"type":"sign_event","kind":$it}"""
            }
            val cryptoPermissions = listOf(
                """{"type":"nip04_encrypt"}""",
                """{"type":"nip04_decrypt"}""",
                """{"type":"nip44_encrypt"}""",
                """{"type":"nip44_decrypt"}"""
            ).joinToString(",")
            "[$signPermissions,$cryptoPermissions]"
        }

        private fun maxUploadError(): String = "File too large (max 10MB)"

        @JvmStatic
        fun finishApp(context: Context) {
            val activity = instance
            if (activity == null) {
                Log.w(TAG, "finishApp called with no active MainActivity")
                return
            }

            activity.runOnUiThread {
                val hasActiveForegroundService =
                    NativeAudioBridge.isForegroundServiceActive() ||
                        activity.isNestActive ||
                        nestServiceActive ||
                        activity.isCallActive ||
                        callServiceActive ||
                        CallForegroundService.isCallActive() ||
                        notificationRelayServiceActive
                if (hasActiveForegroundService) {
                    Log.i(TAG, "Foreground service active; moving task to back instead of finishing Activity")
                    activity.moveTaskToBack(true)
                } else {
                    activity.finish()
                }
            }
        }

        @JvmStatic
        fun setNestActive(context: Context, active: String) {
            val activity = instance ?: return
            activity.setNestActive(active == "true")
        }

        @JvmStatic
        fun enterPipMode(context: Context): String {
            val activity = instance ?: return "no_instance"
            if (!activity.packageManager.hasSystemFeature(PackageManager.FEATURE_PICTURE_IN_PICTURE)) {
                return "error:not_supported"
            }
            activity.runOnUiThread { activity.enterPip() }
            return "ok"
        }

        @JvmStatic
        fun isInPip(context: Context): String {
            val activity = instance ?: return "false"
            return activity.isInPipMode.toString()
        }

        private const val EXTRA_INTERNAL_ROUTE = "nostr_blue_route"
        private const val EXTRA_INTERNAL_ROUTE_TOKEN = "nostr_blue_route_token"
        private const val EXTRA_CALL_ACTION = "nostr_blue_call_action"
        private const val EXTRA_CALL_ID = "nostr_blue_call_id"
        private const val EXTRA_CALL_IS_VIDEO = "nostr_blue_call_is_video"
        private const val EXTRA_CALL_ACTION_TOKEN = "nostr_blue_call_action_token"
        private const val INTERNAL_ROUTE_PREFS_NAME = "nostr_blue_internal_route"
        private const val KEY_INTERNAL_ROUTE_TOKEN = "token"
        private val internalRouteTokenLock = Any()
        @Volatile
        private var cachedInternalRouteToken: String? = null

        private fun isValidInternalRouteToken(token: String?): Boolean =
            token != null && token.length == 64 && token.all { c ->
                c in '0'..'9' || c in 'a'..'f'
            }

        private fun getOrCreateInternalRouteToken(context: Context): String {
            cachedInternalRouteToken?.let { return it }
            synchronized(internalRouteTokenLock) {
                cachedInternalRouteToken?.let { return it }
                val appCtx = context.applicationContext ?: context
                val prefs = appCtx.getSharedPreferences(INTERNAL_ROUTE_PREFS_NAME, Context.MODE_PRIVATE)
                val existing = prefs.getString(KEY_INTERNAL_ROUTE_TOKEN, null)
                if (isValidInternalRouteToken(existing)) {
                    cachedInternalRouteToken = existing
                    return existing!!
                }
                val bytes = ByteArray(32)
                SecureRandom().nextBytes(bytes)
                val generated = bytes.joinToString("") { "%02x".format(it) }
                // Synchronously commit once per install so notification PendingIntents
                // survive immediate process eviction and cold launch.
                prefs.edit().putString(KEY_INTERNAL_ROUTE_TOKEN, generated).commit()
                cachedInternalRouteToken = generated
                return generated
            }
        }

        private fun isSafeInternalRoute(route: String): Boolean {
            if (!route.startsWith("/") || route.length > 512) return false
            if (route.contains("..") || route.contains("://") || route.contains("\\")) return false
            return route.none { it.isISOControl() || it.isWhitespace() }
        }

        fun createInternalRouteIntent(context: Context, route: String): Intent {
            val safeRoute = if (isSafeInternalRoute(route)) route else "/"
            return Intent(context, MainActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
                putExtra(EXTRA_INTERNAL_ROUTE, safeRoute)
                putExtra(EXTRA_INTERNAL_ROUTE_TOKEN, getOrCreateInternalRouteToken(context))
            }
        }

        fun createCallActionIntent(
            context: Context,
            action: String,
            callId: String,
            isVideo: Boolean,
        ): Intent {
            return Intent(context, MainActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or
                    Intent.FLAG_ACTIVITY_CLEAR_TOP or
                    Intent.FLAG_ACTIVITY_NEW_TASK
                putExtra(EXTRA_CALL_ACTION, action)
                putExtra(EXTRA_CALL_ID, callId)
                putExtra(EXTRA_CALL_IS_VIDEO, isVideo)
                putExtra(EXTRA_CALL_ACTION_TOKEN, getOrCreateInternalRouteToken(context))
            }
        }

        internal fun onCallServiceStopped() {
            callServiceActive = false
            synchronized(lock) { instance }?.setCallActive(false, false)
        }

        @JvmStatic
        fun notifyNativeCallRinging(
            context: Context,
            callId: String,
            callerName: String,
            isVideo: Boolean,
        ) {
            try {
                val intent = Intent(context, CallForegroundService::class.java).apply {
                    action = CallForegroundService.ACTION_RINGING
                    putExtra(CallForegroundService.EXTRA_CALL_ID, callId)
                    putExtra(CallForegroundService.EXTRA_PEER_NAME, callerName)
                    putExtra(CallForegroundService.EXTRA_IS_VIDEO, isVideo)
                }
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    context.startForegroundService(intent)
                } else {
                    context.startService(intent)
                }
                callServiceActive = true
            } catch (e: Exception) {
                Log.w(TAG, "notifyNativeCallRinging failed", e)
            }
        }

        @JvmStatic
        fun notifyNativeCallConnected(
            context: Context,
            callId: String,
            peerName: String,
            isVideo: Boolean,
        ) {
            try {
                val intent = Intent(context, CallForegroundService::class.java).apply {
                    action = CallForegroundService.ACTION_CONNECTED
                    putExtra(CallForegroundService.EXTRA_CALL_ID, callId)
                    putExtra(CallForegroundService.EXTRA_PEER_NAME, peerName)
                    putExtra(CallForegroundService.EXTRA_IS_VIDEO, isVideo)
                }
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    context.startForegroundService(intent)
                } else {
                    context.startService(intent)
                }
                callServiceActive = true
                synchronized(lock) { instance }?.setCallActive(true, isVideo)
            } catch (e: Exception) {
                Log.w(TAG, "notifyNativeCallConnected failed", e)
            }
        }

        @JvmStatic
        fun notifyNativeCallEnded(context: Context) {
            try {
                callServiceActive = false
                synchronized(lock) { instance }?.setCallActive(false, false)
                context.stopService(Intent(context, CallForegroundService::class.java))
                val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager
                nm?.cancel(CallForegroundService.NOTIFICATION_ID)
            } catch (e: Exception) {
                Log.w(TAG, "notifyNativeCallEnded failed", e)
            }
        }

        @JvmStatic
        fun setNativeAudioRoute(context: Context, route: String) {
            try {
                CallForegroundService.applyAudioRoute(context, route)
            } catch (e: Exception) {
                Log.w(TAG, "setNativeAudioRoute failed", e)
            }
        }

        @JvmStatic
        fun enterNativeCallPip(@Suppress("UNUSED_PARAMETER") context: Context): Boolean {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return false
            val activity = synchronized(lock) { instance } ?: return false
            if (!activity.packageManager.hasSystemFeature(PackageManager.FEATURE_PICTURE_IN_PICTURE)) {
                return false
            }
            activity.runOnUiThread { activity.enterCallPip() }
            return true
        }

        private fun isFossFlavor(): Boolean =
            BuildConfig.APPLICATION_ID == "com.nostr.blue.foss"

        @JvmStatic
        fun openUri(@Suppress("UNUSED_PARAMETER") context: Context, uri: String): String {
            val scheme = Uri.parse(uri).scheme?.lowercase(Locale.ROOT).orEmpty()
            return try {
                val activity = synchronized(lock) { instance }
                if (activity == null) {
                    Log.e(TAG, "openUri: no Activity instance")
                    return "error:no_instance"
                }

                val allowedSchemes = if (isFossFlavor()) {
                    setOf(
                        "https",
                        "http",
                        "mailto",
                        "nostr",
                        "bitcoin",
                        "bitcoincash",
                        "lightning",
                        "cashu",
                        "payto",
                        "scruple",
                        "scash",
                        "scruple-ecash",
                        "spark",
                        "monero",
                        "ethereum",
                        "litecoin",
                        "zcash",
                        "nano",
                        "solana"
                    )
                } else {
                    setOf("https", "http", "mailto", "nostr")
                }
                if (scheme !in allowedSchemes) {
                    Log.w(TAG, "openUri: blocked disallowed scheme '$scheme'")
                    return "error:disallowed_scheme"
                }

                val parsedUri = Uri.parse(uri)
                val intent = Intent(Intent.ACTION_VIEW, parsedUri).apply {
                    addCategory(Intent.CATEGORY_BROWSABLE)
                }

                val hasHandler = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    context.packageManager.queryIntentActivities(
                        intent,
                        PackageManager.ResolveInfoFlags.of(PackageManager.MATCH_DEFAULT_ONLY.toLong())
                    )
                } else {
                    @Suppress("DEPRECATION")
                    context.packageManager.queryIntentActivities(intent, PackageManager.MATCH_DEFAULT_ONLY)
                }.isNotEmpty()

                if (!hasHandler) {
                    Log.w(TAG, "openUri: no handler for scheme '$scheme'")
                    return "error:no_handler"
                }

                activity.runOnUiThread {
                    try {
                        val chooser = Intent.createChooser(intent, "Open link")
                        activity.startActivity(chooser)
                    } catch (e: Exception) {
                        Log.e(TAG, "openUri UI launch failed for scheme '$scheme'", e)
                    }
                }
                "launched"
            } catch (e: Exception) {
                Log.e(TAG, "openUri failed for scheme '$scheme'", e)
                "error:${e.message}"
            }
        }

        @JvmStatic
        fun openLightningUri(@Suppress("UNUSED_PARAMETER") context: Context, uri: String): String {
            val scheme = Uri.parse(uri).scheme?.lowercase(Locale.ROOT).orEmpty()
            return try {
                if (!isFossFlavor()) {
                    Log.w(TAG, "openLightningUri: disabled in Play Store flavor")
                    return "error:disabled"
                }
                if (scheme != "lightning") {
                    Log.w(TAG, "openLightningUri: blocked non-lightning scheme '$scheme'")
                    return "error:disallowed_scheme"
                }
                val activity = synchronized(lock) { instance }
                if (activity == null) {
                    Log.e(TAG, "openLightningUri: no Activity instance")
                    return "error:no_instance"
                }

                val lightningUri = Uri.parse(uri)
                val intent = Intent(Intent.ACTION_VIEW, lightningUri).apply {
                    addCategory(Intent.CATEGORY_BROWSABLE)
                }

                val hasHandler = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    context.packageManager.queryIntentActivities(
                        intent,
                        PackageManager.ResolveInfoFlags.of(PackageManager.MATCH_DEFAULT_ONLY.toLong())
                    )
                } else {
                    @Suppress("DEPRECATION")
                    context.packageManager.queryIntentActivities(intent, PackageManager.MATCH_DEFAULT_ONLY)
                }.isNotEmpty()

                if (!hasHandler) {
                    Log.w(TAG, "openLightningUri: no handler for scheme '$scheme'")
                    return "error:no_handler"
                }

                activity.runOnUiThread {
                    try {
                        val chooser = Intent.createChooser(intent, "Open Lightning payment")
                        activity.startActivity(chooser)
                    } catch (e: Exception) {
                        Log.e(TAG, "openLightningUri UI launch failed for scheme '$scheme'", e)
                    }
                }
                "launched"
            } catch (e: Exception) {
                Log.e(TAG, "openLightningUri failed for scheme '$scheme'", e)
                "error:${e.message}"
            }
        }

        private fun querySignerPackages(context: Context): Set<String> {
            val intent = Intent().apply {
                action = Intent.ACTION_VIEW
                data = Uri.parse("nostrsigner:")
            }
            val resolvedActivities = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                context.packageManager.queryIntentActivities(
                    intent,
                    PackageManager.ResolveInfoFlags.of(PackageManager.MATCH_DEFAULT_ONLY.toLong())
                )
            } else {
                @Suppress("DEPRECATION")
                context.packageManager.queryIntentActivities(intent, PackageManager.MATCH_DEFAULT_ONLY)
            }

            return resolvedActivities
                .mapNotNull { it.activityInfo?.packageName }
                .toSet()
        }

        private fun processPickedContent(uri: Uri, fallbackMimeType: String, label: String, contentResolver: ContentResolver) {
            try {
                val result = readPickedContent(uri, fallbackMimeType, contentResolver)
                synchronized(lock) {
                    pendingFileContent = result.first
                    pendingFileMimeType = result.second
                    filePickError = null
                    filePickInFlight = false
                }
                Log.d(TAG, "${label.replaceFirstChar { it.uppercase() }} picked successfully: mime=${result.second}")
            } catch (e: Exception) {
                synchronized(lock) {
                    filePickError = e.message ?: "Could not open $label"
                    filePickInFlight = false
                }
                Log.e(TAG, "${label.replaceFirstChar { it.uppercase() }} pick failed", e)
            }
        }

        @Throws(IOException::class)
        private fun readPickedContent(uri: Uri, fallbackMimeType: String, contentResolver: ContentResolver): Pair<String, String> {
            val mimeType = contentResolver.getType(uri) ?: fallbackMimeType

            var fileSize: Long = -1
            try {
                contentResolver.openAssetFileDescriptor(uri, "r")?.use { afd ->
                    fileSize = afd.length
                }
            } catch (e: Exception) {
                Log.d(TAG, "Could not get AFD size: ${e.message}")
            }

            if (fileSize <= 0) {
                try {
                    contentResolver.query(
                        uri,
                        arrayOf(android.provider.OpenableColumns.SIZE),
                        null,
                        null,
                        null
                    )?.use { cursor ->
                        if (cursor.moveToFirst()) {
                            val sizeIndex = cursor.getColumnIndex(android.provider.OpenableColumns.SIZE)
                            if (sizeIndex >= 0 && !cursor.isNull(sizeIndex)) {
                                fileSize = cursor.getLong(sizeIndex)
                            }
                        }
                    }
                } catch (e: Exception) {
                    Log.d(TAG, "Could not get query size: ${e.message}")
                }
            }

            if (fileSize > 0 && fileSize > MAX_UPLOAD_BYTES) {
                throw IOException(maxUploadError())
            }

            val bytes = contentResolver.openInputStream(uri)?.use { stream ->
                val output = java.io.ByteArrayOutputStream()
                val buffer = ByteArray(8 * 1024)
                var totalBytes = 0
                while (true) {
                    val read = stream.read(buffer)
                    if (read <= 0) break
                    totalBytes += read
                    if (totalBytes > MAX_UPLOAD_BYTES) {
                        throw IOException(maxUploadError())
                    }
                    output.write(buffer, 0, read)
                }
                output.toByteArray()
            } ?: throw IOException("Could not open file")

            return Pair(
                android.util.Base64.encodeToString(bytes, android.util.Base64.NO_WRAP),
                mimeType
            )
        }

        private fun cleanupTempShareFiles(cacheDir: File, preserveDurationMillis: Long) {
            val cutoff = System.currentTimeMillis() - preserveDurationMillis
            val dirs = listOf(File(cacheDir, "shared"), cacheDir)
            for (dir in dirs) {
                dir.listFiles()?.forEach { file ->
                    if (file.isFile && file.name.startsWith(SHARE_TEMP_PREFIX)) {
                        if (file.lastModified() >= cutoff) {
                            return@forEach
                        }
                        if (!file.delete()) {
                            Log.d(TAG, "Could not delete stale shared temp file: ${file.name}")
                        }
                    }
                }
            }
        }

        /**
         * Validate a signer package name.
         * 1. Must match Java package identifier pattern
         * 2. Must be an installed package on the device
         */
        private fun validateSignerPackage(context: Context, signerPackage: String): String? {
            if (!PACKAGE_NAME_REGEX.matches(signerPackage)) {
                Log.w(TAG, "Invalid package name format: $signerPackage")
                return "Invalid signer package name format"
            }
            return try {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    context.packageManager.getPackageInfo(
                        signerPackage,
                        PackageManager.PackageInfoFlags.of(0)
                    )
                } else {
                    @Suppress("DEPRECATION")
                    context.packageManager.getPackageInfo(signerPackage, 0)
                }
                val validSignerPackages = querySignerPackages(context)
                if (signerPackage !in validSignerPackages) {
                    Log.w(TAG, "Package does not handle nostrsigner scheme: $signerPackage")
                    synchronized(lock) {
                        if (pendingPackage == signerPackage) {
                            pendingPackage = null
                        }
                    }
                    "Selected signer package cannot handle nostrsigner requests"
                } else {
                    null
                }
            } catch (e: PackageManager.NameNotFoundException) {
                Log.w(TAG, "Package not found: $signerPackage")
                "Selected signer package is not installed"
            }
        }

        /**
         * Get the app-private files directory for persistent storage.
         * Called from Rust via JNI since dirs::data_dir() returns None on Android.
         */
        @JvmStatic
        fun getDataDir(context: Context): String {
            return context.filesDir.absolutePath
        }

        /**
         * Check if any NIP-55 signer application is installed on the device.
         */
        @JvmStatic
        fun isSignerInstalled(context: Context): Boolean {
            return try {
                querySignerPackages(context).isNotEmpty()
            } catch (e: Exception) {
                Log.e(TAG, "isSignerInstalled failed", e)
                false
            }
        }

        // region Health Connect (workout suggestions)

        /**
         * True when a Health Connect provider exists on the device.
         * Called from Rust (platform/android_health.rs) via JNI.
         */
        @JvmStatic
        fun isHealthConnectAvailable(context: Context): String =
            if (HealthConnectBridge.isAvailable(context)) "true" else "false"

        /**
         * True when at least the minimum Health Connect read permission
         * (`ExerciseSessionRecord`) is granted (supporting partial grants).
         * Returns "false" on OEM service-bind failures (never throws).
         */
        @JvmStatic
        fun hasHealthConnectPermissions(context: Context): String =
            if (HealthConnectBridge.hasMinimumPermissions(context)) "true" else "false"

        /**
         * Detailed Health Connect grant level: `"full"`, `"partial"`, or `"none"`.
         */
        @JvmStatic
        fun getHealthConnectPermissionStatus(context: Context): String =
            HealthConnectBridge.getPermissionStatus(context)

        /**
         * Fire the Health Connect permission activity; the grant result is
         * polled afterwards via [hasHealthConnectPermissions].
         */
        @JvmStatic
        fun requestHealthConnectPermissions(context: Context): String = try {
            val activeActivity = synchronized(lock) { instance } ?: (context as? android.app.Activity)
            HealthConnectBridge.requestPermissions(activeActivity ?: context)
            "ok"
        } catch (e: Throwable) {
            Log.e(TAG, "requestHealthConnectPermissions failed", e)
            "error:${e.message ?: "request failed"}"
        }

        /**
         * Read finished Health Connect workouts since the given epoch
         * seconds; returns a JSON array (or an "error:..." string).
         */
        @JvmStatic
        fun readHealthConnectWorkouts(context: Context, sinceEpochSeconds: String): String = try {
            HealthConnectBridge.readWorkouts(context, sinceEpochSeconds.toLong())
        } catch (e: Throwable) {
            Log.e(TAG, "readHealthConnectWorkouts failed", e)
            "error:${e.message ?: "read failed"}"
        }

        // endregion

        /**
         * Get a comma-separated list of installed NIP-55 signer package names.
         *
         * Queries the package manager for apps that handle the `nostrsigner:` scheme.
         * Returns empty string if none found.
         */
        @JvmStatic
        fun getSignerPackages(context: Context): String {
            return try {
                querySignerPackages(context)
                    .toList()
                    .sorted()
                    .joinToString(",")
            } catch (e: Exception) {
                Log.e(TAG, "getSignerPackages failed", e)
                ""
            }
        }

        /**
         * Get the user's public key from a NIP-55 signer via ContentResolver.
         *
         * Queries `content://{signerPackage}.GET_PUBLIC_KEY` with projection ["login"].
         * Only works if the user has previously approved this app in the signer.
         *
         * @param context Android context
         * @param signerPackage Package name of the signer app
         * @return Hex public key string, or null if not pre-approved or unavailable
         */
        @JvmStatic
        fun getPublicKeyViaContentResolver(context: Context, signerPackage: String): String? {
            if (validateSignerPackage(context, signerPackage) != null) {
                return null
            }
            return try {
                val uri = Uri.parse("content://$signerPackage.GET_PUBLIC_KEY")
                val cursor = context.contentResolver.query(
                    uri,
                    arrayOf("login"),
                    null,
                    null,
                    null
                ) ?: run {
                    Log.w(TAG, "getPublicKeyViaContentResolver: cursor is null for $signerPackage")
                    return null
                }

                cursor.use {
                    if (it.moveToFirst() && isRejectedResponse(it)) {
                        Log.d(TAG, "getPublicKeyViaContentResolver: rejected by $signerPackage")
                        return null
                    }
                    val resultIndex = it.getColumnIndex("result")
                    if (resultIndex > -1) it.getString(resultIndex) else null
                }
            } catch (e: Exception) {
                Log.e(TAG, "getPublicKeyViaContentResolver failed for $signerPackage", e)
                null
            }
        }

        /**
         * Sign an event via ContentResolver (background, requires prior user approval).
         *
         * @param context Android context
         * @param signerPackage Package name of the signer app (e.g. "com.greenart7c3.nostrsigner")
         * @param eventJson JSON string of the unsigned event
         * @param currentUser Hex public key of the currently logged-in user
         * @return Signed event JSON string, or null if not pre-approved or rejected
         */
        @JvmStatic
        fun signEventViaContentResolver(
            context: Context,
            signerPackage: String,
            eventJson: String,
            currentUser: String
        ): String? {
            if (validateSignerPackage(context, signerPackage) != null) {
                return null
            }
            return try {
                val uri = Uri.parse("content://$signerPackage.SIGN_EVENT")
                val cursor = context.contentResolver.query(
                    uri,
                    arrayOf(eventJson, "", currentUser),
                    null,
                    null,
                    null
                ) ?: run {
                    Log.w(TAG, "signEventViaContentResolver: cursor is null for $signerPackage")
                    return null
                }

                cursor.use {
                    if (it.moveToFirst() && isRejectedResponse(it)) {
                        Log.d(TAG, "signEventViaContentResolver: rejected by $signerPackage")
                        return null
                    }
                    val eventIndex = it.getColumnIndex("event")
                    if (eventIndex > -1) it.getString(eventIndex) else null
                }
            } catch (e: Exception) {
                Log.e(TAG, "signEventViaContentResolver failed for $signerPackage", e)
                null
            }
        }

        /**
         * Sign a BIP-174 PSBT via ContentResolver (background, requires prior user approval
         * in a NIP-55 external Android signer that supports `SIGN_PSBT`).
         *
         * @param context Android context
         * @param signerPackage Package name of the NIP-55 external Android signer
         * @param psbt Base64 or hex encoded unsigned BIP-174 PSBT
         * @param currentUser Hex public key of the currently logged-in user
         * @return Signed PSBT string from `"result"` or `"signature"` column, or null if not pre-approved or rejected
         */
        @JvmStatic
        fun signPsbtContentResolver(
            context: Context,
            signerPackage: String,
            psbt: String,
            currentUser: String
        ): String? {
            if (validateSignerPackage(context, signerPackage) != null) {
                return null
            }
            return try {
                val uri = Uri.parse("content://$signerPackage.SIGN_PSBT")
                val cursor = context.contentResolver.query(
                    uri,
                    arrayOf(psbt, "", currentUser),
                    null,
                    null,
                    null
                ) ?: run {
                    Log.w(TAG, "signPsbtContentResolver: cursor is null for $signerPackage")
                    return null
                }

                cursor.use {
                    if (!it.moveToFirst()) {
                        null
                    } else if (isRejectedResponse(it)) {
                        Log.d(TAG, "signPsbtContentResolver: rejected by $signerPackage")
                        null
                    } else {
                        val resultIndex = it.getColumnIndex("result")
                        val fromResult = if (resultIndex > -1 && !it.isNull(resultIndex)) {
                            it.getString(resultIndex)?.takeIf { s -> s.isNotBlank() }
                        } else {
                            null
                        }
                        if (fromResult != null) {
                            fromResult
                        } else {
                            val signatureIndex = it.getColumnIndex("signature")
                            if (signatureIndex > -1 && !it.isNull(signatureIndex)) {
                                it.getString(signatureIndex)?.takeIf { s -> s.isNotBlank() }
                            } else {
                                null
                            }
                        }
                    }
                }
            } catch (e: Exception) {
                Log.e(TAG, "signPsbtContentResolver failed for $signerPackage", e)
                null
            }
        }

        /**
         * NIP-04 encrypt via ContentResolver.
         */
        @JvmStatic
        fun nip04EncryptViaContentResolver(
            context: Context,
            signerPackage: String,
            plaintext: String,
            pubkey: String,
            currentUser: String
        ): String? {
            return queryContentResolver(context, signerPackage, "NIP04_ENCRYPT", plaintext, pubkey, currentUser)
        }

        /**
         * NIP-04 decrypt via ContentResolver.
         */
        @JvmStatic
        fun nip04DecryptViaContentResolver(
            context: Context,
            signerPackage: String,
            ciphertext: String,
            pubkey: String,
            currentUser: String
        ): String? {
            return queryContentResolver(context, signerPackage, "NIP04_DECRYPT", ciphertext, pubkey, currentUser)
        }

        /**
         * NIP-44 encrypt via ContentResolver.
         */
        @JvmStatic
        fun nip44EncryptViaContentResolver(
            context: Context,
            signerPackage: String,
            plaintext: String,
            pubkey: String,
            currentUser: String
        ): String? {
            return queryContentResolver(context, signerPackage, "NIP44_ENCRYPT", plaintext, pubkey, currentUser)
        }

        /**
         * NIP-44 decrypt via ContentResolver.
         */
        @JvmStatic
        fun nip44DecryptViaContentResolver(
            context: Context,
            signerPackage: String,
            ciphertext: String,
            pubkey: String,
            currentUser: String
        ): String? {
            return queryContentResolver(context, signerPackage, "NIP44_DECRYPT", ciphertext, pubkey, currentUser)
        }

        /**
         * Launch get_public_key Intent to open the signer app for user approval.
         *
         * This is required for first-time connections — ContentResolver only works
         * after the user has approved via Intent.
         *
         * @param context Android context (unused, kept for JNI consistency)
         * @return "launched" on success, "no_instance" if Activity not available,
         *         "already_in_flight" if an Intent is pending, or "error:..." on failure
         */
        @JvmStatic
        fun launchGetPublicKey(@Suppress("UNUSED_PARAMETER") context: Context): String {
            return try {
                val activity = synchronized(lock) { instance }
                if (activity == null) {
                    Log.e(TAG, "launchGetPublicKey: no Activity instance")
                    return "no_instance"
                }
                checkForegroundUnlocked(activity, "get_public_key")?.let { return it }

                synchronized(lock) {
                    if (intentInFlight) {
                        Log.w(TAG, "launchGetPublicKey: Intent already in flight")
                        return "already_in_flight"
                    }
                    intentInFlight = true
                    activeSignerRequest = REQUEST_LOGIN
                    pendingPubkey = null
                    pendingPackage = null
                    pendingOperationResult = null
                    pendingOperationEvent = null
                    pendingOperationPackage = null
                    pendingOperationRejected = null
                    pendingOperationNonce = null
                    launchedOperationNonce = null
                    intentError = null
                    launchedSignerPackage = null
                }

                val intent = Intent(Intent.ACTION_VIEW, Uri.parse("nostrsigner:")).apply {
                    putExtra("type", "get_public_key")
                    putExtra("permissions", NIP55_PERMISSIONS)
                }

                Log.d(TAG, "Launching get_public_key Intent")
                activity.runOnUiThread {
                    try {
                        activity.signerLauncher.launch(intent)
                    } catch (e: Exception) {
                        Log.e(TAG, "launchGetPublicKey UI launch failed", e)
                        synchronized(lock) {
                            intentInFlight = false
                            activeSignerRequest = null
                            launchedOperationNonce = null
                            intentError = e.message ?: "Failed to launch signer"
                        }
                    }
                }
                "launched"
            } catch (e: Exception) {
                Log.e(TAG, "launchGetPublicKey failed", e)
                synchronized(lock) {
                    intentInFlight = false
                    intentError = e.message ?: "Unknown error"
                }
                "error:${e.message}"
            }
        }

        /**
         * Launch the get_public_key Intent for a specific signer package so an
         * already connected signer can refresh or expand permissions in place.
         */
        @JvmStatic
        fun launchGetPublicKeyForPackage(context: Context, signerPackage: String): String {
            validateSignerPackage(context, signerPackage)?.let { return "error:$it" }

            return try {
                val activity = synchronized(lock) { instance }
                if (activity == null) {
                    Log.e(TAG, "launchGetPublicKeyForPackage: no Activity instance")
                    return "no_instance"
                }
                checkForegroundUnlocked(activity, "get_public_key")?.let { return it }

                synchronized(lock) {
                    if (intentInFlight) {
                        Log.w(TAG, "launchGetPublicKeyForPackage: Intent already in flight")
                        return "already_in_flight"
                    }
                    intentInFlight = true
                    activeSignerRequest = REQUEST_LOGIN
                    pendingPubkey = null
                    pendingPackage = null
                    pendingOperationResult = null
                    pendingOperationEvent = null
                    pendingOperationPackage = null
                    pendingOperationRejected = null
                    pendingOperationNonce = null
                    launchedOperationNonce = null
                    intentError = null
                    launchedSignerPackage = signerPackage
                }

                val intent = Intent(Intent.ACTION_VIEW, Uri.parse("nostrsigner:")).apply {
                    `package` = signerPackage
                    putExtra("type", "get_public_key")
                    putExtra("permissions", NIP55_PERMISSIONS)
                }

                Log.d(TAG, "Launching package-scoped get_public_key Intent for $signerPackage")
                activity.runOnUiThread {
                    try {
                        activity.signerLauncher.launch(intent)
                    } catch (e: Exception) {
                        Log.e(TAG, "launchGetPublicKeyForPackage UI launch failed for $signerPackage", e)
                        synchronized(lock) {
                            intentInFlight = false
                            activeSignerRequest = null
                            launchedOperationNonce = null
                            intentError = e.message ?: "Failed to launch signer"
                        }
                    }
                }
                "launched"
            } catch (e: Exception) {
                Log.e(TAG, "launchGetPublicKeyForPackage failed for $signerPackage", e)
                synchronized(lock) {
                    intentInFlight = false
                    intentError = e.message ?: "Unknown error"
                }
                "error:${e.message}"
            }
        }

        private fun launchSignerOperationIntent(
            context: Context,
            signerPackage: String,
            requestType: String,
            uriPayload: String,
            extras: Map<String, String>
        ): String {
            validateSignerPackage(context, signerPackage)?.let { return "error:$it" }

            return try {
                val activity = synchronized(lock) { instance }
                if (activity == null) {
                    Log.e(TAG, "launchSignerOperationIntent: no Activity instance")
                    return "no_instance"
                }
                checkForegroundUnlocked(activity, requestType)?.let { return it }

                synchronized(lock) {
                    if (intentInFlight) {
                        Log.w(TAG, "launchSignerOperationIntent: Intent already in flight")
                        return "already_in_flight"
                    }
                    intentInFlight = true
                    activeSignerRequest = requestType
                    pendingPubkey = null
                    pendingPackage = null
                    pendingOperationResult = null
                    pendingOperationEvent = null
                    pendingOperationPackage = null
                    pendingOperationRejected = null
                    pendingOperationNonce = null
                    launchedOperationNonce = extras["nb_nonce"]?.takeIf { it.isNotEmpty() }
                        ?: extras["id"]?.takeIf { it.isNotEmpty() }
                    intentError = null
                    launchedSignerPackage = signerPackage
                }

                // Per NIP-55, native Android Intents carry the raw payload verbatim
                // (`Uri.parse("nostrsigner:$payload")`). Do NOT use `Uri.fromParts(...)`:
                // it percent-encodes JSON/base64/plaintext payloads, which native NIP-55
                // signers (e.g. Amber's `parseNip55Extras`) strip verbatim without URL
                // decoding and reject as malformed.
                val intent = Intent(
                    Intent.ACTION_VIEW,
                    Uri.parse("nostrsigner:$uriPayload")
                ).apply {
                    `package` = signerPackage
                    putExtra("type", requestType)
                    extras.forEach { (key, value) -> putExtra(key, value) }
                }

                Log.d(TAG, "Launching signer operation request=$requestType for $signerPackage")
                activity.runOnUiThread {
                    try {
                        activity.signerLauncher.launch(intent)
                    } catch (e: Exception) {
                        Log.e(TAG, "launchSignerOperationIntent UI launch failed for $requestType/$signerPackage", e)
                        synchronized(lock) {
                            intentInFlight = false
                            activeSignerRequest = null
                            launchedOperationNonce = null
                            intentError = e.message ?: "Failed to launch signer"
                        }
                    }
                }
                "launched"
            } catch (e: Exception) {
                Log.e(TAG, "launchSignerOperationIntent failed for $requestType/$signerPackage", e)
                synchronized(lock) {
                    intentInFlight = false
                    activeSignerRequest = null
                    launchedOperationNonce = null
                    intentError = e.message ?: "Unknown error"
                }
                "error:${e.message}"
            }
        }

        @JvmStatic
        fun launchSignEventIntent(
            context: Context,
            signerPackage: String,
            eventJson: String,
            currentUser: String
        ): String = launchSignerOperationIntent(
            context,
            signerPackage,
            REQUEST_SIGN_EVENT,
            eventJson,
            mapOf("current_user" to currentUser)
        )

        @JvmStatic
        fun launchSignEventIntent(
            context: Context,
            signerPackage: String,
            eventJson: String,
            currentUser: String,
            nonce: String
        ): String = launchSignerOperationIntent(
            context,
            signerPackage,
            REQUEST_SIGN_EVENT,
            eventJson,
            mapOf("current_user" to currentUser, "id" to nonce, "nb_nonce" to nonce)
        )

        @JvmStatic
        fun launchSignPsbtIntent(
            context: Context,
            signerPackage: String,
            psbt: String,
            currentUser: String,
            nonce: String
        ): String = launchSignerOperationIntent(
            context,
            signerPackage,
            REQUEST_SIGN_PSBT,
            psbt,
            mapOf("current_user" to currentUser, "id" to nonce, "nb_nonce" to nonce)
        )

        @JvmStatic
        fun launchNip04EncryptIntent(
            context: Context,
            signerPackage: String,
            plaintext: String,
            pubkey: String,
            currentUser: String
        ): String = launchSignerOperationIntent(
            context,
            signerPackage,
            REQUEST_NIP04_ENCRYPT,
            plaintext,
            mapOf("pubKey" to pubkey, "current_user" to currentUser)
        )

        @JvmStatic
        fun launchNip04EncryptIntent(
            context: Context,
            signerPackage: String,
            plaintext: String,
            pubkey: String,
            currentUser: String,
            nonce: String
        ): String = launchSignerOperationIntent(
            context,
            signerPackage,
            REQUEST_NIP04_ENCRYPT,
            plaintext,
            mapOf("pubKey" to pubkey, "current_user" to currentUser, "id" to nonce, "nb_nonce" to nonce)
        )

        @JvmStatic
        fun launchNip04DecryptIntent(
            context: Context,
            signerPackage: String,
            ciphertext: String,
            pubkey: String,
            currentUser: String
        ): String = launchSignerOperationIntent(
            context,
            signerPackage,
            REQUEST_NIP04_DECRYPT,
            ciphertext,
            mapOf("pubKey" to pubkey, "current_user" to currentUser)
        )

        @JvmStatic
        fun launchNip04DecryptIntent(
            context: Context,
            signerPackage: String,
            ciphertext: String,
            pubkey: String,
            currentUser: String,
            nonce: String
        ): String = launchSignerOperationIntent(
            context,
            signerPackage,
            REQUEST_NIP04_DECRYPT,
            ciphertext,
            mapOf("pubKey" to pubkey, "current_user" to currentUser, "id" to nonce, "nb_nonce" to nonce)
        )

        @JvmStatic
        fun launchNip44EncryptIntent(
            context: Context,
            signerPackage: String,
            plaintext: String,
            pubkey: String,
            currentUser: String
        ): String = launchSignerOperationIntent(
            context,
            signerPackage,
            REQUEST_NIP44_ENCRYPT,
            plaintext,
            mapOf("pubKey" to pubkey, "current_user" to currentUser)
        )

        @JvmStatic
        fun launchNip44EncryptIntent(
            context: Context,
            signerPackage: String,
            plaintext: String,
            pubkey: String,
            currentUser: String,
            nonce: String
        ): String = launchSignerOperationIntent(
            context,
            signerPackage,
            REQUEST_NIP44_ENCRYPT,
            plaintext,
            mapOf("pubKey" to pubkey, "current_user" to currentUser, "id" to nonce, "nb_nonce" to nonce)
        )

        @JvmStatic
        fun launchNip44DecryptIntent(
            context: Context,
            signerPackage: String,
            ciphertext: String,
            pubkey: String,
            currentUser: String
        ): String = launchSignerOperationIntent(
            context,
            signerPackage,
            REQUEST_NIP44_DECRYPT,
            ciphertext,
            mapOf("pubKey" to pubkey, "current_user" to currentUser)
        )

        @JvmStatic
        fun launchNip44DecryptIntent(
            context: Context,
            signerPackage: String,
            ciphertext: String,
            pubkey: String,
            currentUser: String,
            nonce: String
        ): String = launchSignerOperationIntent(
            context,
            signerPackage,
            REQUEST_NIP44_DECRYPT,
            ciphertext,
            mapOf("pubKey" to pubkey, "current_user" to currentUser, "id" to nonce, "nb_nonce" to nonce)
        )

        /**
         * Poll for the public key result from a previous Intent launch.
         *
         * @return The hex public key, or null if not yet available
         */
        @JvmStatic
        fun pollPublicKeyResult(@Suppress("UNUSED_PARAMETER") context: Context): String? {
            return synchronized(lock) { pendingPubkey }
        }

        /**
         * Poll for the package name result from a previous Intent launch.
         *
         * @return The signer package name, or null if not yet available
         */
        @JvmStatic
        fun pollPackageResult(@Suppress("UNUSED_PARAMETER") context: Context): String? {
            return synchronized(lock) { pendingPackage }
        }

        /**
         * Poll for any error from the last Intent launch.
         *
         * @return Error message string, or null if no error
         */
        @JvmStatic
        fun pollIntentError(@Suppress("UNUSED_PARAMETER") context: Context): String? {
            return synchronized(lock) { intentError }
        }

        @JvmStatic
        fun pollOperationResult(@Suppress("UNUSED_PARAMETER") context: Context): String? {
            return synchronized(lock) { pendingOperationResult }
        }

        @JvmStatic
        fun pollOperationEvent(@Suppress("UNUSED_PARAMETER") context: Context): String? {
            return synchronized(lock) { pendingOperationEvent }
        }

        @JvmStatic
        fun pollOperationPackage(@Suppress("UNUSED_PARAMETER") context: Context): String? {
            return synchronized(lock) { pendingOperationPackage }
        }

        @JvmStatic
        fun pollOperationRejected(@Suppress("UNUSED_PARAMETER") context: Context): String? {
            return synchronized(lock) { pendingOperationRejected?.toString() }
        }

        @JvmStatic
        fun pollOperationNonce(@Suppress("UNUSED_PARAMETER") context: Context): String? {
            return synchronized(lock) { pendingOperationNonce }
        }

        // region Android Keystore AES-256-GCM Secure Storage

        private const val KEYSTORE_PROVIDER = "AndroidKeyStore"
        private const val KEYSTORE_ALIAS = "nostr_blue_master_v1"
        private const val SECURE_PREFS_NAME = "nostr_blue_secure_vault"
        private val keystoreLock = Any()

        private fun getOrCreateMasterKey(): SecretKey = synchronized(keystoreLock) {
            val ks = KeyStore.getInstance(KEYSTORE_PROVIDER).apply { load(null) }
            (ks.getKey(KEYSTORE_ALIAS, null) as? SecretKey)?.let { return it }
            val keyGenerator = KeyGenerator.getInstance(
                KeyProperties.KEY_ALGORITHM_AES,
                KEYSTORE_PROVIDER
            )
            val spec = KeyGenParameterSpec.Builder(
                KEYSTORE_ALIAS,
                KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT
            )
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build()
            keyGenerator.init(spec)
            keyGenerator.generateKey()
        }

        private const val KEYSTORE_AAD_FLAG = 0x80

        @JvmStatic
        fun secureStorageSet(context: Context, key: String, value: String): Boolean {
            return try {
                val cipher = Cipher.getInstance("AES/GCM/NoPadding")
                cipher.init(Cipher.ENCRYPT_MODE, getOrCreateMasterKey())
                cipher.updateAAD(key.toByteArray(Charsets.UTF_8))
                val iv = cipher.iv
                if (iv.size > 0x7F) {
                    Log.e(TAG, "secureStorageSet unexpected IV length ${iv.size} for $key")
                    return false
                }
                val ct = cipher.doFinal(value.toByteArray(Charsets.UTF_8))
                val packed = ByteArray(1 + iv.size + ct.size)
                packed[0] = (KEYSTORE_AAD_FLAG or iv.size).toByte()
                System.arraycopy(iv, 0, packed, 1, iv.size)
                System.arraycopy(ct, 0, packed, 1 + iv.size, ct.size)
                val b64 = android.util.Base64.encodeToString(packed, android.util.Base64.NO_WRAP)
                context.getSharedPreferences(SECURE_PREFS_NAME, Context.MODE_PRIVATE)
                    .edit()
                    .putString(key, b64)
                    .commit()
            } catch (e: Exception) {
                Log.e(TAG, "secureStorageSet failed for $key", e)
                false
            }
        }

        @JvmStatic
        fun secureStorageLookup(context: Context, key: String): String {
            return try {
                val b64 = context.getSharedPreferences(SECURE_PREFS_NAME, Context.MODE_PRIVATE)
                    .getString(key, null) ?: return "not_found"
                val packed = android.util.Base64.decode(b64, android.util.Base64.NO_WRAP)
                if (packed.size < 14) return "error:corrupt packed payload"
                val header = packed[0].toInt() and 0xFF
                val hasAad = (header and KEYSTORE_AAD_FLAG) != 0
                val ivLen = header and 0x7F
                if (ivLen < 12 || 1 + ivLen >= packed.size) return "error:invalid iv length"
                val iv = packed.copyOfRange(1, 1 + ivLen)
                val ct = packed.copyOfRange(1 + ivLen, packed.size)
                val cipher = Cipher.getInstance("AES/GCM/NoPadding")
                cipher.init(Cipher.DECRYPT_MODE, getOrCreateMasterKey(), GCMParameterSpec(128, iv))
                if (hasAad) {
                    cipher.updateAAD(key.toByteArray(Charsets.UTF_8))
                }
                val plaintext = String(cipher.doFinal(ct), Charsets.UTF_8)
                if (!hasAad) {
                    // Transparently migrate legacy v1 entries to AAD-bound format.
                    secureStorageSet(context, key, plaintext)
                }
                "ok:$plaintext"
            } catch (e: Exception) {
                Log.e(TAG, "secureStorageLookup failed for $key", e)
                "error:" + (e.message ?: e.javaClass.simpleName)
            }
        }

        @JvmStatic
        fun secureStorageGet(context: Context, key: String): String? {
            val res = secureStorageLookup(context, key)
            return if (res.startsWith("ok:")) res.substring(3) else null
        }

        @JvmStatic
        fun secureStorageDelete(context: Context, key: String) {
            try {
                context.getSharedPreferences(SECURE_PREFS_NAME, Context.MODE_PRIVATE)
                    .edit()
                    .remove(key)
                    .commit()
            } catch (e: Exception) {
                Log.e(TAG, "secureStorageDelete failed for $key", e)
            }
        }

        // endregion

        /**
         * Check if an Intent is currently in flight (user hasn't returned yet).
         *
         * @return true if waiting for signer response
         */
        @JvmStatic
        fun isIntentInFlight(@Suppress("UNUSED_PARAMETER") context: Context): Boolean {
            return synchronized(lock) { intentInFlight }
        }

        /**
         * Clear all pending Intent state.
         */
        @JvmStatic
        fun clearPendingResult(@Suppress("UNUSED_PARAMETER") context: Context) {
            synchronized(lock) {
                pendingPubkey = null
                pendingPackage = null
                pendingOperationResult = null
                pendingOperationEvent = null
                pendingOperationPackage = null
                pendingOperationRejected = null
                pendingOperationNonce = null
                launchedOperationNonce = null
                intentError = null
                intentInFlight = false
                activeSignerRequest = null
                launchedSignerPackage = null
            }
            Log.d(TAG, "Cleared pending Intent state")
        }

        private fun locationChooser(context: Context, intent: Intent, title: String): String {
            return try {
                if (intent.resolveActivity(context.packageManager) == null) return "error:no_handler"
                context.startActivity(Intent.createChooser(intent, title).apply {
                    addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                })
                "launched"
            } catch (_: Exception) {
                "error:unavailable"
            }
        }

        @JvmStatic
        fun openGeoUri(context: Context, uri: String): String {
            val target = Uri.parse(uri)
            if (target.scheme != "geo") return "error:invalid"
            return locationChooser(context, Intent(Intent.ACTION_VIEW, target), "Open in GPS")
        }

        @JvmStatic
        fun shareLocationText(context: Context, title: String, text: String): String {
            return locationChooser(context, Intent(Intent.ACTION_SEND).apply {
                type = "text/plain"
                putExtra(Intent.EXTRA_SUBJECT, title)
                putExtra(Intent.EXTRA_TEXT, text)
            }, "Share location")
        }

        /**
         * Download file by writing to cache and triggering Share Intent.
         *
         * Writes content to a temporary file in cache directory, then opens
         * the system share dialog so the user can save or share the file.
         *
         * @param context Android context
         * @param filename Name of the file to download
         * @param contentBase64 Base64-encoded file content
         * @param mimeType MIME type of the content (e.g., "text/markdown", "image/png")
         * @return "success" on launch, "error:..." on failure
         */
        @JvmStatic
        fun downloadFile(context: Context, filename: String, contentBase64: String, mimeType: String): String {
            return try {
                // Sanitize filename to prevent path traversal:
                // - Strip any path separators (both / and \)
                // - Get only the basename (last segment after any separator)
                // - Reject empty or whitespace-only names
                val safeName = filename
                    .replace("\\", "/")
                    .substringAfterLast("/")
                    .trim()
                    .ifEmpty { "download" }

                // Write exclusively to the scoped cache/shared directory exposed by FileProvider
                val sharedDir = File(context.cacheDir, "shared")
                if (!sharedDir.exists() && !sharedDir.mkdirs()) {
                    Log.e(TAG, "downloadFile: could not create shared cache directory")
                    return "error:Could not prepare share directory"
                }
                val file = File(sharedDir, "${SHARE_TEMP_PREFIX}${UUID.randomUUID()}_$safeName")

                // Verify the canonical path is strictly within sharedDir/ (defense in depth)
                val canonicalRoot = sharedDir.canonicalPath.trimEnd(File.separatorChar) + File.separator
                if (!file.canonicalPath.startsWith(canonicalRoot)) {
                    Log.e(TAG, "downloadFile: path traversal attempt blocked: $filename")
                    return "error:Invalid file path"
                }

                ByteArrayInputStream(contentBase64.toByteArray(Charsets.US_ASCII)).use { encoded ->
                    Base64InputStream(encoded, android.util.Base64.NO_WRAP).use { decoded ->
                        file.outputStream().use { output ->
                            decoded.copyTo(output)
                        }
                    }
                }

                // Create URI for the file
                val uri = androidx.core.content.FileProvider.getUriForFile(
                    context,
                    "${context.packageName}.fileprovider",
                    file
                )

                // Create Share Intent
                val shareIntent = Intent(Intent.ACTION_SEND).apply {
                    type = mimeType
                    putExtra(Intent.EXTRA_STREAM, uri)
                    putExtra(Intent.EXTRA_TITLE, safeName)
                    addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                }

                // Launch chooser (share dialog)
                val chooserIntent = Intent.createChooser(shareIntent, "Save or share file")
                chooserIntent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                context.startActivity(chooserIntent)

                Log.d(TAG, "downloadFile: launched share for $safeName")
                "success"
            } catch (e: Exception) {
                Log.e(TAG, "downloadFile failed for $filename", e)
                "error:${e.message}"
            }
        }

        /**
         * Generic ContentResolver query for encrypt/decrypt operations.
         * All NIP-04/NIP-44 operations use the same query pattern with
         * columns: [content, pubkey, current_user].
         */
        private fun queryContentResolver(
            context: Context,
            signerPackage: String,
            method: String,
            content: String,
            pubkey: String,
            currentUser: String
        ): String? {
            if (validateSignerPackage(context, signerPackage) != null) {
                return null
            }
            return try {
                val uri = Uri.parse("content://$signerPackage.$method")
                val cursor = context.contentResolver.query(
                    uri,
                    arrayOf(content, pubkey, currentUser),
                    null,
                    null,
                    null
                ) ?: run {
                    Log.w(TAG, "$method: cursor is null for $signerPackage")
                    return null
                }

                cursor.use {
                    if (it.moveToFirst() && isRejectedResponse(it)) {
                        Log.d(TAG, "$method: rejected by $signerPackage")
                        return null
                    }
                    val resultIndex = it.getColumnIndex("result")
                    if (resultIndex > -1) it.getString(resultIndex) else null
                }
            } catch (e: Exception) {
                Log.e(TAG, "$method failed for $signerPackage", e)
                null
            }
        }

        private fun isRejectedResponse(cursor: android.database.Cursor): Boolean {
            val rejectedIndex = cursor.getColumnIndex("rejected")
            if (rejectedIndex < 0) {
                return false
            }
            return try {
                when (cursor.getType(rejectedIndex)) {
                    android.database.Cursor.FIELD_TYPE_INTEGER -> cursor.getInt(rejectedIndex) != 0
                    android.database.Cursor.FIELD_TYPE_STRING -> {
                        val value = cursor.getString(rejectedIndex)?.trim()?.lowercase(Locale.ROOT)
                        value == "1" || value == "true" || value == "yes"
                    }
                    else -> false
                }
            } catch (e: Exception) {
                Log.w(TAG, "Failed to read rejected column", e)
                false
            }
        }

        /**
         * Open file picker and return selected file content as base64.
         * Uses ACTION_OPEN_DOCUMENT for broad file selection.
         *
         * @return Base64-encoded file content with mime type, or "error:..." on failure
         */
        @JvmStatic
        fun pickFile(@Suppress("UNUSED_PARAMETER") context: Context): String {
            return try {
                val activity = synchronized(lock) { instance }
                if (activity == null) {
                    Log.e(TAG, "pickFile: no Activity instance")
                    return "error:no_instance"
                }

                synchronized(lock) {
                    if (filePickInFlight) {
                        return "error:already_in_flight"
                    }
                    filePickInFlight = true
                    pendingFileContent = null
                    pendingFileMimeType = null
                    filePickError = null
                }

                // Launch file picker with common file types
                activity.runOnUiThread {
                    try {
                        activity.filePickerLauncher.launch(arrayOf("*/*"))
                    } catch (e: Exception) {
                        Log.e(TAG, "pickFile UI launch failed", e)
                        synchronized(lock) {
                            filePickInFlight = false
                            filePickError = e.message ?: "Failed to launch file picker"
                        }
                    }
                }
                "picking"
            } catch (e: Exception) {
                Log.e(TAG, "pickFile failed", e)
                synchronized(lock) {
                    filePickInFlight = false
                }
                "error:${e.message}"
            }
        }

        /**
         * Open image picker from gallery.
         *
         * @return Base64-encoded image content with mime type, or "error:..." on failure
         */
        @JvmStatic
        fun pickImage(@Suppress("UNUSED_PARAMETER") context: Context): String {
            return try {
                val activity = synchronized(lock) { instance }
                if (activity == null) {
                    Log.e(TAG, "pickImage: no Activity instance")
                    return "error:no_instance"
                }

                synchronized(lock) {
                    if (filePickInFlight) {
                        return "error:already_in_flight"
                    }
                    filePickInFlight = true
                    pendingFileContent = null
                    pendingFileMimeType = null
                    filePickError = null
                }

                activity.runOnUiThread {
                    try {
                        activity.imagePickerLauncher.launch("image/*")
                    } catch (e: Exception) {
                        Log.e(TAG, "pickImage UI launch failed", e)
                        synchronized(lock) {
                            filePickInFlight = false
                            filePickError = e.message ?: "Failed to launch image picker"
                        }
                    }
                }
                "picking"
            } catch (e: Exception) {
                Log.e(TAG, "pickImage failed", e)
                synchronized(lock) {
                    filePickInFlight = false
                }
                "error:${e.message}"
            }
        }

        /**
         * Poll for file picker result.
         *
         * @return Base64-encoded content prefixed with mime type "mime|base64", "picking", "error:...", or "none"
         */
        @JvmStatic
        fun pollFileResult(@Suppress("UNUSED_PARAMETER") context: Context): String {
            return synchronized(lock) {
                when {
                    filePickInFlight -> "picking"
                    filePickError != null -> {
                        val error = filePickError
                        filePickError = null
                        "error:$error"
                    }
                    pendingFileContent != null && pendingFileMimeType != null -> {
                        val mimeType = pendingFileMimeType
                        val content = pendingFileContent
                        pendingFileMimeType = null
                        pendingFileContent = null
                        "$mimeType|$content"
                    }
                    else -> "none"
                }
            }
        }

        /**
         * Check if file picker is currently in flight.
         */
        @JvmStatic
        fun isFilePickInFlight(@Suppress("UNUSED_PARAMETER") context: Context): Boolean {
            return synchronized(lock) { filePickInFlight }
        }

        @JvmStatic
        fun setPlaybackQueue(
            context: Context,
            queueJson: String,
            startIndex: Int,
            playWhenReady: Boolean
        ): String {
            // NativeAudioBridge.setQueue already calls ensureServiceStarted()
            return NativeAudioBridge.setQueue(context, queueJson, startIndex, playWhenReady)
        }

        @JvmStatic
        fun playNativeAudio(context: Context): String {
            return NativeAudioBridge.play(context)
        }

        @JvmStatic
        fun pauseNativeAudio(context: Context): String {
            return NativeAudioBridge.pause(context)
        }

        @JvmStatic
        fun nextNativeTrack(context: Context): String {
            return NativeAudioBridge.skipNext(context)
        }

        @JvmStatic
        fun previousNativeTrack(context: Context): String {
            return NativeAudioBridge.skipPrevious(context)
        }

        @JvmStatic
        fun seekNativeAudio(context: Context, positionMs: Long): String {
            return NativeAudioBridge.seekTo(context, positionMs)
        }

        @JvmStatic
        fun setNativePlaybackSpeed(context: Context, speed: Float): String {
            return NativeAudioBridge.setPlaybackSpeed(context, speed)
        }

        @JvmStatic
        fun setNativeSkipSilence(context: Context, enabled: Boolean): String {
            return NativeAudioBridge.setSkipSilence(context, enabled)
        }

        @JvmStatic
        fun setNativeVoiceBoost(context: Context, enabled: Boolean): String {
            return NativeAudioBridge.setVoiceBoost(context, enabled)
        }

        @JvmStatic
        fun setNativeVolume(context: Context, volume: Float): String {
            return NativeAudioBridge.setVolume(context, volume)
        }

        @JvmStatic
        fun stopNativeAudio(context: Context): String {
            return NativeAudioBridge.stop(context)
        }

        @Volatile
        private var lastAppliedThemeDark: Boolean? = null

        private fun isUiModeNight(config: Configuration?): Boolean =
            ((config?.uiMode ?: 0) and Configuration.UI_MODE_NIGHT_MASK) ==
                Configuration.UI_MODE_NIGHT_YES

        @JvmStatic
        fun isSystemDarkMode(context: Context): Boolean = try {
            val activeActivity = synchronized(lock) { instance }
            val cfg = (activeActivity ?: context).resources?.configuration
            isUiModeNight(cfg)
        } catch (e: Throwable) {
            Log.w(TAG, "isSystemDarkMode failed", e)
            false
        }

        @JvmStatic
        fun setSystemBarsTheme(
            @Suppress("UNUSED_PARAMETER") context: Context,
            isDark: Boolean,
        ): String = try {
            lastAppliedThemeDark = isDark
            val activeActivity = synchronized(lock) { instance }
            if (activeActivity == null) {
                "error:no_activity"
            } else {
                activeActivity.runOnUiThread {
                    try {
                        val controller = WindowCompat.getInsetsController(
                            activeActivity.window,
                            activeActivity.window.decorView,
                        )
                        controller.isAppearanceLightStatusBars = !isDark
                        controller.isAppearanceLightNavigationBars = !isDark
                        activeActivity.attachedWebView?.let { webView ->
                            activeActivity.injectThemeToWebView(webView, isDark)
                        }
                    } catch (e: Throwable) {
                        Log.w(TAG, "setSystemBarsTheme UI update failed", e)
                    }
                }
                "ok"
            }
        } catch (e: Throwable) {
            Log.e(TAG, "setSystemBarsTheme failed", e)
            "error:${e.message ?: "setSystemBarsTheme failed"}"
        }

        /**
         * Toggle [WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON] on the active Activity window.
         * Called from Rust (`platform::wake_lock`) via JNI.
         */
        @JvmStatic
        fun setKeepScreenOn(context: Context, enabled: Boolean): String = try {
            val activeActivity = synchronized(lock) { instance } ?: (context as? Activity)
            if (activeActivity == null) {
                "error:no_activity"
            } else {
                activeActivity.runOnUiThread {
                    try {
                        if (enabled) {
                            activeActivity.window?.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                        } else {
                            activeActivity.window?.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                        }
                    } catch (e: Throwable) {
                        Log.w(TAG, "setKeepScreenOn UI update failed", e)
                    }
                }
                "ok"
            }
        } catch (e: Throwable) {
            Log.e(TAG, "setKeepScreenOn failed", e)
            "error:${e.message ?: "keep screen on failed"}"
        }

        /**
         * Speak text via pure AOSP Android TextToSpeech.
         * Called from Rust (`platform::tts`) via JNI.
         */
        @JvmStatic
        fun speakText(context: Context, text: String): String =
            TextToSpeechBridge.speak(context, text)

        /**
         * Speak text via pure AOSP Android TextToSpeech and block the calling
         * background thread until the utterance finishes, errors, or is stopped.
         * Called from Rust (`platform::tts::speak_and_wait`) via `spawn_blocking`.
         */
        @JvmStatic
        fun speakTextAndWait(context: Context, text: String): String =
            TextToSpeechBridge.speakAndAwait(context, text)

        /**
         * Stop any active Android TextToSpeech utterance.
         * Called from Rust (`platform::tts`) via JNI.
         */
        @JvmStatic
        fun stopSpeaking(context: Context): String {
            val _unused = context
            return TextToSpeechBridge.stop()
        }

        @JvmStatic
        fun clearNativeAudioQueue(context: Context): String {
            return NativeAudioBridge.clearQueue(context)
        }

        @JvmStatic
        fun getNativePlaybackSnapshot(context: Context): String {
            return NativeAudioBridge.getSnapshot(context)
        }

        @JvmStatic
        fun saveBrowseCache(context: Context, key: String, json: String): String {
            return AutoMediaBridge.saveBrowseCache(context, key, json)
        }

        @JvmStatic
        fun saveBrowsePosition(context: Context, mediaId: String, positionMs: Long): String {
            return AutoMediaBridge.saveBrowsePosition(context, mediaId, positionMs)
        }

        @JvmStatic
        fun copyToClipboard(context: Context, text: String): String {
            return try {
                val clipboard = context.getSystemService(Context.CLIPBOARD_SERVICE)
                    as android.content.ClipboardManager
                val clip = android.content.ClipData.newPlainText("text", text)
                clipboard.setPrimaryClip(clip)
                "success"
            } catch (e: Exception) {
                Log.e(TAG, "copyToClipboard failed", e)
                "error:${e.message}"
            }
        }

        @JvmStatic
        fun readFromClipboard(context: Context): String {
            return try {
                val clipboard = context.getSystemService(Context.CLIPBOARD_SERVICE)
                    as android.content.ClipboardManager
                if (!clipboard.hasPrimaryClip()) return "empty"
                val item = clipboard.primaryClip?.getItemAt(0) ?: return "empty"
                val text = item.text?.toString() ?: return "empty"
                text
            } catch (e: Exception) {
                Log.e(TAG, "readFromClipboard failed", e)
                "error:${e.message}"
            }
        }

        private const val GOOGLE_WEB_CLIENT_ID =
            "665414552910-b0b9mu4guac4bk9hdoc751uqqmd6irum.apps.googleusercontent.com"
        private const val DRIVE_APPDATA_SCOPE = "https://www.googleapis.com/auth/drive.appdata"
        private const val DRIVE_FILES_URL = "https://www.googleapis.com/drive/v3/files"
        private const val DRIVE_UPLOAD_URL = "https://www.googleapis.com/upload/drive/v3/files"
        private const val BACKUP_PREFIX = "nostrblue_backup_"
        private const val BACKUP_SUFFIX = ".bin"

        private const val GOOGLE_TOKENINFO_URL = "https://oauth2.googleapis.com/tokeninfo"
        private const val NEST_CHANNEL_ID = "nostr_blue_nests"
        private const val NEST_NOTIFICATION_ID = 4102

        @Volatile
        private var driveHttpClient: okhttp3.OkHttpClient = buildDriveHttpClientForSpec(null)

        @JvmStatic
        fun getMediaHttpClient(): okhttp3.OkHttpClient = driveHttpClient

        private fun isOnionHost(host: String): Boolean {
            val clean = host.trim().trim('[', ']').trimEnd('.')
            return clean.length > ".onion".length && clean.endsWith(".onion", ignoreCase = true)
        }

        private fun hexNibble(b: Int): Int = when (b) {
            in '0'.code..'9'.code -> b - '0'.code
            in 'a'.code..'f'.code -> b - 'a'.code + 10
            in 'A'.code..'F'.code -> b - 'A'.code + 10
            else -> -1
        }

        private fun percentDecode(input: String): String {
            val bytes = input.toByteArray(Charsets.UTF_8)
            val out = java.io.ByteArrayOutputStream(bytes.size)
            var i = 0
            while (i < bytes.size) {
                if (bytes[i] == '%'.code.toByte() && i + 2 < bytes.size) {
                    val hi = hexNibble(bytes[i + 1].toInt() and 0xFF)
                    val lo = hexNibble(bytes[i + 2].toInt() and 0xFF)
                    if (hi >= 0 && lo >= 0) {
                        out.write((hi shl 4) or lo)
                        i += 3
                        continue
                    }
                }
                out.write(bytes[i].toInt() and 0xFF)
                i += 1
            }
            return String(out.toByteArray(), Charsets.UTF_8)
        }

        private fun redactProxyUrlForLog(raw: String): String {
            val trimmed = raw.trim()
            val schemeIdx = trimmed.indexOf("://")
            if (schemeIdx >= 0) {
                val scheme = trimmed.substring(0, schemeIdx)
                val rest = trimmed.substring(schemeIdx + 3)
                val slashIdx = rest.indexOf('/')
                val authority = if (slashIdx >= 0) rest.substring(0, slashIdx) else rest
                val suffix = if (slashIdx >= 0) rest.substring(slashIdx) else ""
                val atIdx = authority.lastIndexOf('@')
                if (atIdx >= 0) {
                    return "$scheme://***@${authority.substring(atIdx + 1)}$suffix"
                }
                return trimmed
            }
            val atIdx = trimmed.lastIndexOf('@')
            return if (atIdx >= 0) "***@${trimmed.substring(atIdx + 1)}" else trimmed
        }

        private class HttpsProxySocket(
            private val proxyHost: String,
            private val proxyPort: Int,
        ) : java.net.Socket() {
            @Volatile
            private var tlsSocket: javax.net.ssl.SSLSocket? = null
            @Volatile
            private var pendingSoTimeout: Int = 0
            @Volatile
            private var pendingTcpNoDelay: Boolean? = null

            private fun requireTls(): javax.net.ssl.SSLSocket =
                tlsSocket ?: throw IOException("HTTPS proxy socket is not connected")

            override fun connect(endpoint: java.net.SocketAddress?, timeout: Int) {
                val effectiveTimeout = if (timeout > 0) timeout else 15_000
                val plain = java.net.Socket()
                val ssl: javax.net.ssl.SSLSocket
                try {
                    val proxyAddr = endpoint ?: java.net.InetSocketAddress(proxyHost, proxyPort)
                    plain.connect(proxyAddr, effectiveTimeout)
                    val sslFactory =
                        javax.net.ssl.SSLSocketFactory.getDefault() as javax.net.ssl.SSLSocketFactory
                    ssl = sslFactory.createSocket(
                        plain,
                        proxyHost,
                        proxyPort,
                        true
                    ) as javax.net.ssl.SSLSocket
                } catch (e: Exception) {
                    try {
                        plain.close()
                    } catch (_: Exception) {
                    }
                    throw if (e is IOException) e else IOException("HTTPS proxy socket setup failed", e)
                }
                try {
                    val params = ssl.sslParameters
                    params.endpointIdentificationAlgorithm = "HTTPS"
                    ssl.sslParameters = params
                    ssl.soTimeout = effectiveTimeout
                    ssl.startHandshake()
                    if (!javax.net.ssl.HttpsURLConnection.getDefaultHostnameVerifier()
                            .verify(proxyHost, ssl.session)
                    ) {
                        throw javax.net.ssl.SSLPeerUnverifiedException(
                            "HTTPS proxy certificate hostname mismatch for $proxyHost"
                        )
                    }
                    ssl.soTimeout = pendingSoTimeout
                    pendingTcpNoDelay?.let { ssl.tcpNoDelay = it }
                    tlsSocket = ssl
                } catch (e: Exception) {
                    try {
                        ssl.close()
                    } catch (_: Exception) {
                    }
                    throw if (e is IOException) e else IOException("HTTPS proxy TLS handshake failed", e)
                }
            }

            override fun connect(endpoint: java.net.SocketAddress?) = connect(endpoint, 0)
            override fun getInputStream(): java.io.InputStream = requireTls().inputStream
            override fun getOutputStream(): java.io.OutputStream = requireTls().outputStream
            override fun close() {
                tlsSocket?.close()
                super.close()
            }
            override fun isClosed(): Boolean = tlsSocket?.isClosed ?: super.isClosed()
            override fun isConnected(): Boolean = tlsSocket?.isConnected ?: false
            override fun isBound(): Boolean = tlsSocket?.isBound ?: false
            override fun isInputShutdown(): Boolean = tlsSocket?.isInputShutdown ?: false
            override fun isOutputShutdown(): Boolean = tlsSocket?.isOutputShutdown ?: false
            override fun shutdownInput() {
                try {
                    tlsSocket?.shutdownInput()
                } catch (_: UnsupportedOperationException) {
                }
            }
            override fun shutdownOutput() {
                try {
                    tlsSocket?.shutdownOutput()
                } catch (_: UnsupportedOperationException) {
                }
            }
            override fun setSoTimeout(timeout: Int) {
                pendingSoTimeout = timeout
                tlsSocket?.soTimeout = timeout
            }
            override fun getSoTimeout(): Int = tlsSocket?.soTimeout ?: pendingSoTimeout
            override fun setTcpNoDelay(on: Boolean) {
                pendingTcpNoDelay = on
                tlsSocket?.tcpNoDelay = on
            }
            override fun getTcpNoDelay(): Boolean =
                tlsSocket?.tcpNoDelay ?: (pendingTcpNoDelay ?: false)
            override fun getInetAddress(): java.net.InetAddress? = tlsSocket?.inetAddress
            override fun getLocalAddress(): java.net.InetAddress =
                tlsSocket?.localAddress ?: super.getLocalAddress()
            override fun getPort(): Int = tlsSocket?.port ?: 0
            override fun getLocalPort(): Int = tlsSocket?.localPort ?: -1
            override fun getRemoteSocketAddress(): java.net.SocketAddress? =
                tlsSocket?.remoteSocketAddress
            override fun getLocalSocketAddress(): java.net.SocketAddress? =
                tlsSocket?.localSocketAddress
        }

        private class HttpsProxySocketFactory(
            private val proxyHost: String,
            private val proxyPort: Int,
        ) : javax.net.SocketFactory() {
            override fun createSocket(): java.net.Socket = HttpsProxySocket(proxyHost, proxyPort)
            override fun createSocket(host: String, port: Int): java.net.Socket =
                HttpsProxySocket(proxyHost, proxyPort).apply {
                    connect(java.net.InetSocketAddress.createUnresolved(host, port), 15_000)
                }
            override fun createSocket(
                host: String,
                port: Int,
                localHost: java.net.InetAddress,
                localPort: Int,
            ): java.net.Socket = createSocket(host, port)
            override fun createSocket(host: java.net.InetAddress, port: Int): java.net.Socket =
                HttpsProxySocket(proxyHost, proxyPort).apply {
                    connect(java.net.InetSocketAddress(host, port), 15_000)
                }
            override fun createSocket(
                address: java.net.InetAddress,
                port: Int,
                localAddress: java.net.InetAddress,
                localPort: Int,
            ): java.net.Socket = createSocket(address, port)
        }

        private class Socks5hSocket(
            private val proxyHost: String,
            private val proxyPort: Int,
            private val onionOnly: Boolean,
            private val username: String? = null,
            private val password: String? = null
        ) : java.net.Socket() {
            override fun connect(endpoint: java.net.SocketAddress?, timeout: Int) {
                val target = endpoint as? java.net.InetSocketAddress
                    ?: throw IOException("Unsupported socket endpoint: $endpoint")
                val targetHost = target.hostString
                val isOnion = isOnionHost(targetHost)
                if (onionOnly && !isOnion) {
                    super.connect(target, timeout)
                    return
                }
                val cleanHost = targetHost.trim().trim('[', ']')
                val dialHost = if (isOnion) cleanHost.trimEnd('.') else cleanHost
                val hostBytes = dialHost.toByteArray(Charsets.UTF_8)
                if (hostBytes.isEmpty() || hostBytes.size > 255) {
                    throw IOException("Invalid SOCKS5h target host length: ${hostBytes.size}")
                }
                val targetPort = target.port
                super.connect(java.net.InetSocketAddress(proxyHost, proxyPort), timeout)
                val handshakeTimeout = if (timeout > 0) timeout else 15_000
                soTimeout = handshakeTimeout
                try {
                    val out = getOutputStream()
                    val inp = java.io.DataInputStream(getInputStream())
                    val hasAuth = username != null || password != null
                    if (hasAuth) {
                        val uBytes = (username ?: "").toByteArray(Charsets.UTF_8)
                        val pBytes = (password ?: "").toByteArray(Charsets.UTF_8)
                        if (uBytes.size > 255 || pBytes.size > 255) {
                            throw IOException("SOCKS5h credentials exceed RFC 1929 255-byte limit")
                        }
                        // RFC 1928 method negotiation: VER=5, NMETHODS=2, NO AUTH(0x00), USERNAME/PASSWORD(0x02)
                        out.write(byteArrayOf(0x05, 0x02, 0x00, 0x02))
                        out.flush()
                        val ver = inp.readUnsignedByte()
                        val method = inp.readUnsignedByte()
                        if (ver != 0x05 || (method != 0x00 && method != 0x02)) {
                            throw IOException("SOCKS5h auth negotiation failed: ver=$ver method=$method")
                        }
                        if (method == 0x02) {
                            // RFC 1929 username/password subnegotiation
                            val authReq = ByteArray(3 + uBytes.size + pBytes.size)
                            authReq[0] = 0x01
                            authReq[1] = uBytes.size.toByte()
                            System.arraycopy(uBytes, 0, authReq, 2, uBytes.size)
                            authReq[2 + uBytes.size] = pBytes.size.toByte()
                            System.arraycopy(pBytes, 0, authReq, 3 + uBytes.size, pBytes.size)
                            out.write(authReq)
                            out.flush()
                            val authVer = inp.readUnsignedByte()
                            val authStatus = inp.readUnsignedByte()
                            if (authVer != 0x01 || authStatus != 0x00) {
                                throw IOException("SOCKS5h authentication rejected: ver=$authVer status=$authStatus")
                            }
                        }
                    } else {
                        // RFC 1928 method negotiation: VER=5, NMETHODS=1, NO AUTH(0x00)
                        out.write(byteArrayOf(0x05, 0x01, 0x00))
                        out.flush()
                        val ver = inp.readUnsignedByte()
                        val method = inp.readUnsignedByte()
                        if (ver != 0x05 || method != 0x00) {
                            throw IOException("SOCKS5h auth negotiation failed: ver=$ver method=$method")
                        }
                    }
                    // RFC 1928 CONNECT request with ATYP=0x03 (DOMAINNAME) so DNS resolves at proxy
                    val req = ByteArray(7 + hostBytes.size)
                    req[0] = 0x05
                    req[1] = 0x01 // CONNECT
                    req[2] = 0x00 // RSV
                    req[3] = 0x03 // DOMAINNAME
                    req[4] = hostBytes.size.toByte()
                    System.arraycopy(hostBytes, 0, req, 5, hostBytes.size)
                    req[5 + hostBytes.size] = ((targetPort shr 8) and 0xFF).toByte()
                    req[6 + hostBytes.size] = (targetPort and 0xFF).toByte()
                    out.write(req)
                    out.flush()
                    val repVer = inp.readUnsignedByte()
                    val repCode = inp.readUnsignedByte()
                    inp.readUnsignedByte() // RSV
                    val atyp = inp.readUnsignedByte()
                    if (repVer != 0x05 || repCode != 0x00) {
                        throw IOException("SOCKS5h connect failed: ver=$repVer rep=$repCode")
                    }
                    val drainLen = when (atyp) {
                        0x01 -> 4 + 2
                        0x04 -> 16 + 2
                        0x03 -> inp.readUnsignedByte() + 2
                        else -> throw IOException("SOCKS5h unknown ATYP=$atyp")
                    }
                    inp.readFully(ByteArray(drainLen))
                } finally {
                    soTimeout = 0
                }
            }
        }

        private class Socks5hSocketFactory(
            private val proxyHost: String,
            private val proxyPort: Int,
            private val onionOnly: Boolean,
            private val username: String? = null,
            private val password: String? = null
        ) : javax.net.SocketFactory() {
            override fun createSocket(): java.net.Socket =
                Socks5hSocket(proxyHost, proxyPort, onionOnly, username, password)

            override fun createSocket(host: String, port: Int): java.net.Socket =
                Socks5hSocket(proxyHost, proxyPort, onionOnly, username, password).apply {
                    connect(java.net.InetSocketAddress.createUnresolved(host, port), 15_000)
                }

            override fun createSocket(
                host: String,
                port: Int,
                localHost: java.net.InetAddress,
                localPort: Int
            ): java.net.Socket = createSocket(host, port)

            override fun createSocket(host: java.net.InetAddress, port: Int): java.net.Socket =
                Socks5hSocket(proxyHost, proxyPort, onionOnly, username, password).apply {
                    connect(java.net.InetSocketAddress(host, port), 15_000)
                }

            override fun createSocket(
                address: java.net.InetAddress,
                port: Int,
                localAddress: java.net.InetAddress,
                localPort: Int
            ): java.net.Socket = createSocket(address, port)
        }

        private class RemoteOnlyDns(private val onionOnly: Boolean) : okhttp3.Dns {
            override fun lookup(hostname: String): List<java.net.InetAddress> {
                if (onionOnly && !isOnionHost(hostname)) {
                    return okhttp3.Dns.SYSTEM.lookup(hostname)
                }
                return listOf(java.net.InetAddress.getByAddress(hostname, byteArrayOf(10, 0, 0, 1)))
            }
        }

        private data class ProxyEndpoint(
            val host: String,
            val port: Int,
            val username: String?,
            val password: String?
        )

        private fun parseProxyEndpoint(authority: String, defaultPort: Int? = null): ProxyEndpoint? {
            val trimmed = authority.trim()
            if (trimmed.isEmpty() || trimmed.any { it.isWhitespace() || it.isISOControl() }) {
                return null
            }
            val clean = trimmed
                .substringBefore('/')
                .substringBefore('?')
                .substringBefore('#')
            if (clean.isEmpty()) {
                return null
            }
            var username: String? = null
            var password: String? = null
            val hostPort = if (clean.contains('@')) {
                val atIdx = clean.lastIndexOf('@')
                val userInfo = clean.substring(0, atIdx)
                val hostPart = clean.substring(atIdx + 1)
                val sep = userInfo.indexOf(':')
                val rawUser = if (sep >= 0) userInfo.substring(0, sep) else userInfo
                val rawPass = if (sep >= 0) userInfo.substring(sep + 1) else null
                username = if (rawUser.isNotEmpty()) percentDecode(rawUser) else null
                password = rawPass?.let { percentDecode(it) }
                hostPart
            } else {
                clean
            }
            if (hostPort.isEmpty() || hostPort.contains('@')) return null
            val host: String
            val port: Int
            if (hostPort.startsWith('[')) {
                val closeIdx = hostPort.indexOf(']')
                if (closeIdx <= 1) return null
                host = hostPort.substring(1, closeIdx)
                val rest = hostPort.substring(closeIdx + 1)
                port = when {
                    rest.isEmpty() -> defaultPort ?: return null
                    rest.startsWith(':') -> rest.substring(1).toIntOrNull() ?: return null
                    else -> return null
                }
            } else {
                val colon = hostPort.lastIndexOf(':')
                if (colon >= 0) {
                    if (hostPort.indexOf(':') != colon || colon == 0) return null
                    host = hostPort.substring(0, colon)
                    port = hostPort.substring(colon + 1).toIntOrNull() ?: return null
                } else {
                    host = hostPort
                    port = defaultPort ?: return null
                }
            }
            if (port !in 1..65535 || host.isEmpty()) return null
            return ProxyEndpoint(host, port, username, password)
        }

        private fun buildDriveHttpClientForSpec(spec: String?): okhttp3.OkHttpClient {
            val builder = okhttp3.OkHttpClient.Builder()
                .connectTimeout(15, TimeUnit.SECONDS)
                .readTimeout(30, TimeUnit.SECONDS)
                .writeTimeout(30, TimeUnit.SECONDS)
            val trimmed = spec?.trim().orEmpty()
            if (trimmed.isEmpty()) {
                return builder.build()
            }
            return when {
                trimmed.startsWith("http://", ignoreCase = true) -> {
                    val parsed = parseProxyEndpoint(
                        trimmed.substring("http://".length),
                        defaultPort = 80
                    )
                    if (parsed == null) {
                        buildFailClosedClient("Invalid HTTP proxy configuration")
                    } else {
                        builder.proxy(
                            java.net.Proxy(
                                java.net.Proxy.Type.HTTP,
                                java.net.InetSocketAddress.createUnresolved(parsed.host, parsed.port)
                            )
                        )
                        if (parsed.username != null || parsed.password != null) {
                            val creds = Credentials.basic(parsed.username.orEmpty(), parsed.password.orEmpty())
                            builder.proxyAuthenticator { _, response ->
                                if (response.request.header("Proxy-Authorization") != null) {
                                    null
                                } else {
                                    response.request.newBuilder()
                                        .header("Proxy-Authorization", creds)
                                        .build()
                                }
                            }
                        }
                        builder.build()
                    }
                }
                trimmed.startsWith("https://", ignoreCase = true) -> {
                    val parsed = parseProxyEndpoint(
                        trimmed.substring("https://".length),
                        defaultPort = 443
                    )
                    if (parsed == null) {
                        buildFailClosedClient("Invalid HTTPS proxy configuration")
                    } else {
                        builder
                            .proxy(
                                java.net.Proxy(
                                    java.net.Proxy.Type.HTTP,
                                    java.net.InetSocketAddress.createUnresolved(parsed.host, parsed.port)
                                )
                            )
                            .socketFactory(HttpsProxySocketFactory(parsed.host, parsed.port))
                        if (parsed.username != null || parsed.password != null) {
                            val creds = Credentials.basic(parsed.username.orEmpty(), parsed.password.orEmpty())
                            builder.proxyAuthenticator { _, response ->
                                if (response.request.header("Proxy-Authorization") != null) {
                                    null
                                } else {
                                    response.request.newBuilder()
                                        .header("Proxy-Authorization", creds)
                                        .build()
                                }
                            }
                        }
                        builder.build()
                    }
                }
                trimmed.startsWith("onion://", ignoreCase = true) -> {
                    val parsed = parseProxyEndpoint(trimmed.substring("onion://".length))
                    if (parsed == null) {
                        buildFailClosedClient("Invalid onion proxy configuration")
                    } else {
                        builder
                            .proxy(java.net.Proxy.NO_PROXY)
                            .socketFactory(
                                Socks5hSocketFactory(
                                    parsed.host,
                                    parsed.port,
                                    onionOnly = true,
                                    username = parsed.username,
                                    password = parsed.password
                                )
                            )
                            .dns(RemoteOnlyDns(onionOnly = true))
                            .build()
                    }
                }
                trimmed.startsWith("socks5h://", ignoreCase = true) ||
                    trimmed.startsWith("socks5://", ignoreCase = true) ||
                    !trimmed.contains("://") -> {
                    val raw = when {
                        trimmed.startsWith("socks5h://", ignoreCase = true) ->
                            trimmed.substring("socks5h://".length)
                        trimmed.startsWith("socks5://", ignoreCase = true) ->
                            trimmed.substring("socks5://".length)
                        else -> trimmed
                    }
                    val parsed = parseProxyEndpoint(raw)
                    if (parsed == null) {
                        buildFailClosedClient("Invalid SOCKS5h proxy configuration")
                    } else {
                        builder
                            .proxy(java.net.Proxy.NO_PROXY)
                            .socketFactory(
                                Socks5hSocketFactory(
                                    parsed.host,
                                    parsed.port,
                                    onionOnly = false,
                                    username = parsed.username,
                                    password = parsed.password
                                )
                            )
                            .dns(RemoteOnlyDns(onionOnly = false))
                            .build()
                    }
                }
                else -> buildFailClosedClient("Unsupported proxy scheme in configuration")
            }
        }

        private fun buildFailClosedClient(reason: String): okhttp3.OkHttpClient {
            Log.e(TAG, "Proxy configuration error (failing closed): $reason")
            return okhttp3.OkHttpClient.Builder()
                .addInterceptor { throw IOException("$reason — failing closed to protect privacy") }
                .build()
        }

        @Volatile
        private var activeProxySpec: String? = null

        @JvmStatic
        fun getActiveProxySpec(): String? = activeProxySpec

        @JvmStatic
        fun setOkHttpProxy(spec: String?) {
            val cleaned = spec?.trim()?.takeIf { it.isNotEmpty() }
            activeProxySpec = cleaned
            val client = buildDriveHttpClientForSpec(spec)
            driveHttpClient = client
            AutoMediaBridge.setHttpClient(client)
            synchronized(lock) { instance }?.let { act ->
                NotificationCatchUpWorker.saveActiveProxySpec(act.applicationContext, cleaned)
            }
        }

        private fun buildWebViewProxyConfig(ruleUrl: String): ProxyConfig =
            ProxyConfig.Builder()
                .addProxyRule(ruleUrl)
                .addBypassRule("127.0.0.1")
                .addBypassRule("localhost")
                .addBypassRule("*.localhost")
                .addBypassRule("dioxus.localhost")
                .addBypassRule("nsite.localhost")
                .build()

        @JvmStatic
        fun setWebViewProxy(bridgeUrl: String?) {
            val trimmed = bridgeUrl?.trim().orEmpty()
            val safeLogUrl = redactProxyUrlForLog(trimmed)
            val mainLooper = Looper.getMainLooper()
            val onMainThread = Looper.myLooper() == mainLooper
            val latch = if (onMainThread) null else CountDownLatch(1)

            val applyTask = Runnable {
                try {
                    if (!WebViewFeature.isFeatureSupported(WebViewFeature.PROXY_OVERRIDE)) {
                        Log.w(TAG, "WebView PROXY_OVERRIDE not supported on this device")
                        latch?.countDown()
                        return@Runnable
                    }
                    val controller = ProxyController.getInstance()
                    val executor = java.util.concurrent.Executor { r -> r.run() }
                    if (trimmed.isEmpty()) {
                        controller.clearProxyOverride(executor) {
                            Log.i(TAG, "Cleared Android WebView proxy override")
                            latch?.countDown()
                        }
                    } else {
                        // Fail closed (no .addDirect() fallback) while bypassing only local
                        // loopback & Dioxus/nsite internal hosts.
                        try {
                            val config = buildWebViewProxyConfig(trimmed)
                            controller.setProxyOverride(config, executor) {
                                Log.i(TAG, "Applied Android WebView proxy override via $safeLogUrl")
                                latch?.countDown()
                            }
                        } catch (e: Exception) {
                            Log.e(
                                TAG,
                                "Failed to apply Android WebView proxy override ($safeLogUrl); installing fail-closed rule",
                                e
                            )
                            try {
                                val failClosed = buildWebViewProxyConfig("http://127.0.0.1:1")
                                controller.setProxyOverride(failClosed, executor) {
                                    Log.w(
                                        TAG,
                                        "Installed fail-closed Android WebView proxy override (http://127.0.0.1:1)"
                                    )
                                    latch?.countDown()
                                }
                            } catch (fallbackErr: Exception) {
                                Log.e(
                                    TAG,
                                    "Failed to install fail-closed Android WebView proxy override",
                                    fallbackErr
                                )
                                latch?.countDown()
                            }
                        }
                    }
                } catch (e: Exception) {
                    Log.e(TAG, "Failed to update Android WebView proxy override", e)
                    latch?.countDown()
                }
            }

            if (onMainThread) {
                applyTask.run()
            } else {
                val posted = Handler(mainLooper).post(applyTask)
                if (!posted) {
                    Log.e(TAG, "Failed to post Android WebView proxy override to main Looper")
                    return
                }
                val completed = try {
                    latch!!.await(2, TimeUnit.SECONDS)
                } catch (_: InterruptedException) {
                    Thread.currentThread().interrupt()
                    false
                }
                if (!completed) {
                    Log.w(TAG, "Timed out waiting for Android WebView proxy override application (2s)")
                }
            }
        }

        private fun jsonError(msg: String?): String =
            org.json.JSONObject().put("error", msg ?: "Unknown error").toString()

        private fun isSafeDriveFileId(fileId: String): Boolean =
            fileId.isNotEmpty() && fileId.length <= 256 && fileId.all { c ->
                c.isLetterOrDigit() || c == '-' || c == '_'
            }

        @JvmStatic
        fun signInWithGoogle(context: Context): String {
            return try {
                val activity = synchronized(lock) { instance }
                    ?: return jsonError("No active MainActivity")
                kotlinx.coroutines.runBlocking {
                    CloudAuthBridge.signInWithGoogle(
                        activity = activity,
                        context = context,
                        httpClient = driveHttpClient,
                        webClientId = GOOGLE_WEB_CLIENT_ID,
                        driveAppDataScope = DRIVE_APPDATA_SCOPE,
                        tokenInfoUrl = GOOGLE_TOKENINFO_URL,
                    )
                }
            } catch (e: Exception) {
                Log.e(TAG, "signInWithGoogle failed", e)
                jsonError(e.message)
            }
        }

        private val allowedDriveHosts = setOf("www.googleapis.com", "upload.googleapis.com")
        private const val MAX_DRIVE_RESPONSE_BYTES = 1 * 1024 * 1024 // 1 MiB
        private const val MAX_DRIVE_ERROR_BYTES = 64 * 1024 // 64 KiB

        private fun readBoundedResponseString(
            response: okhttp3.Response,
            maxBytes: Int = MAX_DRIVE_RESPONSE_BYTES,
        ): String {
            val body = response.body ?: return ""
            val contentLength = body.contentLength()
            if (contentLength > maxBytes.toLong()) {
                throw IOException("Drive response exceeds $maxBytes byte limit")
            }
            val input = body.byteStream()
            val out = java.io.ByteArrayOutputStream()
            val buf = ByteArray(8192)
            var total = 0L
            while (true) {
                val n = input.read(buf)
                if (n < 0) break
                total += n
                if (total > maxBytes.toLong()) {
                    throw IOException("Drive response exceeds $maxBytes byte limit")
                }
                out.write(buf, 0, n)
            }
            return String(out.toByteArray(), Charsets.UTF_8)
        }

        private fun driveApiClient(): okhttp3.OkHttpClient {
            return driveHttpClient.newBuilder()
                .followRedirects(false)
                .followSslRedirects(false)
                .addInterceptor { chain ->
                    val response = chain.proceed(chain.request())
                    if (response.isRedirect) {
                        val loc = response.header("Location")
                        val target = loc?.let { response.request.url.resolve(it) }
                        val host = target?.host?.lowercase()
                        if (target == null || !target.isHttps || host !in allowedDriveHosts) {
                            response.close()
                            throw IOException("Blocked Drive redirect to untrusted host")
                        }
                        response.close()
                        val redirected = chain.request().newBuilder().url(target).build()
                        return@addInterceptor chain.proceed(redirected)
                    }
                    response
                }
                .build()
        }

        @JvmStatic
        fun listDriveBackups(context: Context, accessToken: String): String {
            return try {
                val query = java.net.URLEncoder.encode("name contains '$BACKUP_PREFIX'", "UTF-8")
                val entries = mutableListOf<org.json.JSONObject>()
                val apiClient = driveApiClient()
                var pageToken: String? = null
                val maxPages = 20
                for (page in 0 until maxPages) {
                    val base = "$DRIVE_FILES_URL?spaces=appDataFolder&q=$query&orderBy=modifiedTime%20desc&fields=nextPageToken,files(id,name,modifiedTime)&pageSize=100"
                    val url = if (pageToken.isNullOrBlank()) {
                        base
                    } else {
                        "$base&pageToken=${java.net.URLEncoder.encode(pageToken, "UTF-8")}"
                    }
                    val request = okhttp3.Request.Builder()
                        .url(url)
                        .header("Authorization", "Bearer $accessToken")
                        .get()
                        .build()
                    var nextToken: String? = null
                    apiClient.newCall(request).execute().use { response ->
                        if (!response.isSuccessful) {
                            return jsonError("Drive list failed: ${response.code}")
                        }
                        val body = readBoundedResponseString(response).ifEmpty { "{}" }
                        val json = org.json.JSONObject(body)
                        val files = json.optJSONArray("files") ?: org.json.JSONArray()
                        for (i in 0 until files.length()) {
                            val file = files.getJSONObject(i)
                            val entry = org.json.JSONObject()
                            entry.put("fileId", file.getString("id"))
                            entry.put("name", file.getString("name"))
                            entry.put("modifiedTime", file.optString("modifiedTime", ""))
                            entries.add(entry)
                        }
                        nextToken = json.optString("nextPageToken", "").ifBlank { null }
                    }
                    pageToken = nextToken
                    if (pageToken == null) break
                }
                entries.sortByDescending { it.optString("modifiedTime", "") }
                val result = org.json.JSONArray()
                for (entry in entries) {
                    result.put(entry)
                }
                result.toString()
            } catch (e: Exception) {
                Log.e(TAG, "listDriveBackups failed", e)
                jsonError(e.message)
            }
        }

        @JvmStatic
        fun uploadDriveBackup(context: Context, accessToken: String, combinedArg: String): String {
            return try {
                val parts = combinedArg.split("|", limit = 2)
                val npub = parts[0]
                val payload = parts.getOrElse(1) { "" }
                val filename = BACKUP_PREFIX + npub + BACKUP_SUFFIX

                val oldFileIds = mutableListOf<String>()
                try {
                    val listResult = listDriveBackups(context, accessToken)
                    val arr = org.json.JSONArray(listResult)
                    for (i in 0 until arr.length()) {
                        val f = arr.getJSONObject(i)
                        if (f.getString("name") == filename) {
                            oldFileIds.add(f.getString("fileId"))
                        }
                    }
                } catch (e: Exception) {
                    Log.w(TAG, "Failed to list existing backups for cleanup", e)
                }

                val metadata = org.json.JSONObject()
                    .put("name", filename)
                    .put("parents", JSONArray().put("appDataFolder"))
                    .toString()
                val multipartBody = okhttp3.MultipartBody.Builder()
                    .setType("multipart/related".toMediaType())
                    .addPart(metadata.toRequestBody("application/json; charset=UTF-8".toMediaType()))
                    .addPart(payload.toRequestBody("application/octet-stream".toMediaType()))
                    .build()

                val request = okhttp3.Request.Builder()
                    .url("$DRIVE_UPLOAD_URL?uploadType=multipart")
                    .header("Authorization", "Bearer $accessToken")
                    .post(multipartBody)
                    .build()
                driveApiClient().newCall(request).execute().use { response ->
                    if (!response.isSuccessful) {
                        val errorBody = try {
                            readBoundedResponseString(response, MAX_DRIVE_ERROR_BYTES)
                        } catch (_: Exception) {
                            ""
                        }
                        return jsonError("Upload failed: ${response.code} $errorBody")
                    }
                }

                val failedDeletes = mutableListOf<String>()
                for (oldId in oldFileIds) {
                    try {
                        val delRes = deleteDriveBackup(context, accessToken, oldId)
                        val parsed = org.json.JSONObject(delRes)
                        if (parsed.has("error")) {
                            failedDeletes.add("$oldId: ${parsed.optString("error")}")
                        }
                    } catch (e: Exception) {
                        Log.w(TAG, "Failed to delete old backup $oldId", e)
                        failedDeletes.add("$oldId: ${e.message}")
                    }
                }
                if (failedDeletes.isNotEmpty()) {
                    return jsonError(
                        "New backup uploaded, but failed to delete ${failedDeletes.size} previous backup(s): ${failedDeletes.joinToString("; ")}"
                    )
                }

                org.json.JSONObject().put("success", true).toString()
            } catch (e: Exception) {
                Log.e(TAG, "uploadDriveBackup failed", e)
                jsonError(e.message)
            }
        }

        @JvmStatic
        fun downloadDriveBackup(context: Context, accessToken: String, fileId: String): String {
            return try {
                if (!isSafeDriveFileId(fileId)) {
                    return jsonError("Invalid Drive fileId")
                }
                val encodedId = java.net.URLEncoder.encode(fileId, "UTF-8")
                val request = okhttp3.Request.Builder()
                    .url("$DRIVE_FILES_URL/$encodedId?alt=media")
                    .header("Authorization", "Bearer $accessToken")
                    .get()
                    .build()
                driveApiClient().newCall(request).execute().use { response ->
                    if (!response.isSuccessful) {
                        return jsonError("Download failed: ${response.code}")
                    }
                    val payload = readBoundedResponseString(response, MAX_DRIVE_RESPONSE_BYTES)
                    org.json.JSONObject().put("payload", payload).toString()
                }
            } catch (e: Exception) {
                Log.e(TAG, "downloadDriveBackup failed", e)
                jsonError(e.message)
            }
        }

        @JvmStatic
        fun deleteDriveBackup(context: Context, accessToken: String, fileId: String): String {
            return try {
                if (!isSafeDriveFileId(fileId)) {
                    return jsonError("Invalid Drive fileId")
                }
                val encodedId = java.net.URLEncoder.encode(fileId, "UTF-8")
                val request = okhttp3.Request.Builder()
                    .url("$DRIVE_FILES_URL/$encodedId")
                    .header("Authorization", "Bearer $accessToken")
                    .delete()
                    .build()
                driveApiClient().newCall(request).execute().use { response ->
                    if (!response.isSuccessful) {
                        return jsonError("Delete failed: ${response.code}")
                    }
                    org.json.JSONObject().put("success", true).toString()
                }
            } catch (e: Exception) {
                Log.e(TAG, "deleteDriveBackup failed", e)
                jsonError(e.message)
            }
        }

        @JvmStatic
        fun startNestNotification(context: Context, payloadOrTitle: String): String {
            return try {
                var title = payloadOrTitle
                var naddr: String? = null
                var publishing = false
                var muted = true
                if (payloadOrTitle.trimStart().startsWith("{")) {
                    try {
                        val obj = org.json.JSONObject(payloadOrTitle)
                        title = obj.optString("title", "Live Nest Audio")
                        naddr = obj.optString("naddr", "").takeIf { it.isNotBlank() }
                        publishing = obj.optBoolean("publishing", false)
                        muted = obj.optBoolean("muted", true)
                    } catch (_: Exception) {
                        // Fall back to treating raw argument as title.
                    }
                }
                val intent = Intent(context, NestForegroundService::class.java).apply {
                    putExtra(NestForegroundService.EXTRA_TITLE, title.ifBlank { "Live Nest Audio" })
                    if (naddr != null) {
                        putExtra(NestForegroundService.EXTRA_NADDR, naddr)
                    }
                    putExtra(NestForegroundService.EXTRA_PUBLISHING, publishing)
                    putExtra(NestForegroundService.EXTRA_MUTED, muted)
                }
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    context.startForegroundService(intent)
                } else {
                    context.startService(intent)
                }
                nestServiceActive = true
                "ok"
            } catch (e: Exception) {
                Log.w(TAG, "startNestNotification failed", e)
                "error:${e.message ?: e.javaClass.simpleName}"
            }
        }

        @JvmStatic
        fun stopNestNotification(context: Context): String {
            return try {
                nestServiceActive = false
                context.stopService(Intent(context, NestForegroundService::class.java))
                val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager
                nm?.cancel(NEST_NOTIFICATION_ID)
                "ok"
            } catch (e: Exception) {
                Log.w(TAG, "stopNestNotification failed", e)
                "error:${e.message ?: e.javaClass.simpleName}"
            }
        }

        @JvmStatic
        fun hasNotificationPermission(context: Context): Boolean {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
                return true
            }
            return ContextCompat.checkSelfPermission(
                context,
                android.Manifest.permission.POST_NOTIFICATIONS
            ) == PackageManager.PERMISSION_GRANTED
        }

        @JvmStatic
        fun requestNotificationPermission(context: Context) {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return
            if (hasNotificationPermission(context)) return
            val activity = synchronized(lock) { instance } ?: return
            activity.runOnUiThread {
                try {
                    androidx.core.app.ActivityCompat.requestPermissions(
                        activity,
                        arrayOf(android.Manifest.permission.POST_NOTIFICATIONS),
                        9401
                    )
                } catch (e: Exception) {
                    Log.w(TAG, "requestNotificationPermission failed: ${e.message}")
                }
            }
        }

        @Volatile
        private var secureScreenEnabled: Boolean = false

        @Volatile
        private var firstFrameDrawn: Boolean = false

        @Volatile
        private var deferredWakePending: Boolean = false

        private val pendingNotificationSignalVersion =
            java.util.concurrent.atomic.AtomicLong(0L)

        private fun checkForegroundUnlocked(activity: MainActivity, requestType: String): String? {
            if (!isActivityForeground || !activity.lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)) {
                Log.w(TAG, "NIP-55 ($requestType): Activity not started/foreground; failing fast")
                return "not_in_foreground"
            }
            val keyguard = activity.getSystemService(Context.KEYGUARD_SERVICE) as? KeyguardManager
            if (keyguard?.isKeyguardLocked == true) {
                Log.w(TAG, "NIP-55 ($requestType): Device keyguard is locked; failing fast")
                return "device_locked"
            }
            return null
        }

        internal fun notifyPendingNotificationAction() {
            // Defer cold-start UI wake draining until after MainActivity's first
            // frame renders; headless wakes (`instance == null`) continue immediately.
            val deferUntilFirstFrame = synchronized(lock) {
                if (instance != null && !firstFrameDrawn) {
                    deferredWakePending = true
                    true
                } else {
                    false
                }
            }
            if (!deferUntilFirstFrame) {
                pendingNotificationSignalVersion.incrementAndGet()
            }
        }

        private fun flushFirstFrameDeferredWake() {
            val shouldBump = synchronized(lock) {
                firstFrameDrawn = true
                val pending = deferredWakePending
                deferredWakePending = false
                pending
            }
            if (shouldBump) {
                pendingNotificationSignalVersion.incrementAndGet()
            }
        }

        @JvmStatic
        fun getPendingNotificationSignalVersion(): Long =
            pendingNotificationSignalVersion.get()

        @JvmStatic
        fun setSecureScreen(enabled: Boolean) {
            secureScreenEnabled = enabled
            val activity = synchronized(lock) { instance } ?: return
            activity.runOnUiThread {
                try {
                    if (enabled) {
                        activity.window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
                    } else {
                        activity.window.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
                    }
                } catch (e: Exception) {
                    Log.w(TAG, "setSecureScreen($enabled) failed: ${e.message}")
                }
            }
        }

        private fun loadFlavorPushBridgeClass(context: Context, className: String): Class<*>? {
            return try {
                Class.forName(className, false, context.applicationContext.classLoader)
            } catch (_: Throwable) {
                try {
                    Class.forName(className, false, MainActivity::class.java.classLoader)
                } catch (_: Throwable) {
                    null
                }
            }
        }

        @JvmStatic
        fun registerPushTransport(context: Context): String {
            val appCtx = context.applicationContext
            return try {
                if (isFossFlavor()) {
                    val cls = loadFlavorPushBridgeClass(appCtx, "dev.dioxus.main.UnifiedPushBridge")
                        ?: return ""
                    cls.getMethod("registerDefaultDistributor", Context::class.java)
                        .invoke(null, appCtx)
                    (cls.getMethod("getStoredEndpoint", Context::class.java)
                        .invoke(null, appCtx) as? String)?.trim().orEmpty()
                } else {
                    val cls = loadFlavorPushBridgeClass(appCtx, "dev.dioxus.main.FcmPushBridge")
                        ?: return ""
                    cls.getMethod("enableRegistration", Context::class.java)
                        .invoke(null, appCtx)
                    val stored = (cls.getMethod("getStoredToken", Context::class.java)
                        .invoke(null, appCtx) as? String)?.trim().orEmpty()
                    if (stored.isNotEmpty()) {
                        return stored
                    }
                    if (Looper.myLooper() != Looper.getMainLooper()) {
                        val latch = CountDownLatch(1)
                        var fetchedToken: String? = null
                        val cb: (String?) -> Unit = { tok ->
                            fetchedToken = tok
                            latch.countDown()
                        }
                        try {
                            cls.getMethod(
                                "fetchCurrentTokenSafe",
                                Context::class.java,
                                Function1::class.java
                            ).invoke(null, appCtx, cb)
                            latch.await(1500L, TimeUnit.MILLISECONDS)
                        } catch (_: Throwable) {
                        }
                        val fresh = fetchedToken?.trim().orEmpty()
                        if (fresh.isNotEmpty()) {
                            return fresh
                        }
                    }
                    (cls.getMethod("getStoredToken", Context::class.java)
                        .invoke(null, appCtx) as? String)?.trim().orEmpty()
                }
            } catch (e: Throwable) {
                Log.w(TAG, "registerPushTransport failed: ${e.message}")
                ""
            }
        }

        @JvmStatic
        fun getStoredPushEndpoint(context: Context): String {
            val appCtx = context.applicationContext
            return try {
                if (isFossFlavor()) {
                    val cls = loadFlavorPushBridgeClass(appCtx, "dev.dioxus.main.UnifiedPushBridge")
                        ?: return ""
                    (cls.getMethod("getStoredEndpoint", Context::class.java)
                        .invoke(null, appCtx) as? String)?.trim().orEmpty()
                } else {
                    val cls = loadFlavorPushBridgeClass(appCtx, "dev.dioxus.main.FcmPushBridge")
                        ?: return ""
                    (cls.getMethod("getStoredToken", Context::class.java)
                        .invoke(null, appCtx) as? String)?.trim().orEmpty()
                }
            } catch (e: Throwable) {
                Log.w(TAG, "getStoredPushEndpoint failed: ${e.message}")
                ""
            }
        }

        @JvmStatic
        fun unregisterPushTransport(context: Context) {
            val appCtx = context.applicationContext
            try {
                if (isFossFlavor()) {
                    val cls = loadFlavorPushBridgeClass(appCtx, "dev.dioxus.main.UnifiedPushBridge")
                        ?: return
                    cls.getMethod("unregisterDistributor", Context::class.java)
                        .invoke(null, appCtx)
                } else {
                    val cls = loadFlavorPushBridgeClass(appCtx, "dev.dioxus.main.FcmPushBridge")
                        ?: return
                    cls.getMethod("disableAndRollbackSafe", Context::class.java)
                        .invoke(null, appCtx)
                }
            } catch (e: Throwable) {
                Log.w(TAG, "unregisterPushTransport failed: ${e.message}")
            }
        }

        @JvmStatic
        fun schedulePushCatchUp(context: Context, enabled: Boolean) {
            try {
                if (enabled) {
                    NotificationCatchUpWorker.schedulePeriodic(context)
                } else {
                    NotificationCatchUpWorker.cancelPeriodic(context)
                    NotificationCatchUpWorker.cancelImmediate(context)
                }
            } catch (e: Throwable) {
                Log.w(TAG, "schedulePushCatchUp($enabled) failed: ${e.message}")
            }
        }

        @JvmStatic
        fun drainPendingPushWakesJson(context: Context): String =
            NotificationCatchUpWorker.drainPendingWakesJson(context)

        @JvmStatic
        fun drainPendingNotificationActionsJson(context: Context): String =
            NotificationActionReceiver.drainPendingActionsJson(context)

        @JvmStatic
        fun notifyQuickReplyResult(
            context: Context,
            actionId: String,
            conversationKey: String,
            success: Boolean,
            errorMessage: String?
        ) {
            try {
                NotificationActionReceiver.updateQuickReplyStatus(
                    context = context,
                    actionId = actionId,
                    conversationKey = conversationKey,
                    success = success,
                    errorMessage = errorMessage
                )
            } catch (e: Throwable) {
                Log.w(TAG, "notifyQuickReplyResult failed: ${e.message}")
            }
        }

        @JvmStatic
        fun postConversationNotification(
            context: Context,
            notificationId: Int,
            isMarmotGroup: Boolean,
            conversationId: String,
            eventId: String?,
            senderName: String,
            previewText: String,
            deepLinkRoute: String?
        ) {
            try {
                NotificationRelayService.postConversationNotification(
                    context = context,
                    notificationId = notificationId,
                    isMarmotGroup = isMarmotGroup,
                    conversationId = conversationId,
                    eventId = eventId?.takeIf { it.isNotBlank() },
                    senderName = senderName,
                    previewText = previewText,
                    deepLinkRoute = deepLinkRoute?.takeIf { it.isNotBlank() }
                )
            } catch (e: Throwable) {
                Log.w(TAG, "postConversationNotification failed: ${e.message}")
            }
        }

        @JvmStatic
        fun showLocalNotification(
            context: Context,
            title: String,
            body: String,
            tag: String,
            path: String
        ) {
            try {
                NotificationRelayService.ensureChannels(context)
                val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager ?: return
                val launchIntent = createInternalRouteIntent(context, path)
                val pi = PendingIntent.getActivity(
                    context,
                    tag.hashCode(),
                    launchIntent,
                    PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
                )
                val lockedRedacted = BiometricLockHelper.isLockedForNotificationRedaction(context)
                val isPrivateChatPath = path.startsWith("/dms") || path.startsWith("/marmot")
                val safeTitle = if (lockedRedacted && isPrivateChatPath) "Encrypted message" else title
                val safeBody = if (lockedRedacted && isPrivateChatPath) "Unlock nostr.blue to view" else body
                val channelId = when {
                    path.startsWith("/marmot") -> NotificationRelayService.CHANNEL_MARMOT
                    tag == "nostr-dm" || path.startsWith("/dms") -> NotificationRelayService.CHANNEL_DMS
                    tag == "nostr-reply" || tag == "nostr-mention" -> NotificationRelayService.CHANNEL_REPLIES
                    tag == "nostr-zap" -> NotificationRelayService.CHANNEL_ZAPS
                    tag == "nostr-reaction" || tag == "nostr-repost" -> NotificationRelayService.CHANNEL_SOCIAL
                    else -> NotificationRelayService.ALERT_CHANNEL_ID
                }
                val builder = androidx.core.app.NotificationCompat.Builder(
                    context,
                    channelId
                )
                    .setContentTitle(safeTitle)
                    .setContentText(safeBody)
                    .setSmallIcon(android.R.drawable.ic_dialog_info)
                    .setAutoCancel(true)
                    .setContentIntent(pi)
                if (isPrivateChatPath || lockedRedacted) {
                    val publicVersion = androidx.core.app.NotificationCompat.Builder(
                        context,
                        channelId
                    )
                        .setContentTitle("nostr.blue")
                        .setContentText("New activity")
                        .setSmallIcon(android.R.drawable.ic_dialog_info)
                        .setAutoCancel(true)
                        .build()
                    builder
                        .setVisibility(androidx.core.app.NotificationCompat.VISIBILITY_PRIVATE)
                        .setPublicVersion(publicVersion)
                }
                nm.notify(tag, tag.hashCode(), builder.build())
            } catch (e: Exception) {
                Log.w(TAG, "showLocalNotification failed", e)
            }
        }

        @JvmStatic
        fun startNotificationRelayService(context: Context) {
            try {
                notificationRelayServiceActive = NotificationRelayService.startServiceSafe(context)
            } catch (e: Exception) {
                Log.w(TAG, "startNotificationRelayService failed", e)
            }
        }

        @JvmStatic
        fun stopNotificationRelayService(context: Context) {
            try {
                notificationRelayServiceActive = false
                NotificationRelayService.setBackgroundSyncEnabled(context, false)
                context.stopService(Intent(context, NotificationRelayService::class.java))
            } catch (e: Exception) {
                Log.w(TAG, "stopNotificationRelayService failed", e)
            }
        }
    }
}
