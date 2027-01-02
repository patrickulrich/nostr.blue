package dev.dioxus.main

import android.content.Context
import android.media.AudioAttributes
import android.speech.tts.TextToSpeech
import android.speech.tts.UtteranceProgressListener
import android.util.Log
import java.util.Locale
import java.util.UUID
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/**
 * Pure AOSP Android Text-to-Speech bridge (zero GMS dependencies).
 *
 * Manages a single synchronized [TextToSpeech] instance so repeated utterances
 * flush cleanly instead of leaking bound TTS service connections. Initialized
 * lazily on first [speak] call and released from [MainActivity.onDestroy].
 */
object TextToSpeechBridge {
    private const val TAG = "NostrBlueTTS"

    private val lock = Any()
    private var tts: TextToSpeech? = null
    private var initialized = false
    private var pendingText: String? = null
    private var activeUtteranceId: String? = null
    private var activeLatch: CountDownLatch? = null

    private fun releaseActiveLatchLocked() {
        activeLatch?.countDown()
        activeLatch = null
        activeUtteranceId = null
    }

    @JvmStatic
    fun speak(context: Context, text: String): String {
        val cleaned = text.trim()
        if (cleaned.isEmpty()) {
            return "ok"
        }
        return try {
            synchronized(lock) {
                releaseActiveLatchLocked()
                enqueueLocked(context, cleaned, null)
            }
            "ok"
        } catch (t: Throwable) {
            Log.e(TAG, "speak failed", t)
            "error:${t.message ?: "tts speak failed"}"
        }
    }

    @JvmStatic
    fun speakAndAwait(context: Context, text: String): String {
        val cleaned = text.trim()
        if (cleaned.isEmpty()) {
            return "ok"
        }
        val latch = CountDownLatch(1)
        try {
            synchronized(lock) {
                releaseActiveLatchLocked()
                activeLatch = latch
                enqueueLocked(context, cleaned, latch)
            }
            // Wait up to 3 minutes for natural utterance completion (or immediate release on stop()).
            latch.await(180, TimeUnit.SECONDS)
            return "ok"
        } catch (t: Throwable) {
            Log.e(TAG, "speakAndAwait failed", t)
            synchronized(lock) {
                if (activeLatch === latch) {
                    releaseActiveLatchLocked()
                }
            }
            return "error:${t.message ?: "tts speak failed"}"
        }
    }

    private fun enqueueLocked(context: Context, cleaned: String, latch: CountDownLatch?) {
        val existing = tts
        if (existing != null && initialized) {
            speakNowLocked(existing, cleaned, latch)
            return
        }
        pendingText = cleaned
        if (existing != null) {
            return
        }
        val appContext = context.applicationContext
        var engine: TextToSpeech? = null
        engine = TextToSpeech(appContext) { status ->
            synchronized(lock) {
                val current = engine
                if (current == null || current !== tts) {
                    try {
                        current?.shutdown()
                    } catch (_: Throwable) {}
                    return@synchronized
                }
                if (status == TextToSpeech.SUCCESS) {
                    configureEngineLocked(current)
                    initialized = true
                    val queued = pendingText
                    pendingText = null
                    if (!queued.isNullOrEmpty()) {
                        speakNowLocked(current, queued, activeLatch)
                    } else {
                        releaseActiveLatchLocked()
                    }
                } else {
                    Log.w(TAG, "TextToSpeech init failed with status=$status")
                    initialized = false
                    pendingText = null
                    releaseActiveLatchLocked()
                    try {
                        current.shutdown()
                    } catch (_: Throwable) {}
                    tts = null
                }
            }
        }
        tts = engine
    }

    @JvmStatic
    fun stop(): String {
        return try {
            synchronized(lock) {
                pendingText = null
                releaseActiveLatchLocked()
                tts?.stop()
            }
            "ok"
        } catch (t: Throwable) {
            Log.w(TAG, "stop failed", t)
            "error:${t.message ?: "tts stop failed"}"
        }
    }

    @JvmStatic
    fun shutdown() {
        synchronized(lock) {
            pendingText = null
            initialized = false
            releaseActiveLatchLocked()
            try {
                tts?.stop()
                tts?.shutdown()
            } catch (t: Throwable) {
                Log.w(TAG, "shutdown warning", t)
            } finally {
                tts = null
            }
        }
    }

    private fun configureEngineLocked(engine: TextToSpeech) {
        engine.setOnUtteranceProgressListener(object : UtteranceProgressListener() {
            override fun onStart(utteranceId: String?) {}
            override fun onDone(utteranceId: String?) {
                synchronized(lock) {
                    if (utteranceId == null || utteranceId == activeUtteranceId) {
                        releaseActiveLatchLocked()
                    }
                }
            }
            @Deprecated("Deprecated in Android API 21")
            override fun onError(utteranceId: String?) {
                synchronized(lock) {
                    if (utteranceId == null || utteranceId == activeUtteranceId) {
                        releaseActiveLatchLocked()
                    }
                }
            }
            override fun onError(utteranceId: String?, errorCode: Int) {
                synchronized(lock) {
                    if (utteranceId == null || utteranceId == activeUtteranceId) {
                        releaseActiveLatchLocked()
                    }
                }
            }
            override fun onStop(utteranceId: String?, interrupted: Boolean) {
                synchronized(lock) {
                    if (utteranceId == null || utteranceId == activeUtteranceId) {
                        releaseActiveLatchLocked()
                    }
                }
            }
        })
        try {
            val attrs = AudioAttributes.Builder()
                .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                .setUsage(AudioAttributes.USAGE_MEDIA)
                .build()
            engine.setAudioAttributes(attrs)
        } catch (t: Throwable) {
            Log.w(TAG, "setAudioAttributes failed", t)
        }
        val defaultLocale = Locale.getDefault()
        val langResult = engine.setLanguage(defaultLocale)
        if (langResult == TextToSpeech.LANG_MISSING_DATA ||
            langResult == TextToSpeech.LANG_NOT_SUPPORTED
        ) {
            engine.setLanguage(Locale.US)
        }
    }

    private fun speakNowLocked(engine: TextToSpeech, text: String, latch: CountDownLatch?) {
        val id = "nb-tts-${UUID.randomUUID()}"
        activeUtteranceId = id
        activeLatch = latch
        val rc = engine.speak(text, TextToSpeech.QUEUE_FLUSH, null, id)
        if (rc != TextToSpeech.SUCCESS) {
            releaseActiveLatchLocked()
        }
    }
}
