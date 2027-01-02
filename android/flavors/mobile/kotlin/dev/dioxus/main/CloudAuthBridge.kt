package dev.dioxus.main

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.util.Base64
import android.util.Log
import androidx.activity.result.ActivityResult
import com.nostr.blue.foss.R
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import java.nio.charset.StandardCharsets
import java.security.MessageDigest
import java.security.SecureRandom
import java.util.Locale
import java.util.concurrent.CountDownLatch

/**
 * FOSS zero-GMS Cloud Auth bridge (`mobile` APK flavor).
 *
 * Implements RFC 8252 OAuth 2.0 Authorization Code + PKCE (S256) using a
 * dedicated Google Android OAuth 2.0 Client ID (configured via
 * `res/values/oauth.xml` / `ANDROID_GOOGLE_OAUTH_CLIENT_ID`), the user's
 * system browser, and Google's reverse-DNS custom URI scheme redirect
 * (`com.googleusercontent.apps.<client_prefix>:/oauth2redirect`) — zero
 * Google Play Services SDKs and no client secret.
 */
object CloudAuthBridge {
    private const val TAG = "nostr.blue.CloudAuthFoss"
    private const val OAUTH_AUTH_ENDPOINT = "https://accounts.google.com/o/oauth2/v2/auth"
    private const val OAUTH_TOKEN_ENDPOINT = "https://oauth2.googleapis.com/token"
    private const val OAUTH_CLIENT_SUFFIX = ".apps.googleusercontent.com"
    private const val OAUTH_SCHEME_PREFIX = "com.googleusercontent.apps."
    private const val OAUTH_REDIRECT_PATH = "/oauth2redirect"
    private const val OAUTH_TIMEOUT_MS = 180_000L
    private const val RESUME_CANCEL_GRACE_MS = 750L

    private val ANDROID_CLIENT_ID_REGEX =
        Regex("^([0-9]+-[A-Za-z0-9_-]+)\\.apps\\.googleusercontent\\.com$")

    private sealed class OAuthCallbackResult {
        data class Redirect(val uri: Uri) : OAuthCallbackResult()
        object Cancelled : OAuthCallbackResult()
    }

    private class PendingOAuthSession(
        val redirectScheme: String,
        val deferred: CompletableDeferred<OAuthCallbackResult>,
    ) {
        @Volatile
        var leftActivityForBrowser: Boolean = false
        var resumeCancelRunnable: Runnable? = null
    }

    private val lock = Any()
    private val mainHandler = Handler(Looper.getMainLooper())
    private var pendingSession: PendingOAuthSession? = null

    fun onAuthIntentResult(@Suppress("UNUSED_PARAMETER") result: ActivityResult) {
        // Unused in browser-PKCE flow; handled via custom URI scheme redirect.
    }

    internal fun resolveAndroidClientId(context: Context, webClientId: String): String? {
        val configured = try {
            context.getString(R.string.google_android_oauth_client_id).trim()
        } catch (_: Exception) {
            ""
        }
        if (configured.isEmpty()) {
            return null
        }
        if (configured.equals(webClientId.trim(), ignoreCase = true)) {
            Log.e(TAG, "Refusing to use Google Web OAuth client ID in FOSS Android flow")
            return null
        }
        if (configured.contains("YOUR_SUFFIX", ignoreCase = true)) {
            return null
        }
        if (!ANDROID_CLIENT_ID_REGEX.matches(configured)) {
            Log.e(TAG, "Invalid google_android_oauth_client_id format")
            return null
        }
        return configured
    }

    internal fun redirectSchemeForClientId(androidClientId: String): String {
        val prefix = androidClientId.removeSuffix(OAUTH_CLIENT_SUFFIX)
        return "$OAUTH_SCHEME_PREFIX$prefix"
    }

    internal fun redirectUriForClientId(androidClientId: String): String =
        "${redirectSchemeForClientId(androidClientId)}:$OAUTH_REDIRECT_PATH"

