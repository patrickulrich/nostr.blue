package dev.dioxus.main

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.util.Base64
import android.util.Log
import androidx.activity.result.ActivityResult
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.io.BufferedReader
import java.io.InputStreamReader
import java.net.InetAddress
import java.net.ServerSocket
import java.net.SocketTimeoutException
import java.nio.charset.StandardCharsets
import java.security.MessageDigest
import java.security.SecureRandom

/**
 * FOSS zero-GMS Cloud Auth bridge (`mobile` APK flavor).
 *
 * Implements RFC 8252 OAuth 2.0 Authorization Code + PKCE via the user's
 * system browser and an ephemeral loopback listener (`127.0.0.1`), using
 * only standard Android APIs and OkHttp — zero Google Play Services SDKs.
 */
object CloudAuthBridge {
    private const val TAG = "nostr.blue.CloudAuthFoss"
    private const val OAUTH_AUTH_ENDPOINT = "https://accounts.google.com/o/oauth2/v2/auth"
    private const val OAUTH_TOKEN_ENDPOINT = "https://oauth2.googleapis.com/token"
    private const val LOOPBACK_TIMEOUT_MS = 120_000

    private val lock = Any()
    @Volatile
    private var activeServerSocket: ServerSocket? = null

    fun onAuthIntentResult(@Suppress("UNUSED_PARAMETER") result: ActivityResult) {
        // Unused in browser-PKCE flow; handled via loopback HTTP callback.
    }

