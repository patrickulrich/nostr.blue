package dev.dioxus.main

import android.content.Context
import android.content.Intent
import androidx.health.connect.client.HealthConnectClient
import androidx.health.connect.client.PermissionController
import androidx.health.connect.client.aggregate.AggregateMetric
import androidx.health.connect.client.aggregate.AggregationResult
import androidx.health.connect.client.records.ActiveCaloriesBurnedRecord
import androidx.health.connect.client.records.DistanceRecord
import androidx.health.connect.client.records.ElevationGainedRecord
import androidx.health.connect.client.records.ExerciseSessionRecord
import androidx.health.connect.client.records.HeartRateRecord
import androidx.health.connect.client.records.StepsRecord
import androidx.health.connect.client.records.TotalCaloriesBurnedRecord
import androidx.health.connect.client.request.AggregateRequest
import androidx.health.connect.client.request.ReadRecordsRequest
import androidx.health.connect.client.time.TimeRangeFilter
import androidx.health.connect.client.units.Energy
import androidx.health.connect.client.units.Length
import kotlinx.coroutines.runBlocking
import org.json.JSONArray
import org.json.JSONObject
import java.time.Instant

/**
 * Reads finished workouts from Android Health Connect - the single aggregator
 * every Android health source funnels into (Samsung Health/Galaxy Watch,
 * Google Fit, Fitbit, Garmin Connect, Strava, ...) - and maps each session to
 * a JSON object ready to become a NIP-101e kind 1301 event on the Rust side.
 *
 * Read-only. The caller (Rust) decides when to prompt for permission via
 * [requestPermissions]; every entry point is defensive and never throws.
 */
object HealthConnectBridge {
    private const val TAG = "HealthConnectBridge"

    /** Platform requestPermissions code (Android 14+ path). */
    private const val PERMISSIONS_REQUEST_CODE = 4711

    /** Hard bounds to prevent unbounded binder IPC pagination / N+1 exhaustion. */
    private const val MAX_PAGES = 10
    private const val MAX_SESSIONS = 200
    private const val MAX_AGGREGATE_CALLS = 50

    /** Minimum permission required to read finished workout sessions. */
    val REQUIRED_PERMISSIONS = setOf(
        androidx.health.connect.client.permission.HealthPermission
            .getReadPermission(ExerciseSessionRecord::class),
    )

    /** Read permissions for the seven record types the suggestion needs. */
    val PERMISSIONS = setOf(
        androidx.health.connect.client.permission.HealthPermission
            .getReadPermission(ExerciseSessionRecord::class),
        androidx.health.connect.client.permission.HealthPermission
            .getReadPermission(DistanceRecord::class),
        androidx.health.connect.client.permission.HealthPermission
            .getReadPermission(ActiveCaloriesBurnedRecord::class),
        androidx.health.connect.client.permission.HealthPermission
            .getReadPermission(TotalCaloriesBurnedRecord::class),
        androidx.health.connect.client.permission.HealthPermission
            .getReadPermission(HeartRateRecord::class),
        androidx.health.connect.client.permission.HealthPermission
            .getReadPermission(StepsRecord::class),
        androidx.health.connect.client.permission.HealthPermission
            .getReadPermission(ElevationGainedRecord::class),
    )

    /** Friendly names for well-known writers when their app isn't installed. */
    private val KNOWN_SOURCES = mapOf(
        "com.sec.android.app.shealth" to "Samsung Health",
        "com.google.android.apps.fitness" to "Google Fit",
        "com.google.android.apps.healthdata" to "Health Connect",
        "com.fitbit.FitbitMobile" to "Fitbit",
        "com.garmin.android.apps.connectmobile" to "Garmin Connect",
        "com.strava" to "Strava",
        "com.nike.plusgps" to "Nike Run Club",
    )

    fun isAvailable(context: Context): Boolean = try {
        HealthConnectClient.getSdkStatus(context) == HealthConnectClient.SDK_AVAILABLE
    } catch (t: Throwable) {
        android.util.Log.w(TAG, "Health Connect availability check failed", t)
        false
    }

    /**
     * True when the minimum required permission ([ExerciseSessionRecord]) is granted,
     * allowing workout import even when optional metric permissions were declined.
     */
    fun hasMinimumPermissions(context: Context): Boolean = try {
        val client = HealthConnectClient.getOrCreate(context)
        runBlocking {
            client.permissionController.getGrantedPermissions().containsAll(REQUIRED_PERMISSIONS)
        }
    } catch (e: Throwable) {
        android.util.Log.w(TAG, "Health Connect minimum permission check failed", e)
        false
    }

