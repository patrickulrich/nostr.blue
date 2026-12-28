package dev.dioxus.main

import android.content.Context
import android.media.AudioAttributes
import android.speech.tts.TextToSpeech
import android.util.Log
import java.util.Locale
import java.util.UUID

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

    @JvmStatic
    fun speak(context: Context, text: String): String {
        val cleaned = text.trim()
        if (cleaned.isEmpty()) {
            return "ok"
        }
        return try {
            synchronized(lock) {
                val existing = tts
                if (existing != null && initialized) {
                    speakNowLocked(existing, cleaned)
                    return "ok"
                }
                pendingText = cleaned
                if (existing != null) {
                    return "ok"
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
                                speakNowLocked(current, queued)
                            }
                        } else {
                            Log.w(TAG, "TextToSpeech init failed with status=$status")
                            initialized = false
                            pendingText = null
                            try {
                                current.shutdown()
                            } catch (_: Throwable) {}
                            tts = null
                        }
                    }
                }
                tts = engine
            }
            "ok"
        } catch (t: Throwable) {
            Log.e(TAG, "speak failed", t)
            "error:${t.message ?: "tts speak failed"}"
        }
    }

    @JvmStatic
    fun stop(): String {
        return try {
            synchronized(lock) {
                pendingText = null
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

    private fun speakNowLocked(engine: TextToSpeech, text: String) {
        engine.speak(text, TextToSpeech.QUEUE_FLUSH, null, "nb-tts-${UUID.randomUUID()}")
    }
}
