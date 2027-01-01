package dev.dioxus.main

import android.app.Activity
import android.content.Context
import android.os.Build
import android.os.Looper
import android.util.Log
import androidx.biometric.BiometricManager
import androidx.biometric.BiometricPrompt
import androidx.core.content.ContextCompat
import androidx.fragment.app.FragmentActivity
import java.lang.ref.WeakReference
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Pure AndroidX BiometricPrompt helper and device-local notification redaction
 * lock state for Privacy Lock (zero Google Play Services; shared across both
 * FOSS `mobile` and Google Play `playstore` variants).
 */
object BiometricLockHelper {
    private const val TAG = "BiometricLockHelper"
    private const val PREFS_NAME = "nostr_blue_privacy_lock"
    private const val KEY_LOCKED_FOR_REDACTION = "locked_for_notification_redaction"
    private const val PROMPT_TIMEOUT_SECONDS = 120L

    @Volatile
    private var activeActivityRef: WeakReference<FragmentActivity>? = null

    /**
     * Optional hook for `MainActivity` to publish its active `FragmentActivity`
     * reference for callers that only hold an application `Context`.
     */
    @JvmStatic
    @Synchronized
    fun setActiveActivity(activity: FragmentActivity?) {
        activeActivityRef = activity?.let { WeakReference(it) }
    }

    /**
     * Clear the tracked active `FragmentActivity` only when it still points to
     * [activity], preventing an older destroyed Activity from clearing a newly
     * created replacement Activity during configuration changes.
     */
    @JvmStatic
    @Synchronized
    fun clearActiveActivity(activity: Activity) {
        if (activeActivityRef?.get() === activity) {
            activeActivityRef = null
        }
    }

    @Synchronized
    private fun getActiveActivity(): FragmentActivity? = activeActivityRef?.get()

