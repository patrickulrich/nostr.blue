# nostr.blue ProGuard rules
# Keep all JNI bridge classes, companions, inner classes, and flavor-switched bridges
# under dev.dioxus.main.** (static methods are invoked from Rust via JNI).
-keep class dev.dioxus.main.** { *; }
# Media3 (ExoPlayer) - rules bundled in AARs but explicit for safety
-keep class androidx.media3.** { *; }
-dontwarn androidx.media3.**
