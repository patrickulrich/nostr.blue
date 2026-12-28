# Android Variants Guide (`mobile` FOSS APK vs `playstore` Google Play AAB)

Authoritative guide for building, extending, and auditing the two distinct Android editions of `nostr.blue`.

---

## 1. Edition Contract

| Dimension | `mobile` (FOSS / GitHub / Zapstore APK) | `playstore` (Google Play Store AAB) |
|---|---|---|
| **Application ID** | `com.nostr.blue.foss` | `com.nostr.blue` |
| **Build script** | `./scripts/build-android.sh` | `./scripts/google-play.sh` |
| **Cargo features** | `--no-default-features --features mobile` | `--no-default-features --features playstore` |
| **Package format** | Signed/debug `.apk` (`nostrblue-release.apk`) | Signed/debug `.aab` (`nostrblue-android-play-store-release.aab`) |
| **Google Play Services (GMS)** | **ZERO** (no `com.google.android.gms`, no `credentials-play-services-auth`, no `googleid`) | Included (`play-services-auth`, `credentials-play-services-auth`, `googleid`) |
| **Unified `/wallet` Hub & CLINK (`clink_store`, `CLINK_DEBIT`)** | Enabled (`nostrblue-wallets-ui`, `/wallet`, CLINK Offers `21001` + Debits `21002` + budgets) | **Compiled out** (zero `/wallet`, `nostrblue-wallets-ui`, `clink_store`, or `CLINK_DEBIT`; read-only `noffer1…` copy chip only) |
| **Cashu (`cashu` / `cashu_native`)** | Enabled (`cdk 0.18.8` + `cdk-redb`, `nostrblue-wallets-ui`) | **Compiled out** (zero `nostrblue-wallets-ui` / `cdk`) |
| **Spark Lightning (`spark` / `spark_native`)** | Enabled opt-in (`nostrblue-spark`, `/wallet?asset=btc&wallet=spark`) | **Compiled out** (zero `nostrblue-spark`) |
| **Bitcoin Cash (`bch` / `bch_native`)** | Enabled opt-in (`nostrblue-bch`, BIP-44 P2PKH + Fulcrum WSS) | **Compiled out** (zero `nostrblue-bch`) |
| **Scruple (`scruple` / `scruple_native`)** | Enabled opt-in (`nostrblue-scruple`, SIP-0002 eCash + L1 SQIsign) | **Compiled out** (zero `nostrblue-scruple`, `scruple-cash-*`, `winterfell`, `sqisign`, `fips204`) |
| **Mostro P2P (`mostro`)** | Enabled (`mostro-core 0.18.0`, `nostrblue-mostro`, `nostrblue-mostro-ui`) | **Compiled out** (zero `mostro-core` / `nostrblue-mostro` / `nostrblue-mostro-ui`) |
| **Marketplace (NIP-99)** | Enabled (physical goods + Lightning/Spark/Cashu/BCH/Scruple) | Enabled (physical goods; Cashu, Spark, BCH & Scruple wallet rails compiled out; NWC + BIP-21/L1 QR/Copy + Pay Later) |
| **NWC (NIP-47)** | Enabled | Enabled (non-custodial remote wallet connector) |
| **External payment URI intents** (`external_payment_uris`) | Enabled (`lightning:`, `bitcoin:`, `bitcoincash:`, `payto:`, `cashu:`, `scruple:`, `scash:`, `scruple-ecash:`, `spark:` in `<queries>`) | **Compiled out** (zero crypto URI `<queries>`; NWC + QR/copy only) |
| **AI Chat (PPQ / Routstr)** (`direct_digital_payments`) | Full (BYOK + in-app Lightning/Cashu credit top-ups + report button) | **BYOK-only** (paste existing API keys; no in-app credit purchase UI; in-app report button included) |
| **Google Drive Key Backup** | Zero-GMS **RFC 8252 Browser OAuth 2.0 + PKCE** (`CloudAuthBridge.kt` in `mobile` flavor) + OkHttp | Native **CredentialManager + Play Services Identity** (`CloudAuthBridge.kt` in `playstore` flavor) + OkHttp |
| **Media3 Audio & Background Playback** | Enabled (`androidx.media3`, lock-screen, notification, Bluetooth — pure AOSP) | Enabled + **Android Auto** (`com.google.android.gms.car.*`, `MediaBrowseTree`, `BrowseCache`, `WavlakeClient`) |
| **Health Connect (NIP-101e Workouts)** | Enabled (`androidx.health.connect`, AOSP Android 14+, graceful unavailable fallback) | Enabled |
| **NIP-55 Signer (Amber)** | Enabled | Enabled |

**Why distinct Application IDs?** Google Play App Signing re-signs AAB releases with a Google-managed key that differs from the local GitHub/Zapstore keystore. Using `com.nostr.blue` for Play Store and `com.nostr.blue.foss` for FOSS APKs allows side-by-side installation, prevents `INSTALL_FAILED_UPDATE_INCOMPATIBLE` signature conflicts, and ensures Play Store auto-updates never overwrite a user's Cashu+Mostro install.