    /**
     * Returns `"full"` when all 7 permissions are granted, `"partial"` when
     * [REQUIRED_PERMISSIONS] are granted (optional metrics may be missing),
     * or `"none"` otherwise / on OEM service-bind failure.
     */
    fun getPermissionStatus(context: Context): String = try {
        val client = HealthConnectClient.getOrCreate(context)
        runBlocking {
            val granted = client.permissionController.getGrantedPermissions()
            when {
                granted.containsAll(PERMISSIONS) -> "full"
                granted.containsAll(REQUIRED_PERMISSIONS) -> "partial"
                else -> "none"
            }
        }
    } catch (e: Throwable) {
        android.util.Log.w(TAG, "Health Connect permission status check failed", e)
        "none"
    }

    /**
     * Build the subset of aggregate metrics for which the user actually granted
     * read permission so [HealthConnectClient.aggregate] never throws
     * [SecurityException] under partial grants.
     */
    private fun buildAllowedAggregateMetrics(granted: Set<String>): Set<AggregateMetric<*>> {
        val metrics = mutableSetOf<AggregateMetric<*>>()
        val hp = androidx.health.connect.client.permission.HealthPermission
        if (granted.contains(hp.getReadPermission(DistanceRecord::class))) {
            metrics.add(DistanceRecord.DISTANCE_TOTAL)
        }
        if (granted.contains(hp.getReadPermission(ActiveCaloriesBurnedRecord::class))) {
            metrics.add(ActiveCaloriesBurnedRecord.ACTIVE_CALORIES_TOTAL)
        }
        if (granted.contains(hp.getReadPermission(TotalCaloriesBurnedRecord::class))) {
            metrics.add(TotalCaloriesBurnedRecord.ENERGY_TOTAL)
        }
        if (granted.contains(hp.getReadPermission(HeartRateRecord::class))) {
            metrics.add(HeartRateRecord.BPM_AVG)
            metrics.add(HeartRateRecord.BPM_MAX)
        }
        if (granted.contains(hp.getReadPermission(StepsRecord::class))) {
            metrics.add(StepsRecord.COUNT_TOTAL)
        }
        if (granted.contains(hp.getReadPermission(ElevationGainedRecord::class))) {
            metrics.add(ElevationGainedRecord.ELEVATION_GAINED_TOTAL)
        }
        return metrics
    }

    /**
     * True when every permission in [PERMISSIONS] is granted. Also returns
     * false on OEM service-bind failures: some builds report the SDK as
     * available yet fail to bind the Health Connect service
     * ("Binding to service failed" RemoteException on ITEL/low-end devices),
     * so the permission check itself must be guarded.
     */
    fun hasAllPermissions(context: Context): Boolean = try {
        val client = HealthConnectClient.getOrCreate(context)
        // getGrantedPermissions() became suspend in connect-client 1.1.0.
        runBlocking {
            client.permissionController.getGrantedPermissions().containsAll(PERMISSIONS)
        }
    } catch (e: Exception) {
        android.util.Log.w(TAG, "Health Connect permission check failed", e)
        false
    } catch (e: Throwable) {
        android.util.Log.w(TAG, "Health Connect permission check failed", e)
        false
    }

    /**
     * Fire the Health Connect permission flow. Result delivery is polled
     * from Rust via [hasAllPermissions] afterwards - the system sheet runs
     * outside the app so there is no callback into native code.
     */
    fun requestPermissions(context: Context) {
        if (android.os.Build.VERSION.SDK_INT >= 34) {
            // On Android 14+ health permissions are platform runtime
            // permissions: the PermissionController contract extends the
            // androidx RequestMultiplePermissions contract here, whose
            // intent is only valid through registerForActivityResult —
            // startActivity() on it throws ActivityNotFoundException.
            // Use the platform permission dialog instead.
            val activity = context as? android.app.Activity
                ?: throw IllegalStateException(
                    "Health Connect permission dialog requires an active Activity (got ${context.javaClass.name})"
                )
            val perms = PERMISSIONS.map { it.toString() }.toTypedArray()
            activity.runOnUiThread {
                try {
                    activity.requestPermissions(perms, PERMISSIONS_REQUEST_CODE)
                } catch (t: Throwable) {
                    android.util.Log.w(TAG, "Health Connect permission request failed", t)
                }
            }
            return
        }
        // Android 8-13: Health Connect ships as a separate app; its
        // permission-activity intent resolves via the manifest <queries>.
        val intent: Intent = PermissionController
            .createRequestPermissionResultContract()
            .createIntent(context, PERMISSIONS)
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        val activity = context as? android.app.Activity
        if (activity != null) {
            activity.runOnUiThread {
                try {
                    activity.startActivity(intent)
                } catch (t: Throwable) {
                    android.util.Log.w(TAG, "Health Connect permission activity launch failed", t)
                }
            }
        } else {
            context.startActivity(intent)
        }
    }