    fun handleOAuthRedirectIntent(
        intent: Intent?,
        isLaunchFromHistory: Boolean = false,
        hasSavedState: Boolean = false,
    ): Boolean {
        if (intent == null || intent.action != Intent.ACTION_VIEW) {
            return false
        }
        val data = intent.data ?: return false
        val scheme = data.scheme?.lowercase(Locale.ROOT).orEmpty()
        if (!scheme.startsWith(OAUTH_SCHEME_PREFIX)) {
            return false
        }

        // Consume immediately so configuration changes, Recents relaunches, or
        // IncomingIntentBridge never replay or misroute the OAuth callback.
        intent.data = null
        intent.action = Intent.ACTION_MAIN

        if (isLaunchFromHistory || hasSavedState) {
            return true
        }

        val host = data.host.orEmpty()
        val path = data.path.orEmpty()
        val pathMatches = host.isEmpty() && (path == OAUTH_REDIRECT_PATH || path == "oauth2redirect")
        if (!pathMatches) {
            Log.w(TAG, "Ignoring OAuth redirect with unexpected host/path")
            return true
        }

        val session = synchronized(lock) {
            val current = pendingSession
            if (current != null && current.redirectScheme.equals(scheme, ignoreCase = true)) {
                current.resumeCancelRunnable?.let { mainHandler.removeCallbacks(it) }
                current.resumeCancelRunnable = null
                pendingSession = null
                current
            } else {
                null
            }
        }
        if (session != null) {
            session.deferred.complete(OAuthCallbackResult.Redirect(data))
        } else {
            Log.w(TAG, "Received Google OAuth redirect with no active sign-in session")
        }
        return true
    }

    fun onActivityPaused() {
        synchronized(lock) {
            pendingSession?.leftActivityForBrowser = true
        }
    }

    fun onActivityResumed() {
        val cancelCheck = synchronized(lock) {
            val current = pendingSession
            if (current != null && current.leftActivityForBrowser && current.resumeCancelRunnable == null) {
                val runnable = Runnable {
                    val toCancel = synchronized(lock) {
                        if (pendingSession === current) {
                            pendingSession = null
                            current.resumeCancelRunnable = null
                            current
                        } else {
                            null
                        }
                    }
                    toCancel?.deferred?.complete(OAuthCallbackResult.Cancelled)
                }
                current.resumeCancelRunnable = runnable
                runnable
            } else {
                null
            }
        }
        if (cancelCheck != null) {
            mainHandler.postDelayed(cancelCheck, RESUME_CANCEL_GRACE_MS)
        }
    }

    fun onDestroy() {
        val session = synchronized(lock) {
            val current = pendingSession
            pendingSession = null
            current?.resumeCancelRunnable?.let { mainHandler.removeCallbacks(it) }
            current?.resumeCancelRunnable = null
            current
        }
        session?.deferred?.complete(OAuthCallbackResult.Cancelled)
    }

    private fun jsonError(msg: String?): String =
        org.json.JSONObject().put("error", msg ?: "Unknown error").toString()

    private fun randomBase64Url(bytes: Int): String {
        val buf = ByteArray(bytes)
        SecureRandom().nextBytes(buf)
        return Base64.encodeToString(buf, Base64.URL_SAFE or Base64.NO_PADDING or Base64.NO_WRAP)
    }

    private fun sha256Base64Url(input: String): String {
        val digest = MessageDigest.getInstance("SHA-256")
            .digest(input.toByteArray(StandardCharsets.US_ASCII))
        return Base64.encodeToString(digest, Base64.URL_SAFE or Base64.NO_PADDING or Base64.NO_WRAP)
    }