---

## 2. Flavor Overlay Directory Map

```text
android/
├── AndroidManifest.xml                  # Shared base manifest with FLAVOR_* merge markers
├── MainActivity.kt                      # Shared Activity/JNI bridge (delegates to CloudAuthBridge & AutoMediaBridge)
├── proguard-rules.pro                   # JNI & Media3 keep rules
├── kotlin/dev/dioxus/main/              # Shared AOSP Kotlin (MediaPlaybackService, NativeAudioBridge, HealthConnectBridge, NotificationRelayService)
├── res/                                 # Shared launcher icons, drawables, file_paths, network_security_config
├── prebuilt/openssl/                    # Repo-vendored 16 KB-aligned OpenSSL (libssl.so / libcrypto.so)
└── flavors/
    ├── mobile/                          # FOSS APK overlay (ZERO GMS)
    │   ├── gradle-deps.txt              # Pure AndroidX + Media3 + Health Connect + OkHttp + Coroutines
    │   ├── manifest-queries.xml         # lightning:, bitcoin:, bitcoincash:, payto:, cashu:, scruple:, scash:, scruple-ecash:, spark: <queries>
    │   └── kotlin/dev/dioxus/main/
    │       ├── CloudAuthBridge.kt       # Zero-GMS RFC 8252 system-browser PKCE OAuth
    │       └── AutoMediaBridge.kt       # AOSP Media3 session callback (no Android Auto)
    └── playstore/                       # Google Play AAB overlay
        ├── gradle-deps.txt              # Base + play-services-auth + credentials-play-services-auth + googleid
        ├── manifest-activity-filters.xml# MEDIA_PLAY_FROM_SEARCH
        ├── manifest-app-metadata.xml    # com.google.android.gms.car.application & SmallIcon
        ├── res/xml/automotive_app_desc.xml
        └── kotlin/dev/dioxus/main/
            ├── CloudAuthBridge.kt       # CredentialManager + Play Services Identity
            ├── AutoMediaBridge.kt       # Android Auto browse/search/resumption callback
            ├── BrowseCache.kt
            ├── MediaBrowseTree.kt
            └── WavlakeClient.kt
```

`scripts/android-build-common.sh` merges the active flavor manifest, patches `import <APP_ID>.R` and `typealias BuildConfig = <APP_ID>.BuildConfig` into `target/android-flavor-stage/<flavor>/MainActivity.kt`, temporarily writes flavor `identifier` + `gradle_dependencies` into `Dioxus.toml` (always restored on `EXIT`), cleans stale flavor files from `$DX_ANDROID` before overlaying, enforces 16 KB ELF LOAD alignment + `GNU_RELRO` + `zipalign -P 16`, and packages the APK or AAB.

---

## 3. Local Build & Compliance Audit Commands

```bash
# Fast static compliance audit (no Android SDK required):
# Verifies zero GMS in base/mobile, valid merged XML manifests, and
# `cargo tree --edges normal --features playstore` excludes cdk/mostro/nostrblue-mostro-ui/nostrblue-wallets-ui/bch/scruple/spark.
./scripts/verify-android-variants.sh --source-only

# Build FOSS debug APK (com.nostr.blue.foss) and audit bytecode + manifest
./scripts/build-android.sh
./scripts/verify-android-variants.sh --source-only --apk nostrblue-debug.apk

# Build Play Store dry-run debug AAB (com.nostr.blue, no signing secrets required)
ANDROID_BUILD_MODE=debug ./scripts/google-play.sh
./scripts/verify-android-variants.sh --no-cargo-tree --aab nostrblue-android-play-store-debug.aab

# Release builds (require ANDROID_KEYSTORE_FILE / PASSWORD / ALIAS / KEY_PASSWORD)
ANDROID_BUILD_MODE=release ./scripts/build-android.sh
./scripts/google-play.sh
```

---

## 4. Zapstore CI Auto-Publishing (`zsp`)

`.github/workflows/deploy.yml` includes an opt-in `publish-zapstore` job that runs after `publish-release` uploads the signed FOSS APK (`nostrblue-android-arm64-release.apk`).

**One-time maintainer activation**:
1. Install Zapstore CLI locally: `go install github.com/zapstore/zsp/v2/cmd/zsp@latest`
2. Run `zsp` in the repo root to prove signing-key ownership and generate `zapstore.yaml` targeting `com.nostr.blue.foss` / `nostrblue-android-arm64-release.apk`. Commit `zapstore.yaml`.
3. In GitHub repository settings:
   - Add Actions **Secret** `ZAPSTORE_SIGN_WITH` (publisher Nostr `nsec1...`).
   - Add Actions **Variable** `ENABLE_ZAPSTORE_PUBLISH` = `true`.

Subsequent releases on `main` automatically publish the signed FOSS APK to Zapstore.