    fun onDestroy() {
        val sock = synchronized(lock) {
            val s = activeServerSocket
            activeServerSocket = null
            s
        }
        try {
            sock?.close()
        } catch (_: Exception) {}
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

    private fun writeLoopbackHtml(output: java.io.OutputStream, title: String, message: String) {
        val html = "<!doctype html><html><head><meta charset=\"utf-8\">" +
            "<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">" +
            "<title>$title</title></head>" +
            "<body style=\"font-family:system-ui,sans-serif;padding:2rem;text-align:center\">" +
            "<h2>$title</h2><p>$message</p></body></html>"
        val bodyBytes = html.toByteArray(StandardCharsets.UTF_8)
        val headers = "HTTP/1.1 200 OK\r\n" +
            "Content-Type: text/html; charset=utf-8\r\n" +
            "Content-Length: ${bodyBytes.size}\r\n" +
            "Connection: close\r\n\r\n"
        output.write(headers.toByteArray(StandardCharsets.US_ASCII))
        output.write(bodyBytes)
        output.flush()
    }

    suspend fun signInWithGoogle(
        activity: MainActivity,
        @Suppress("UNUSED_PARAMETER") context: Context,
        httpClient: okhttp3.OkHttpClient,
        webClientId: String,
        driveAppDataScope: String,
        tokenInfoUrl: String,
    ): String {
        return withContext(Dispatchers.IO) {
            val server = try {
                ServerSocket(0, 1, InetAddress.getLoopbackAddress()).apply {
                    soTimeout = LOOPBACK_TIMEOUT_MS
                }
            } catch (e: Exception) {
                Log.e(TAG, "Failed to bind loopback OAuth socket", e)
                return@withContext jsonError("Failed to start browser OAuth listener: ${e.message}")
            }

            synchronized(lock) {
                if (activeServerSocket != null) {
                    try { server.close() } catch (_: Exception) {}
                    return@withContext jsonError("Google sign-in is already in progress")
                }
                activeServerSocket = server
            }

            try {
                val port = server.localPort
                val redirectUri = "http://127.0.0.1:$port/oauth2callback"
                val codeVerifier = randomBase64Url(32)
                val codeChallenge = sha256Base64Url(codeVerifier)
                val state = randomBase64Url(24)

                val authUri = Uri.parse(OAUTH_AUTH_ENDPOINT).buildUpon()
                    .appendQueryParameter("client_id", webClientId)
                    .appendQueryParameter("redirect_uri", redirectUri)
                    .appendQueryParameter("response_type", "code")
                    .appendQueryParameter("scope", "openid email $driveAppDataScope")
                    .appendQueryParameter("code_challenge", codeChallenge)
                    .appendQueryParameter("code_challenge_method", "S256")
                    .appendQueryParameter("state", state)
                    .appendQueryParameter("access_type", "online")
                    .appendQueryParameter("prompt", "select_account consent")
                    .build()

                val browserIntent = Intent(Intent.ACTION_VIEW, authUri).apply {
                    addCategory(Intent.CATEGORY_BROWSABLE)
                }
                var launchError: String? = null
                val launched = java.util.concurrent.CountDownLatch(1)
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

                // Wait for the browser redirect on loopback, skipping incidental
                // browser requests (e.g. /favicon.ico) until deadline expires.
                val deadlineMs = System.currentTimeMillis() + 180_000L
                var callbackUri: Uri? = null
                try {
                    while (callbackUri == null) {
                        val remaining = (deadlineMs - System.currentTimeMillis()).toInt()
                        if (remaining <= 0) {
                            return@withContext jsonError("Browser sign-in timed out")
                        }
                        server.soTimeout = remaining
                        server.accept().use { client ->
                            client.soTimeout = 10_000
                            val rawStream = client.getInputStream()
                            val lineBuf = StringBuilder(256)
                            var ch = rawStream.read()
                            while (ch != -1 && ch != '\n'.code && lineBuf.length < 4096) {
                                if (ch != '\r'.code) {
                                    lineBuf.append(ch.toChar())
                                }
                                ch = rawStream.read()
                            }
                            val requestLine = lineBuf.toString()
                            val parts = requestLine.split(" ")
                            val method = parts.getOrNull(0).orEmpty()
                            val targetPath = parts.getOrNull(1) ?: "/"
                            val parsedUri = Uri.parse("http://127.0.0.1:$port$targetPath")
                            val isOAuthCallback = method == "GET" && (
                                parsedUri.path == "/oauth2callback" ||
                                    parsedUri.path == "/callback" ||
                                    parsedUri.getQueryParameter("code") != null ||
                                    parsedUri.getQueryParameter("error") != null ||
                                    parsedUri.getQueryParameter("state") != null
                                )
                            if (!isOAuthCallback) {
                                val resp404 = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                                client.getOutputStream().write(resp404.toByteArray(StandardCharsets.US_ASCII))
                                client.getOutputStream().flush()
                            } else {
                                val hasError = !parsedUri.getQueryParameter("error").isNullOrBlank()
                                writeLoopbackHtml(
                                    client.getOutputStream(),
                                    if (hasError) "Sign-in cancelled" else "Sign-in complete",
                                    if (hasError) {
                                        "You can close this tab and return to nostr.blue."
                                    } else {
                                        "Authentication received. Return to nostr.blue to finish."
                                    }
                                )
                                callbackUri = parsedUri
                            }
                        }
                    }
                } catch (_: SocketTimeoutException) {
                    return@withContext jsonError("Browser sign-in timed out")
                }

                val resolvedCallback = callbackUri
                    ?: return@withContext jsonError("Browser sign-in timed out")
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

                // Exchange authorization code + PKCE verifier via OkHttp.
                val tokenReq = okhttp3.Request.Builder()
                    .url(OAUTH_TOKEN_ENDPOINT)
                    .post(
                        okhttp3.FormBody.Builder()
                            .add("client_id", webClientId)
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
                                "Ensure your OAuth client allows loopback PKCE redirects or use local key backup."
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

                // Verify ID token audience and subject via POST.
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
                    if (aud != webClientId) {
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
                    if (activeServerSocket === server) {
                        activeServerSocket = null
                    }
                }
                try { server.close() } catch (_: Exception) {}
            }
        }
    }
}
