package dev.dioxus.main

import android.content.ContentResolver
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.OpenableColumns
import android.util.Log
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.io.FileOutputStream
import java.util.Locale
import java.util.UUID
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicLong

/**
 * Pure-AOSP incoming deep-link (`nostr:`, `https://nostr.blue`) and share target
 * (`ACTION_SEND`, `ACTION_SEND_MULTIPLE`) staging bridge.
 *
 * Security & memory invariants:
 * - Strictly rejects `file://` URIs and own-app `content://` authorities to block
 *   private-file exfiltration via malicious local intents.
 * - Streams `content://` payloads on a dedicated I/O worker thread into app-private
 *   `cacheDir/incoming_share/<batchId>/` files (never base64 over JNI) with hard
 *   per-file (100 MiB), per-batch (150 MiB), and count (20) caps.
 * - Tags every captured intent with a monotonic sequence number so cold-start
 *   `takePending*()` drains never double-deliver alongside live JNI pushes.
 */
object IncomingIntentBridge {
    private const val TAG = "nostr.blue.IncomingIntent"
    private const val SHARE_CACHE_DIR = "incoming_share"
    private const val MAX_DEEP_LINK_LEN = 4096
    private const val MAX_TEXT_CHARS = 32 * 1024
    private const val MAX_SHARE_FILES = 20
    private const val MAX_SINGLE_FILE_BYTES = 100L * 1024L * 1024L
    private const val MAX_BATCH_BYTES = 150L * 1024L * 1024L
    private const val STALE_BATCH_TTL_MILLIS = 30L * 60L * 1000L
    private val BATCH_ID_REGEX = Regex("^[A-Za-z0-9_-]{1,64}$")

    private val lock = Any()
    private val seqCounter = AtomicLong(1L)
    private val ioExecutor = Executors.newSingleThreadExecutor { runnable ->
        Thread(runnable, "nb-incoming-share-io").apply { isDaemon = true }
    }

    private var pendingDeepLinkJson: String? = null
    private var pendingIncomingShareJson: String? = null

    fun handleIntent(
        activity: MainActivity,
        intent: Intent?,
        isLaunchFromHistory: Boolean,
        hasSavedState: Boolean,
    ) {
        if (intent == null || hasSavedState || isLaunchFromHistory) return
        when (intent.action) {
            Intent.ACTION_VIEW -> handleViewIntent(intent)
            Intent.ACTION_SEND -> handleSendIntent(activity, intent, multiple = false)
            Intent.ACTION_SEND_MULTIPLE -> handleSendIntent(activity, intent, multiple = true)
        }
    }

    private fun handleViewIntent(intent: Intent) {
        val data = intent.data ?: return
        val scheme = data.scheme?.lowercase(Locale.ROOT).orEmpty()
        val isNostrScheme = scheme == "nostr"
        val isVerifiedAppLink = scheme == "https" &&
            data.host?.equals("nostr.blue", ignoreCase = true) == true
        if (!isNostrScheme && !isVerifiedAppLink) return

        val rawUri = data.toString().trim()
        if (rawUri.isEmpty() || rawUri.length > MAX_DEEP_LINK_LEN) {
            Log.w(TAG, "Ignored deep link with invalid length=${rawUri.length}")
            return
        }

        val seq = seqCounter.getAndIncrement()
        val payload = JSONObject()
            .put("seq", seq)
            .put("uri", rawUri)
            .toString()

        synchronized(lock) {
            pendingDeepLinkJson = payload
        }
        try {
            MainActivity.notifyIncomingDeepLink(seq, rawUri)
        } catch (_: UnsatisfiedLinkError) {
            // Cold start before libdioxusmain.so initializes: Rust will drain via takePendingDeepLink().
        }
    }

