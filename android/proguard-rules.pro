# nostr.blue ProGuard rules
# Keep all JNI bridge members in MainActivity (static + instance)
# Static methods are called from Rust via jni::call_static_method()
# Instance fields/methods are needed for ActivityResultLauncher and Intent flow
-keep class dev.dioxus.main.MainActivity { *; }
# Flavor-switched bridges (CloudAuthBridge, AutoMediaBridge) + Android Auto classes (playstore flavor)
-keep class dev.dioxus.main.CloudAuthBridge { *; }
-keep class dev.dioxus.main.AutoMediaBridge { *; }
-keep class dev.dioxus.main.BrowseCache { *; }
-keep class dev.dioxus.main.MediaBrowseTree { *; }
-keep class dev.dioxus.main.WavlakeClient { *; }
-keep class dev.dioxus.main.NativeAudioBridge { *; }
-keep class dev.dioxus.main.MediaPlaybackService { *; }
-keep class dev.dioxus.main.NotificationRelayService { *; }
-keep class dev.dioxus.main.NestForegroundService { *; }
-keep class dev.dioxus.main.HealthConnectBridge { *; }
# Media3 (ExoPlayer) - rules bundled in AARs but explicit for safety
-keep class androidx.media3.** { *; }
-dontwarn androidx.media3.**