    /**
     * Allowed authenticators: `BIOMETRIC_STRONG or DEVICE_CREDENTIAL` on API 30+,
     * degrading cleanly to `BIOMETRIC_WEAK or DEVICE_CREDENTIAL` on API 28–29
     * where AndroidX Biometric 1.1.0 rejects the `BIOMETRIC_STRONG | DEVICE_CREDENTIAL`
     * combination.
     */
    private fun allowedAuthenticators(): Int {
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            BiometricManager.Authenticators.BIOMETRIC_STRONG or
                BiometricManager.Authenticators.DEVICE_CREDENTIAL
        } else {
            BiometricManager.Authenticators.BIOMETRIC_WEAK or
                BiometricManager.Authenticators.DEVICE_CREDENTIAL
        }
    }

    /**
     * Returns `true` when device biometrics or screen-lock credentials are enrolled
     * and usable with AndroidX `BiometricPrompt`.
     */
    @JvmStatic
    fun isBiometricAvailable(context: Context): Boolean {
        return try {
            val manager = BiometricManager.from(context.applicationContext)
            manager.canAuthenticate(allowedAuthenticators()) == BiometricManager.BIOMETRIC_SUCCESS
        } catch (t: Throwable) {
            Log.w(TAG, "isBiometricAvailable check failed", t)
            false
        }
    }

    /**
     * Present AndroidX `BiometricPrompt` on the Android main thread and block the
     * calling native/worker thread on a `CountDownLatch` until the user succeeds,
     * cancels, or an error occurs.
     *
     * Must NOT be invoked on the Android main Looper thread.
     */
    @JvmStatic
    fun authenticateBlocking(
        activity: FragmentActivity,
        title: String,
        subtitle: String,
    ): Boolean {
        if (Looper.myLooper() == Looper.getMainLooper()) {
            Log.w(TAG, "authenticateBlocking must not be called on the Android main thread")
            return false
        }
        if (activity.isFinishing || activity.isDestroyed) {
            Log.w(TAG, "authenticateBlocking skipped: Activity is finishing or destroyed")
            return false
        }

        val authenticators = allowedAuthenticators()
        val canAuth = try {
            BiometricManager.from(activity.applicationContext).canAuthenticate(authenticators)
        } catch (t: Throwable) {
            Log.w(TAG, "BiometricManager.canAuthenticate failed", t)
            return false
        }
        if (canAuth != BiometricManager.BIOMETRIC_SUCCESS) {
            return false
        }

        val succeeded = AtomicBoolean(false)
        val finished = AtomicBoolean(false)
        val latch = CountDownLatch(1)

        fun complete(result: Boolean) {
            if (finished.compareAndSet(false, true)) {
                succeeded.set(result)
                latch.countDown()
            }
        }

        activity.runOnUiThread {
            try {
                if (activity.isFinishing || activity.isDestroyed) {
                    complete(false)
                    return@runOnUiThread
                }
                val executor = ContextCompat.getMainExecutor(activity)
                val callback = object : BiometricPrompt.AuthenticationCallback() {
                    override fun onAuthenticationSucceeded(
                        result: BiometricPrompt.AuthenticationResult,
                    ) {
                        complete(true)
                    }

                    override fun onAuthenticationError(errorCode: Int, errString: CharSequence) {
                        Log.d(TAG, "Biometric authentication ended (code=$errorCode): $errString")
                        complete(false)
                    }

                    override fun onAuthenticationFailed() {
                        // Unrecognized biometric attempt; keep prompt open for user retries.
                    }
                }
                val promptBuilder = BiometricPrompt.PromptInfo.Builder()
                    .setTitle(title.ifBlank { "Unlock nostr.blue" })
                    .setAllowedAuthenticators(authenticators)
                if (subtitle.isNotBlank()) {
                    promptBuilder.setSubtitle(subtitle)
                }
                val prompt = BiometricPrompt(activity, executor, callback)
                prompt.authenticate(promptBuilder.build())
            } catch (t: Throwable) {
                Log.e(TAG, "Failed to present BiometricPrompt", t)
                complete(false)
            }
        }

        return try {
            val completed = latch.await(PROMPT_TIMEOUT_SECONDS, TimeUnit.SECONDS)
            completed && succeeded.get()
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
            false
        }
    }

    /**
     * Fallback entry point when JNI only has a `Context`: delegates to
     * [authenticateBlocking] if `context` is a `FragmentActivity` or an active
     * activity was published via [setActiveActivity].
     */
    @JvmStatic
    fun authenticateWithActiveActivityBlocking(
        context: Context,
        title: String,
        subtitle: String,
    ): Boolean {
        val activity = when {
            context is FragmentActivity -> context
            else -> getActiveActivity()
        } ?: return false
        if (activity.isFinishing || activity.isDestroyed) {
            Log.w(TAG, "authenticateWithActiveActivityBlocking skipped: Activity is finishing or destroyed")
            return false
        }
        return authenticateBlocking(activity, title, subtitle)
    }

    /**
     * Persist whether Android notifications should redact direct-message previews
     * and disable inline `RemoteInput` replies while Privacy Lock is engaged.
     */
    @JvmStatic
    fun setLockedForNotificationRedaction(context: Context, locked: Boolean) {
        try {
            context.applicationContext
                .getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
                .edit()
                .putBoolean(KEY_LOCKED_FOR_REDACTION, locked)
                .apply()
        } catch (t: Throwable) {
            Log.w(TAG, "Failed to persist notification redaction lock flag", t)
        }
    }

    /**
     * Returns `true` while Privacy Lock requires Android notifications to redact
     * private message previews and suppress inline reply actions.
     */
    @JvmStatic
    fun isLockedForNotificationRedaction(context: Context): Boolean {
        return try {
            context.applicationContext
                .getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
                .getBoolean(KEY_LOCKED_FOR_REDACTION, false)
        } catch (t: Throwable) {
            Log.w(TAG, "Failed to read notification redaction lock flag", t)
            false
        }
    }
}