    private fun handleSendIntent(activity: MainActivity, intent: Intent, multiple: Boolean) {
        val subject = intent.getStringExtra(Intent.EXTRA_SUBJECT)
            ?.trim()
            ?.take(MAX_TEXT_CHARS)
            ?.takeIf { it.isNotEmpty() }
        val text = intent.getStringExtra(Intent.EXTRA_TEXT)
            ?.trim()
            ?.take(MAX_TEXT_CHARS)
            ?.takeIf { it.isNotEmpty() }

        val uris = extractSharedUris(intent, multiple)
        if (subject == null && text == null && uris.isEmpty()) {
            Log.d(TAG, "Ignored empty incoming share intent")
            return
        }

        val appContext = activity.applicationContext
        val cacheDir = appContext.cacheDir
        val ownPackage = appContext.packageName
        val resolver = appContext.contentResolver
        val fallbackMime = intent.type?.trim()?.takeIf { it.isNotEmpty() } ?: "application/octet-stream"
        val seq = seqCounter.getAndIncrement()
        val batchId = UUID.randomUUID().toString().replace("-", "")

        // Stage files asynchronously on our I/O worker thread so we never block the UI thread
        // while keeping read grants valid for the intent's lifetime.
        ioExecutor.execute {
            try {
                val filesJson = JSONArray()
                val batchDir = File(File(cacheDir, SHARE_CACHE_DIR), batchId)
                var totalBytes = 0L

                val cappedUris = uris.take(MAX_SHARE_FILES)
                for ((idx, uri) in cappedUris.withIndex()) {
                    val item = stageSingleUri(
                        uri = uri,
                        index = idx,
                        batchDir = batchDir,
                        ownPackage = ownPackage,
                        resolver = resolver,
                        fallbackMime = fallbackMime,
                        currentBatchBytes = totalBytes,
                    )
                    totalBytes += item.optLong("stagedBytes", 0L)
                    item.remove("stagedBytes")
                    filesJson.put(item)
                }

                if (uris.size > MAX_SHARE_FILES) {
                    filesJson.put(
                        JSONObject()
                            .put("id", "overflow")
                            .put("path", "")
                            .put("name", "${uris.size - MAX_SHARE_FILES} additional file(s)")
                            .put("mimeType", "application/octet-stream")
                            .put("sizeBytes", 0L)
                            .put("error", "Only the first $MAX_SHARE_FILES shared files can be attached at once")
                    )
                }

                val payload = JSONObject()
                    .put("seq", seq)
                    .put("batchId", batchId)
                    .put("subject", subject ?: JSONObject.NULL)
                    .put("text", text ?: JSONObject.NULL)
                    .put("files", filesJson)
                    .toString()

                synchronized(lock) {
                    pendingIncomingShareJson = payload
                }
                try {
                    MainActivity.notifyIncomingShare(seq, payload)
                } catch (_: UnsatisfiedLinkError) {
                    // Cold start before native library loads: Rust drains via takePendingIncomingShare().
                }
            } catch (e: Exception) {
                Log.e(TAG, "Failed to stage incoming share batch $batchId", e)
            }
        }
    }

