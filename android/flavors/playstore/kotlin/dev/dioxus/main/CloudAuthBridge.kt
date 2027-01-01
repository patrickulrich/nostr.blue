package dev.dioxus.main

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.util.Log
import androidx.activity.result.ActivityResult
import androidx.activity.result.IntentSenderRequest
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout

/**
 * Google Play Services Cloud Auth bridge (`playstore` flavor only).
 *
 * Uses AndroidX CredentialManager + Google ID + Play Services Identity
 * AuthorizationClient for native one-tap sign-in and Drive AppData OAuth.
 */
object CloudAuthBridge {
    private const val TAG = "nostr.blue.CloudAuth"
    private val lock = Any()

    @Volatile
    private var pendingDriveAuthDeferred: CompletableDeferred<ActivityResult>? = null

    fun onAuthIntentResult(result: ActivityResult) {
        val deferred = synchronized(lock) {
            val current = pendingDriveAuthDeferred
            pendingDriveAuthDeferred = null
            current
        }
        deferred?.complete(result)
    }

    fun handleOAuthRedirectIntent(
        @Suppress("UNUSED_PARAMETER") intent: Intent?,
        @Suppress("UNUSED_PARAMETER") isLaunchFromHistory: Boolean = false,
        @Suppress("UNUSED_PARAMETER") hasSavedState: Boolean = false,
    ): Boolean = false

    fun onActivityPaused() {
        // Unused in Play Store CredentialManager flow.
    }

    fun onActivityResumed() {
        // Unused in Play Store CredentialManager flow.
    }

    fun onDestroy() {
        synchronized(lock) {
            pendingDriveAuthDeferred?.cancel()
            pendingDriveAuthDeferred = null
        }
    }

    private fun jsonError(msg: String?): String =
        org.json.JSONObject().put("error", msg ?: "Unknown error").toString()