    suspend fun signInWithGoogle(
        activity: MainActivity,
        context: Context,
        httpClient: okhttp3.OkHttpClient,
        webClientId: String,
        driveAppDataScope: String,
        tokenInfoUrl: String,
    ): String {
        return withContext(Dispatchers.IO) {
            val androidClientId = resolveAndroidClientId(context, webClientId)
                ?: return@withContext jsonError(
                    "Google Drive sign-in is not configured in this FOSS build " +
                        "(missing Android OAuth client ID). Use local encrypted key backup instead."
                )

            val redirectScheme = redirectSchemeForClientId(androidClientId)
            val redirectUri = redirectUriForClientId(androidClientId)
            val session = PendingOAuthSession(
                redirectScheme = redirectScheme,
                deferred = CompletableDeferred(),
            )

            synchronized(lock) {
                if (pendingSession != null) {
                    return@withContext jsonError("Google sign-in is already in progress")
                }
                pendingSession = session
            }

            try {
                val codeVerifier = randomBase64Url(32)
                val codeChallenge = sha256Base64Url(codeVerifier)
                val state = randomBase64Url(24)

                val authUri = Uri.parse(OAUTH_AUTH_ENDPOINT).buildUpon()
                    .appendQueryParameter("client_id", androidClientId)
                    .appendQueryParameter("redirect_uri", redirectUri)
                    .appendQueryParameter("response_type", "code")
                    .appendQueryParameter("scope", "openid email $driveAppDataScope")
                    .appendQueryParameter("code_challenge", codeChallenge)
                    .appendQueryParameter("code_challenge_method", "S256")
                    .appendQueryParameter("state", state)
                    .appendQueryParameter("prompt", "select_account consent")
                    .build()

                val browserIntent = Intent(Intent.ACTION_VIEW, authUri).apply {
                    addCategory(Intent.CATEGORY_BROWSABLE)
                }
                var launchError: String? = null
                val launched = CountDownLatch(1)
                activity.runOnUiThread {
                    try {
                        activity.startActivity(browserIntent)
                    } catch (e: Exception) {
                        launchError = "Could not open system browser for Google sign-in: ${e.message}"
                    } finally {
                        launched.countDown()
                    }
                }
                launched.await()
                if (launchError != null) {
                    return@withContext jsonError(launchError)
                }

                val callbackResult = withTimeoutOrNull(OAUTH_TIMEOUT_MS) {
                    session.deferred.await()
                } ?: return@withContext jsonError("Browser sign-in timed out")

                val resolvedCallback = when (callbackResult) {
                    is OAuthCallbackResult.Cancelled ->
                        return@withContext jsonError("Google sign-in was cancelled")
                    is OAuthCallbackResult.Redirect -> callbackResult.uri
                }

                val oauthError = resolvedCallback.getQueryParameter("error")
                if (!oauthError.isNullOrBlank()) {
                    return@withContext jsonError("Google sign-in denied: $oauthError")
                }
                val returnedState = resolvedCallback.getQueryParameter("state").orEmpty()
                val stateMatches = MessageDigest.isEqual(
                    returnedState.toByteArray(StandardCharsets.UTF_8),
                    state.toByteArray(StandardCharsets.UTF_8),
                )
                if (!stateMatches) {
                    return@withContext jsonError("Google OAuth state mismatch")
                }
                val authCode = resolvedCallback.getQueryParameter("code")
                if (authCode.isNullOrBlank()) {
                    return@withContext jsonError("Google OAuth callback missing authorization code")
                }

                // Exchange authorization code + S256 PKCE verifier via OkHttp (no client_secret).
                val tokenReq = okhttp3.Request.Builder()
                    .url(OAUTH_TOKEN_ENDPOINT)
                    .post(
                        okhttp3.FormBody.Builder()
                            .add("client_id", androidClientId)
                            .add("code", authCode)
                            .add("code_verifier", codeVerifier)
                            .add("grant_type", "authorization_code")
                            .add("redirect_uri", redirectUri)
                            .build()
                    )
                    .build()

                val (idToken, accessToken) = httpClient.newCall(tokenReq).execute().use { resp ->
                    val body = resp.body?.string().orEmpty()
                    if (!resp.isSuccessful) {
                        return@withContext jsonError(
                            "Google OAuth token exchange failed (${resp.code}). " +
                                "Ensure the Android OAuth client has custom URI scheme enabled."
                        )
                    }
                    val json = org.json.JSONObject(body)
                    val id = json.optString("id_token", "")
                    val access = json.optString("access_token", "")
                    if (id.isBlank() || access.isBlank()) {
                        return@withContext jsonError("Google OAuth response missing id_token or access_token")
                    }
                    id to access
                }

                // Verify ID token signature, audience (`androidClientId`), and subject via POST.
                val verifyReq = okhttp3.Request.Builder()
                    .url(tokenInfoUrl)
                    .post(okhttp3.FormBody.Builder().add("id_token", idToken).build())
                    .build()
                val sub = httpClient.newCall(verifyReq).execute().use { verifyResp ->
                    if (!verifyResp.isSuccessful) {
                        return@withContext jsonError("Google ID token verification failed: ${verifyResp.code}")
                    }
                    val infoJson = org.json.JSONObject(verifyResp.body?.string().orEmpty())
                    val aud = infoJson.optString("aud", "")
                    if (aud != androidClientId) {
                        return@withContext jsonError("Google ID token audience mismatch")
                    }
                    val verifiedSub = infoJson.optString("sub", "")
                    if (verifiedSub.isBlank()) {
                        return@withContext jsonError("Google ID token missing subject")
                    }
                    verifiedSub
                }

                org.json.JSONObject()
                    .put("sub", sub)
                    .put("accessToken", accessToken)
                    .toString()
            } catch (e: Exception) {
                Log.e(TAG, "Browser PKCE Google sign-in failed", e)
                jsonError(e.message)
            } finally {
                synchronized(lock) {
                    session.resumeCancelRunnable?.let { mainHandler.removeCallbacks(it) }
                    session.resumeCancelRunnable = null
                    if (pendingSession === session) {
                        pendingSession = null
                    }
                }
            }
        }
    }
}