    /**
     * Read sessions that ended within `sinceEpochSeconds..now` and return
     * them as a JSON array. Sessions whose type the NIP-101e workout vocabulary
     * cannot represent, or with non-positive duration, are skipped.
     */
    fun readWorkouts(context: Context, sinceEpochSeconds: Long): String {
        if (!isAvailable(context)) return "[]"
        val client = try {
            HealthConnectClient.getOrCreate(context)
        } catch (e: Throwable) {
            android.util.Log.w(TAG, "Health Connect client creation failed", e)
            return "error:${e.message ?: "client unavailable"}"
        }
        return try {
            runBlocking {
                val granted = client.permissionController.getGrantedPermissions()
                if (!granted.containsAll(REQUIRED_PERMISSIONS)) {
                    return@runBlocking "[]"
                }
                val allowedMetrics = buildAllowedAggregateMetrics(granted)
                val now = Instant.now()
                // Clamp since < now so clock skew or stale cursors never throw IllegalArgumentException.
                val sinceCandidate = Instant.ofEpochSecond(sinceEpochSeconds.coerceAtLeast(0L))
                if (!sinceCandidate.isBefore(now)) {
                    return@runBlocking "[]"
                }
                val collected = mutableListOf<ExerciseSessionRecord>()
                var pageToken: String? = null
                var pagesRead = 0
                while (pagesRead < MAX_PAGES && collected.size < MAX_SESSIONS) {
                    val response = client.readRecords(
                        ReadRecordsRequest(
                            ExerciseSessionRecord::class,
                            timeRangeFilter = TimeRangeFilter.between(sinceCandidate, now),
                            pageToken = pageToken,
                        )
                    )
                    for (rec in response.records) {
                        if (collected.size >= MAX_SESSIONS) break
                        collected.add(rec)
                    }
                    pagesRead += 1
                    val nextToken = response.pageToken
                    if (nextToken.isNullOrEmpty() || nextToken == pageToken) {
                        break
                    }
                    pageToken = nextToken
                }
                // Newest first so aggregate budget prioritizes the most recent workouts.
                collected.sortByDescending { it.endTime }
                val array = JSONArray()
                var aggregateCount = 0
                for (session in collected) {
                    val allowAggregate = allowedMetrics.isNotEmpty() && aggregateCount < MAX_AGGREGATE_CALLS
                    val mapped = mapSession(context, client, session, allowAggregate, allowedMetrics)
                    if (mapped != null) {
                        if (allowAggregate) aggregateCount += 1
                        array.put(mapped)
                    }
                }
                array.toString()
            }
        } catch (e: Throwable) {
            android.util.Log.w(TAG, "Failed to read workouts from Health Connect", e)
            "error:${e.message ?: "read failed"}"
        }
    }

    /** Returns null for unmapped types / non-positive durations. */
    private suspend fun mapSession(
        context: Context,
        client: HealthConnectClient,
        session: ExerciseSessionRecord,
        allowAggregate: Boolean,
        allowedMetrics: Set<AggregateMetric<*>>,
    ): JSONObject? {
        val code = exerciseCode(session.exerciseType) ?: run {
            android.util.Log.d(
                TAG,
                "Skipping session with unmapped exerciseType=${session.exerciseType}",
            )
            return null
        }
        val durationSeconds = java.time.Duration
            .between(session.startTime, session.endTime).seconds
        if (durationSeconds <= 0) {
            android.util.Log.d(TAG, "Skipping session with non-positive duration")
            return null
        }
        val totals = if (allowAggregate && allowedMetrics.isNotEmpty()) {
            aggregate(client, session, allowedMetrics)
        } else {
            null
        }
        val obj = JSONObject()
        obj.put("id", session.metadata.id)
        obj.put("exercise", code)
        session.title?.takeIf { it.isNotBlank() }?.let { obj.put("title", it) }
        obj.put("start", session.startTime.epochSecond)
        obj.put("end", session.endTime.epochSecond)
        lengthMeters(totals, DistanceRecord.DISTANCE_TOTAL)?.let { obj.put("distance", it) }
        // NIP-101e workout calories report active energy burned; total includes
        // basal burn, so it over-reports the workout if used as the primary figure.
        energyKcal(totals, ActiveCaloriesBurnedRecord.ACTIVE_CALORIES_TOTAL)
            ?.let { obj.put("activeCalories", it) }
        energyKcal(totals, TotalCaloriesBurnedRecord.ENERGY_TOTAL)
            ?.let { obj.put("totalCalories", it) }
        longValue(totals, HeartRateRecord.BPM_AVG)?.let { obj.put("avgHr", it.toDouble()) }
        longValue(totals, HeartRateRecord.BPM_MAX)?.let { obj.put("maxHr", it.toDouble()) }
        longValue(totals, StepsRecord.COUNT_TOTAL)?.let { obj.put("steps", it.toDouble()) }
        lengthMeters(totals, ElevationGainedRecord.ELEVATION_GAINED_TOTAL)
            ?.let { obj.put("elevation", it) }
        obj.put("source", resolveSourceName(context, session.metadata.dataOrigin.packageName))
        return obj
    }