    @Suppress("DEPRECATION")
    private fun extractSharedUris(intent: Intent, multiple: Boolean): List<Uri> {
        val out = LinkedHashSet<Uri>()
        if (multiple) {
            val list: ArrayList<Uri>? = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri::class.java)
            } else {
                intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM)
            }
            if (list != null) {
                out.addAll(list)
            }
        } else {
            val single: Uri? = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java)
            } else {
                intent.getParcelableExtra(Intent.EXTRA_STREAM)
            }
            if (single != null) {
                out.add(single)
            }
        }

        // Some Android apps populate ClipData instead of (or alongside) EXTRA_STREAM.
        val clip = intent.clipData
        if (clip != null) {
            for (i in 0 until clip.itemCount) {
                val clipUri = clip.getItemAt(i)?.uri
                if (clipUri != null) {
                    out.add(clipUri)
                }
            }
        }
        return out.toList()
    }

    private fun stageSingleUri(
        uri: Uri,
        index: Int,
        batchDir: File,
        ownPackage: String,
        resolver: ContentResolver,
        fallbackMime: String,
        currentBatchBytes: Long,
    ): JSONObject {
        val id = "f_$index"
        val scheme = uri.scheme?.lowercase(Locale.ROOT).orEmpty()
        if (scheme != ContentResolver.SCHEME_CONTENT) {
            Log.w(TAG, "Rejected non-content shared URI scheme='$scheme'")
            return errorFileJson(id, "shared_file_$index", fallbackMime, "Only content:// shared files are supported")
        }

        if (isOwnPackageAuthority(uri, ownPackage)) {
            Log.w(TAG, "Rejected own-package shared URI authority='${uri.authority}' encoded='${uri.encodedAuthority}' host='${uri.host}'")
            return errorFileJson(id, "shared_file_$index", fallbackMime, "Cannot import internal app file")
        }

        val (rawName, queriedSize) = queryDisplayMeta(resolver, uri)
        val mimeType = resolveMimeType(resolver, uri, rawName, fallbackMime)
        val safeName = sanitizeFilename(rawName, mimeType, index)

        if (queriedSize > MAX_SINGLE_FILE_BYTES) {
            return errorFileJson(id, safeName, mimeType, "File exceeds 100 MB limit")
        }
        if (queriedSize > 0 && currentBatchBytes + queriedSize > MAX_BATCH_BYTES) {
            return errorFileJson(id, safeName, mimeType, "Shared batch exceeds 150 MB total limit")
        }

        if (!batchDir.exists() && !batchDir.mkdirs()) {
            return errorFileJson(id, safeName, mimeType, "Could not prepare temporary cache directory")
        }

        val destFile = File(batchDir, "${index}_$safeName")
        var written = 0L
        try {
            val stream = resolver.openInputStream(uri)
                ?: return errorFileJson(id, safeName, mimeType, "Could not open shared file")
            stream.use { input ->
                FileOutputStream(destFile).use { output ->
                    val buffer = ByteArray(64 * 1024)
                    while (true) {
                        val read = input.read(buffer)
                        if (read <= 0) break
                        written += read
                        if (written > MAX_SINGLE_FILE_BYTES) {
                            destFile.delete()
                            return errorFileJson(id, safeName, mimeType, "File exceeds 100 MB limit")
                        }
                        if (currentBatchBytes + written > MAX_BATCH_BYTES) {
                            destFile.delete()
                            return errorFileJson(id, safeName, mimeType, "Shared batch exceeds 150 MB total limit")
                        }
                        output.write(buffer, 0, read)
                    }
                    output.flush()
                }
            }
        } catch (e: SecurityException) {
            destFile.delete()
            Log.w(TAG, "Permission denied reading shared URI", e)
            return errorFileJson(id, safeName, mimeType, "Permission denied reading shared file")
        } catch (e: Exception) {
            destFile.delete()
            Log.w(TAG, "Error copying shared URI", e)
            return errorFileJson(id, safeName, mimeType, "Failed to read shared file")
        }

        if (written <= 0L) {
            destFile.delete()
            return errorFileJson(id, safeName, mimeType, "Shared file is empty")
        }

        return JSONObject()
            .put("id", id)
            .put("path", destFile.absolutePath)
            .put("name", safeName)
            .put("mimeType", mimeType)
            .put("sizeBytes", written)
            .put("stagedBytes", written)
            .put("error", JSONObject.NULL)
    }

    /**
     * Rejects empty authorities and any authority targeting our own package,
     * including Android multi-user `userId@authority` prefixes (e.g.
     * `content://0@com.nostr.blue.fileprovider/...`) and percent-encoded variants.
     */
    private fun isOwnPackageAuthority(uri: Uri, ownPackage: String): Boolean {
        val ownLower = ownPackage.trim().lowercase(Locale.ROOT)
        if (ownLower.isEmpty()) return true

        val rawAuthority = uri.authority?.trim()?.lowercase(Locale.ROOT).orEmpty()
        if (rawAuthority.isEmpty()) return true

        val candidates = mutableListOf<String>()
        candidates.add(rawAuthority)
        candidates.add(rawAuthority.substringAfterLast('@'))

        uri.encodedAuthority?.trim()?.lowercase(Locale.ROOT)?.let { enc ->
            if (enc.isNotEmpty()) {
                candidates.add(enc)
                candidates.add(enc.substringAfterLast('@'))
                val decoded = Uri.decode(enc).trim().lowercase(Locale.ROOT)
                candidates.add(decoded)
                candidates.add(decoded.substringAfterLast('@'))
            }
        }

        uri.host?.trim()?.lowercase(Locale.ROOT)?.let { host ->
            if (host.isNotEmpty()) {
                candidates.add(host)
                candidates.add(host.substringAfterLast('@'))
            }
        }

        return candidates.any { candidate ->
            val normalized = candidate.substringBefore(':').trimEnd('.')
            normalized.isEmpty() ||
                normalized == ownLower ||
                normalized.startsWith("$ownLower.")
        }
    }

    private fun errorFileJson(id: String, name: String, mimeType: String, error: String): JSONObject =
        JSONObject()
            .put("id", id)
            .put("path", "")
            .put("name", name)
            .put("mimeType", mimeType)
            .put("sizeBytes", 0L)
            .put("stagedBytes", 0L)
            .put("error", error)

    private fun queryDisplayMeta(resolver: ContentResolver, uri: Uri): Pair<String?, Long> {
        var name: String? = null
        var size = -1L
        try {
            resolver.query(
                uri,
                arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE),
                null,
                null,
                null,
            )?.use { cursor ->
                if (cursor.moveToFirst()) {
                    val nameIdx = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                    if (nameIdx >= 0 && !cursor.isNull(nameIdx)) {
                        name = cursor.getString(nameIdx)
                    }
                    val sizeIdx = cursor.getColumnIndex(OpenableColumns.SIZE)
                    if (sizeIdx >= 0 && !cursor.isNull(sizeIdx)) {
                        size = cursor.getLong(sizeIdx)
                    }
                }
            }
        } catch (e: Exception) {
            Log.d(TAG, "OpenableColumns query skipped: ${e.message}")
        }
        return Pair(name, size)
    }

    private fun resolveMimeType(
        resolver: ContentResolver,
        uri: Uri,
        displayName: String?,
        fallbackMime: String,
    ): String {
        val resolved = try {
            resolver.getType(uri)
        } catch (_: Exception) {
            null
        }
        if (!resolved.isNullOrBlank() && resolved != "*/*") {
            return resolved
        }
        val lower = displayName?.lowercase(Locale.ROOT).orEmpty()
        return when {
            lower.endsWith(".jpg") || lower.endsWith(".jpeg") -> "image/jpeg"
            lower.endsWith(".png") -> "image/png"
            lower.endsWith(".gif") -> "image/gif"
            lower.endsWith(".webp") -> "image/webp"
            lower.endsWith(".avif") -> "image/avif"
            lower.endsWith(".mp4") -> "video/mp4"
            lower.endsWith(".webm") -> "video/webm"
            lower.endsWith(".mov") -> "video/quicktime"
            lower.endsWith(".mp3") -> "audio/mpeg"
            lower.endsWith(".ogg") -> "audio/ogg"
            lower.endsWith(".wav") -> "audio/wav"
            lower.endsWith(".m4a") -> "audio/mp4"
            lower.endsWith(".pdf") -> "application/pdf"
            fallbackMime != "*/*" -> fallbackMime
            else -> "application/octet-stream"
        }
    }

    private fun sanitizeFilename(rawName: String?, mimeType: String, index: Int): String {
        val base = rawName
            ?.substringAfterLast('/')
            ?.substringAfterLast('\\')
            ?.trim()
            .orEmpty()
        val cleaned = base
            .replace(Regex("[^A-Za-z0-9._-]"), "_")
            .trimStart('.')
            .take(96)
        if (cleaned.isNotEmpty()) {
            return cleaned
        }
        val ext = when {
            mimeType == "image/jpeg" -> "jpg"
            mimeType == "image/png" -> "png"
            mimeType == "image/gif" -> "gif"
            mimeType == "image/webp" -> "webp"
            mimeType.startsWith("image/") -> "img"
            mimeType == "video/mp4" -> "mp4"
            mimeType == "video/webm" -> "webm"
            mimeType.startsWith("video/") -> "mp4"
            mimeType == "audio/mpeg" -> "mp3"
            mimeType == "audio/ogg" -> "ogg"
            mimeType.startsWith("audio/") -> "m4a"
            mimeType == "application/pdf" -> "pdf"
            else -> "bin"
        }
        return "shared_${index + 1}.$ext"
    }

    fun takePendingDeepLink(): String? = synchronized(lock) {
        val v = pendingDeepLinkJson
        pendingDeepLinkJson = null
        v
    }

    fun takePendingIncomingShare(): String? = synchronized(lock) {
        val v = pendingIncomingShareJson
        pendingIncomingShareJson = null
        v
    }

    fun cleanupBatch(cacheDir: File, batchId: String) {
        if (!BATCH_ID_REGEX.matches(batchId)) return
        val dir = File(File(cacheDir, SHARE_CACHE_DIR), batchId)
        try {
            if (dir.exists()) {
                dir.deleteRecursively()
            }
        } catch (e: Exception) {
            Log.d(TAG, "Failed to cleanup share batch $batchId: ${e.message}")
        }
    }

    fun cleanupStaleBatches(cacheDir: File, preserveMillis: Long = STALE_BATCH_TTL_MILLIS) {
        val root = File(cacheDir, SHARE_CACHE_DIR)
        if (!root.exists() || !root.isDirectory) return
        val cutoff = System.currentTimeMillis() - preserveMillis
        root.listFiles()?.forEach { child ->
            if (child.lastModified() < cutoff) {
                try {
                    child.deleteRecursively()
                } catch (e: Exception) {
                    Log.d(TAG, "Could not delete stale incoming share cache ${child.name}: ${e.message}")
                }
            }
        }
    }
}