    suspend fun signInWithGoogle(
        activity: MainActivity,
        context: Context,
        httpClient: okhttp3.OkHttpClient,
        webClientId: String,
        driveAppDataScope: String,
        tokenInfoUrl: String,
    ): String {
        return withContext(Dispatchers.IO) {
            try {
                // Step 1: Get Google ID token via CredentialManager
                val credentialManager = androidx.credentials.CredentialManager.create(context)

                val googleIdOption = com.google.android.libraries.identity.googleid.GetGoogleIdOption.Builder()
                    .setServerClientId(webClientId)
                    .setFilterByAuthorizedAccounts(false)
                    .setAutoSelectEnabled(false)
                    .build()

                val response = try {
                    val request = androidx.credentials.GetCredentialRequest.Builder()
                        .addCredentialOption(googleIdOption)
                        .build()
                    credentialManager.getCredential(activity, request)
                } catch (_: androidx.credentials.exceptions.NoCredentialException) {
                    val signInOption =
                        com.google.android.libraries.identity.googleid.GetSignInWithGoogleOption.Builder(webClientId)
                            .build()
                    val fallbackRequest = androidx.credentials.GetCredentialRequest.Builder()
                        .addCredentialOption(signInOption)
                        .build()
                    credentialManager.getCredential(activity, fallbackRequest)
                }

                val credential = response.credential
                if (credential !is androidx.credentials.CustomCredential ||
                    credential.type != com.google.android.libraries.identity.googleid.GoogleIdTokenCredential.TYPE_GOOGLE_ID_TOKEN_CREDENTIAL
                ) {
                    return@withContext jsonError("Unexpected credential type")
                }

                val parsed = com.google.android.libraries.identity.googleid.GoogleIdTokenCredential
                    .createFrom(credential.data)
                val idToken = parsed.idToken

                // Verify ID token signature, audience, and subject via POST so the token
                // never appears in URLs, proxy logs, or server access logs.
                val verifyReq = okhttp3.Request.Builder()
                    .url(tokenInfoUrl)
                    .post(okhttp3.FormBody.Builder().add("id_token", idToken).build())
                    .build()
                val (sub, verifiedEmail) = httpClient.newCall(verifyReq).execute().use { verifyResp ->
                    if (!verifyResp.isSuccessful) {
                        return@withContext jsonError("Google ID token verification failed: ${verifyResp.code}")
                    }
                    val infoBody = verifyResp.body?.string()
                        ?: return@withContext jsonError("Empty tokeninfo response")
                    val infoJson = org.json.JSONObject(infoBody)
                    val aud = infoJson.optString("aud", "")
                    if (aud != webClientId) {
                        return@withContext jsonError("Google ID token audience mismatch")
                    }
                    val verifiedSub = infoJson.optString("sub", "")
                    if (verifiedSub.isBlank()) {
                        return@withContext jsonError("Google ID token missing subject")
                    }
                    val email = infoJson.optString("email", "").ifBlank { parsed.id }
                    verifiedSub to email
                }

                // Step 2: Get Drive access token via AuthorizationClient bound to the signed-in account.
                // Include `openid` scope so `/tokeninfo` returns `sub` and we can cryptographically
                // verify the Drive access token belongs to the exact same Google account (`D8`).
                val authClient = com.google.android.gms.auth.api.identity.Identity
                    .getAuthorizationClient(activity)
                val authRequestBuilder = com.google.android.gms.auth.api.identity.AuthorizationRequest.Builder()
                    .setRequestedScopes(
                        listOf(
                            com.google.android.gms.common.api.Scope(driveAppDataScope),
                            com.google.android.gms.common.api.Scope("openid"),
                        )
                    )
                if (verifiedEmail.isNotBlank()) {
                    authRequestBuilder.setAccount(android.accounts.Account(verifiedEmail, "com.google"))
                }
                val authRequest = authRequestBuilder.build()

                val authResult = com.google.android.gms.tasks.Tasks.await(authClient.authorize(authRequest))
                val accessToken = if (authResult.hasResolution()) {
                    val intentSender = authResult.pendingIntent?.intentSender
                        ?: return@withContext jsonError("Google Drive consent required but no resolution intent provided")
                    val deferred = CompletableDeferred<ActivityResult>()
                    synchronized(lock) {
                        if (pendingDriveAuthDeferred != null) {
                            return@withContext jsonError("Google Drive authorization already in progress")
                        }
                        pendingDriveAuthDeferred = deferred
                    }
                    try {
                        activity.runOnUiThread {
                            try {
                                activity.launchDriveConsentIntent(
                                    IntentSenderRequest.Builder(intentSender).build()
                                )
                            } catch (e: Exception) {
                                deferred.completeExceptionally(e)
                            }
                        }
                        val consentResult = withTimeout(120_000L) { deferred.await() }
                        if (consentResult.resultCode != Activity.RESULT_OK || consentResult.data == null) {
                            return@withContext jsonError("Google Drive authorization was cancelled")
                        }
                        authClient.getAuthorizationResultFromIntent(consentResult.data).accessToken
                            ?: return@withContext jsonError("No access token returned after authorization")
                    } finally {
                        synchronized(lock) {
                            if (pendingDriveAuthDeferred === deferred) {
                                pendingDriveAuthDeferred = null
                            }
                        }
                    }
                } else {
                    authResult.accessToken
                        ?: return@withContext jsonError("No access token returned")
                }

                // Verify the Drive OAuth accessToken belongs to the exact same `sub`
                // as the verified Google ID token (prevents multi-account mismatches — `D8`).
                // Google's /tokeninfo endpoint ignores Authorization headers and requires
                // `access_token` in an application/x-www-form-urlencoded POST body.
                val accessVerifyReq = okhttp3.Request.Builder()
                    .url(tokenInfoUrl)
                    .post(okhttp3.FormBody.Builder().add("access_token", accessToken).build())
                    .build()
                httpClient.newCall(accessVerifyReq).execute().use { tokenResp ->
                    if (!tokenResp.isSuccessful) {
                        return@withContext jsonError("Google Drive token verification failed: ${tokenResp.code}")
                    }
                    val tokenBody = tokenResp.body?.string()
                        ?: return@withContext jsonError("Empty Drive tokeninfo response")
                    val tokenJson = org.json.JSONObject(tokenBody)
                    val tokenSub = tokenJson.optString("sub", "")
                    if (tokenSub.isBlank() || tokenSub != sub) {
                        return@withContext jsonError(
                            "Google Drive authorization account mismatch; please authorize Drive for the same Google account"
                        )
                    }
                }

                org.json.JSONObject()
                    .put("sub", sub)
                    .put("accessToken", accessToken)
                    .toString()
            } catch (e: Exception) {
                Log.e(TAG, "signInWithGoogle failed", e)
                jsonError(e.message)
            }
        }
    }
}