    /**
     * connect-client 1.1.0 renamed `AggregateResponse` to
     * `AggregationResult`; `get(metric)` is nullable there.
     */
    private fun lengthMeters(totals: AggregationResult?, metric: AggregateMetric<Length>): Double? =
        totals?.get(metric)?.inMeters

    private fun energyKcal(totals: AggregationResult?, metric: AggregateMetric<Energy>): Double? =
        totals?.get(metric)?.inKilocalories

    private fun longValue(totals: AggregationResult?, metric: AggregateMetric<Long>): Long? =
        totals?.get(metric)

    /** One aggregate request over the exact session window for granted metrics only. */
    private suspend fun aggregate(
        client: HealthConnectClient,
        session: ExerciseSessionRecord,
        allowedMetrics: Set<AggregateMetric<*>>,
    ): AggregationResult? {
        if (allowedMetrics.isEmpty()) return null
        return try {
            client.aggregate(
                AggregateRequest(
                    metrics = allowedMetrics,
                    timeRangeFilter = TimeRangeFilter.between(session.startTime, session.endTime),
                )
            )
        } catch (e: Throwable) {
            android.util.Log.w(TAG, "Failed to aggregate workout metrics", e)
            null
        }
    }

    /**
     * Health Connect exercise-type constants mapped to the NIP-101e wire
     * vocabulary; anything else is skipped rather than mislabeled.
     */
    private fun exerciseCode(type: Int): String? = when (type) {
        ExerciseSessionRecord.EXERCISE_TYPE_RUNNING,
        ExerciseSessionRecord.EXERCISE_TYPE_RUNNING_TREADMILL,
            -> "running"
        ExerciseSessionRecord.EXERCISE_TYPE_WALKING -> "walking"
        ExerciseSessionRecord.EXERCISE_TYPE_BIKING,
        ExerciseSessionRecord.EXERCISE_TYPE_BIKING_STATIONARY,
            -> "cycling"
        ExerciseSessionRecord.EXERCISE_TYPE_HIKING -> "hiking"
        ExerciseSessionRecord.EXERCISE_TYPE_SWIMMING_POOL,
        ExerciseSessionRecord.EXERCISE_TYPE_SWIMMING_OPEN_WATER,
            -> "swimming"
        ExerciseSessionRecord.EXERCISE_TYPE_ROWING,
        ExerciseSessionRecord.EXERCISE_TYPE_ROWING_MACHINE,
            -> "rowing"
        ExerciseSessionRecord.EXERCISE_TYPE_STRENGTH_TRAINING,
        ExerciseSessionRecord.EXERCISE_TYPE_WEIGHTLIFTING,
        ExerciseSessionRecord.EXERCISE_TYPE_CALISTHENICS,
            -> "strength"
        ExerciseSessionRecord.EXERCISE_TYPE_YOGA -> "yoga"
        else -> null
    }

    /** Installed app label, else the well-known map, else the raw package. */
    private fun resolveSourceName(context: Context, packageName: String): String {
        if (packageName.isBlank()) return "Health Connect"
        try {
            val info = context.packageManager.getApplicationInfo(packageName, 0)
            val label = context.packageManager.getApplicationLabel(info).toString()
            if (label.isNotBlank()) return label
        } catch (e: Throwable) {
            // Not installed / uninstalled; fall through to the known map.
        }
        return KNOWN_SOURCES[packageName] ?: packageName
    }
}
