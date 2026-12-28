# nostr.blue

A multi-platform Nostr client built using **Rust + Dioxus + Nostr Dev Kit** with integrated CDK wallet.

![Version](https://img.shields.io/badge/version-0.8.24-blue)
![License](https://img.shields.io/badge/license-MIT-green)
![Rust](https://img.shields.io/badge/rust-1.95+-orange)
![Platforms](https://img.shields.io/badge/platforms-Web%20%7C%20Android%20%7C%20Desktop-blue)
![CDK](https://img.shields.io/badge/CDK-0.18.8-purple)

## 🌟 Overview

nostr.blue is a modern Nostr client built entirely in Rust. It runs as a WebAssembly app in browsers, as a native Android app via WebView, and as a Linux desktop application. It provides a broad Nostr experience across social feeds, code collaboration, marketplaces, publishing, media, and payments, with a shared cross-platform application layer for web, Android, and desktop.

## ⚡ Nostr Features

- **Global `+` Create Launcher & Customizable Navigation** - Raised double-arc `+` launcher with a context-aware keystone shortcut, frosted `More` sub-menu, customizable **`Fast Pass`** quick-access shelf, categorized `All Apps` directory, unified single-bar mobile Home header, true-bottom docked music player, and minimalist scrollbars
- **Real-time Social Feeds** - Smart relay routing using the outbox model (NIP-65), per-key reactive entity caches, and interactive 3-tier NIP-42 relay authentication
- **Web-of-Trust Search (Brainstorm)** - GrapeRank-ranked NIP-50 search (`wss://search.brainstorm.world`) and Brainstorm Open Ranking (ORE) API integration with personalized POV observer support, dialect-aware fallback to standard NIP-50 relays, and live profile typeahead
- **Attestations & Trusted Lists** - Publish, update, revoke, and request verifiable Nostr Attestations (kinds `31871`, `31872`), manage Trusted Attestors & proficiencies (`30392–30395` + legacy `31873`/`31874`/`11871`), pure-Rust NIP-03 OpenTimestamps anchoring & verification (`1040`), NIP-OA Owner-to-Agent delegation & NIP-42 AUTH proofs, structured `kind 34259` Entity Star Ratings, and a 4-tab `/attestations` workspace
- **Encrypted Messaging** - Full DM support with NIP-17 (private, including kind-15 encrypted media), NIP-44 (versioned encryption), NIP-EE / Marmot (RFC 9420 MLS encrypted group chats with persistent history, `encrypted-media-v2`, large-blob vault, and full admin UI), and NIP-04 (legacy)
- **Lightning Zaps** - Send and receive Bitcoin micropayments (NIP-57) with private zaps (DIP-03), zap splits, and NWC integration (NIP-47)
- **Payment Targets** - Alternative payment addresses on profiles (NIP-A3 `payto`: Bitcoin, Monero, Ethereum, Cash App, PayPal, …) with QR, copy, and wallet handoff (copy/QR on Google Play edition)
- **AI Chat & MCP Tools** - Provider-aware AI chat (PPQ, Routstr, OpenAI-compatible BYOK providers) with a bounded multi-round tool loop (up to 5 rounds), zero-dependency Streamable HTTP MCP client, built-in Brainstorm WoT / Attestation / Nostr tools, custom MCP servers, and in-app response reporting
- **Rich Media & Live Audio** - Polls (NIP-88 & zap polls), Livestreaming & MoQ Nests (NIP-53), Voice Messages (NIP-A0), Podcasts (NIP-F4 & RSS), Music & Radio, Photos, Stories, and short-form Verts
- **Maps, Places, Trip Boards, Weather & Fitness** - Interactive MapLibre + PMTiles maps, Places & BTCMap merchant discovery with future-time *"Open At…"* hours, *"Spin Nearby"* roulette, collaborative NBIP-01 Trip Boards (split map/itinerary, along-the-route suggestions, encrypted Packing & Notes, GPX/GeoJSON/Markdown exports), Check-Ins (`#spent-sats`), private Travel Passport scratch maps, local Weather dashboard (OpenMeteo, NWS alerts, RainViewer radar), and Fitness Workouts (NIP-101e with Android Health Connect import)
- **Blossom Media Management** - Upload, delete, and mirror media across Blossom servers with the full BUD suite: dedupe/preflight uploads (BUD-01/02/06), server-side optimization (BUD-05), 402 payments via Lightning or Cashu (BUD-07), blob reports (BUD-09), and `blossom:` content-addressed URIs (BUD-10)
- **Long-form Content, Recipes & Pinboards** - Articles (NIP-23) with encrypted drafts (NIP-37), Photos (NIP-68), Stories, Videos (NIP-71), Editorial Recipes (Cook Mode, scaling/US↔Metric units, inline timers, PlatedBy, NIP-A0 Voice Kitchen Tips, Kitchen Soundtracks, NBIP-02 Dinner Party potlucks, and encrypted My Kitchen Grocery/Pantry/Meal Plan), NBIP-01 Pinboards (collaborative boards, nested boards, mixtapes, wishlists, quiet moodboards), Calendar Events (NIP-52), Bible & Quran readers
- **Wiki & Publications** - NIP-54 wiki pages with wikilinks, NKBIP-01 curated publications with AsciiDoc, Citations (NKBIP-03), and Highlights (NIP-84)
- **Custom Emoji Packs** - Discover, install, manage, and search custom emoji packs and recents
- **External Content** - NIP-73 support for books (ISBN), papers (DOI), Bitcoin transactions/addresses
- **P2P Trading** - NIP-69 / Mostro (`mostro-core 0.18.0`) peer-to-peer Bitcoin orders with depth charts, trade monitoring, and market data *(Web, Desktop, and FOSS Android APK)*
- **Marketplace** - NIP-99 / Open Markets storefront with product families & variations, merchant storefronts & directory, Web of Trust ranking & reviews, Event Markets (`30409`/`3841`/`30410` + NIP-52), Geohash "Around Me" & Maps, multi-rail unified wallet checkout (Cashu, NWC, WebLN, QR, NIP-A3), live NIP-17 orders, Seller Studio, and read-only legacy NIP-15 stalls/auctions
- **Code Collaboration** - Git repositories (NIP-34), code snippets (NIP-C0), issues, and pull requests
- **Social Organization & Topics** - Moderated Communities (NIP-72), Unmoderated Topics Threadboard (NIP-7D `kind 11` + NIP-22 `kind 1111`, Catalog view, `>>short_id` quote chains, optional ephemeral NIP-13 PoW posting), Groups (NIP-29), Lists Control Center (NIP-51 + `kind 10013` Private Outbox, NBIP-04 Stealth Encrypted Lists, `30029`/`10026` Subscribable Mute Sets, Quiet Follows), Data Vending Machines (NIP-90), Proof of Work (NIP-13), Local 2-hop WoT & NIP-85 Trusted Assertions
- **Secure Authentication & Privacy** - 6-step `/welcome` onboarding with browser extension (NIP-07), remote signer QR pairing (NIP-46), Android signer (NIP-55), passphrase-encrypted Google Drive key backup (zero-GMS browser PKCE OAuth on FOSS Android APK), multi-account switching, unified BIP-39 funds key, and native Tor / SOCKS5 proxy support
- **Platform Integration** - Shared platform abstractions plus native Android Media3 background audio, Android Auto *(Google Play edition)*, Health Connect (AOSP), NIP-55 signer, storage, clipboard, downloads, OS notifications, and Linux MPRIS
- **Cross-device Sync** - Settings, sidebar, `Fast Pass`, and `+` Create Menu synchronized across devices via unified encrypted Nostr blobs (NIP-78)

## 💰 Cashu Features

- **Multi-mint Ecash Wallet** - Bitcoin ecash with NIP-60 integration for encrypted token storage
- **Lightning Integration** - Deposits (NUT-04) and withdrawals (NUT-05) via Lightning Network, including BOLT12 offers with amountless support and `bitcoin:` URI input (NUT-25)
- **On-Chain BTC** - Deposit to a mint-provided BTC address and withdraw with a fee-tier menu where mints advertise it (NUT-30)
- **Animated QR Tokens** - Tokens share as static or fountain-encoded animated `ur:bytes` QR codes; the camera scanner reassembles multi-frame codes live (NUT-16)
- **P2PK Token Locking** - Send ecash locked to npub recipients (NUT-11)
- **Real-time Updates** - WebSocket subscriptions for instant quote status (NUT-17)
- **Protected Mints** - Full authentication support for private mints (NUT-21/22)
- **Mint List Backup** - Cross-wallet mint list backup as encrypted Nostr events under seed-derived keys (NUT-27)
- **Deterministic Recovery** - Seed derived from Nostr keys survives app reinstall
- **Mint Discovery** - Find trusted mints via community recommendations (NIP-87)
- **Security Features** - Reserved proof protection, URL normalization, keyset ID validation

## 🛠 Technology Stack

### Core Framework
- **[Dioxus 0.7.10](https://dioxuslabs.com/)** - Multi-platform reactive UI framework for Rust (Edition 2024)
- **dioxus-stores** - Fine-grained reactive state management for global stores
- **[Dioxus CLI](https://dioxuslabs.com/learn/0.7/CLI)** - Development server, WASM bundler, and native build tooling

### Platform Targets
| Platform | Package / Target | Backend & Database | Feature Flag | Highlights |
|----------|------------------|--------------------|--------------|------------|
| **Web** (default) | Browser PWA (`wasm32`) | SQLite WASM (`nostr-sqlite`, OPFS SAHPool / IDB VFS) + 6 lazy Web Worker sidecars (Cashu IDB, Scruple, Spark, BCH, Marmot OpenMLS, QR) + 14 coarse `wasm-split` vertical chunks | `web` (+ `full`, `wasm_split` in release) | Full feature set with progressive on-demand vertical WASM loading (~7.7 MiB gzip first-visit payload) and lazy crypto/wallet workers |
| **Android FOSS APK** (GitHub / Zapstore) | `com.nostr.blue.foss` | WebView + `nostrdb` (LMDB) + SQLite + `cdk-redb` | `mobile` | Full feature parity (Cashu + Mostro + direct AI top-ups + payment URIs), **zero Google Play Services**, Media3 & Health Connect (AOSP), browser PKCE Drive backup |
| **Android Play Store AAB** | `com.nostr.blue` | WebView + `nostrdb` (LMDB) + SQLite | `playstore` | Google Play Services + Android Auto + CredentialManager Drive backup; NWC-only & BYOK AI Chat (no Cashu, no Mostro, no crypto URI intents) |
| **Linux Desktop** | AppImage | WebView + `nostrdb` (LMDB) + SQLite + `cdk-redb` | `desktop` | Full feature set + native MoQ Nests audio & MPRIS |

### Nostr Protocol
- **[Nostr Dev Kit](https://nostrdevkit.org/)** (formerly rust-nostr, `0.45.x`) - Comprehensive Nostr implementation
  - `nostr-sdk` - High-level client with relay pool management and interactive NIP-42 AUTH
  - `nostr` - Core protocol types and event handling
  - `nostr-database` - Database abstraction layer
  - `nostr-sqlite` - SQLite WASM persistent storage with NIP-40 expiration filtering (web)
  - `nostr-ndb` - nostrdb/LMDB persistent storage with NIP-09/40/62 policy wrapper (native)
  - `nostr-gossip-sqlite` - Persistent NIP-65 outbox gossip store
  - `nostr-browser-signer` - NIP-07 browser extension integration (web)
  - `nostr-connect` - NIP-46 remote signer protocol (Amber, nsecBunker)
  - `nwc` - NIP-47 Nostr Wallet Connect for remote Lightning wallet integration

### Cashu Protocol
- **[CDK](https://github.com/cashubtc/cdk)** - Cashu Development Kit for ecash wallet functionality
  - `cdk` - Core Cashu wallet implementation with mint/melt operations, quote management, and proof handling (with `auth` feature for NUT-21/22 protected mints)
  - `cdk-common` - Common types, database traits, and utilities for Cashu protocol
  - `cdk-redb` - Pure-Rust Redb wallet database (native platforms: desktop and Android)
  - Custom IndexedDB implementation of `WalletDatabase` trait for browser persistence
  - Atomic keyset counter management prevents "Blinded Message already signed" errors

### Styling & UI
- **[TailwindCSS 4](https://tailwindcss.com/)** - Utility-first CSS framework
- Custom icon components with SVG optimization

### Additional Libraries
- **serde** - Serialization/deserialization
- **chrono** - Date and time handling
- **pulldown-cmark** - Markdown parsing
- **ammonia** - HTML sanitization
- **reqwest** - HTTP client for LNURL and external services (with native SOCKS5/Tor proxy support)
- **tokio** - Async runtime for parallel operations
- **jni** / **ndk-context** - Android JNI bridge (`mobile_platform`)
- **git2** - Native git operations (`code_hosting` on native platforms)

## 📦 Architecture

- `crates/` - 27 workspace library crates (plus 6 standalone lazy Web WASM sidecars `crates/{cashu,scruple,spark,marmot,bch,qr}-wasm` and optional vertical Cargo feature flags bundled under `full` for lean-core or targeted builds):
  - **Core & Foundation**:
    - `crates/protocol/` (`nostrblue-protocol`) - Pure Rust NIP/NKBIP codecs, Attestations & Trusted Lists (`31871–31874`, `11871`, `30392–30395`), NIP-13 PoW, NIP-85, `/nips` registry, 3-format parsing (`Djot`/`AsciiDoc`/`Markdown`), validation, media stripping (zero Dioxus)
    - `crates/platform/` (`nostrblue-platform`) - Cross-platform abstraction layer (storage, secure storage, clipboard, downloads, timers, timezone, web image/QR, spawning, HTTP/SOCKS5 proxy, timestamps, IndexedDB, OS notifications, MPRIS, Android JNI bridge; re-exported as `crate::platform`)
    - `crates/services-api/` (`nostrblue-services-api`) - Stateless external HTTP/API clients (Brainstorm ORE WoT, Streamable HTTP MCP client, NIP-50 query parser & dialect formatter, scripture, podcasts, Wavlake, mempool, geocoding, BTCMap, cloud backup, git import)
    - `crates/icons/` (`nostrblue-icons`) - Shared SVG icon component library
    - `crates/ui/` (`nostrblue-ui`) - Shared overlay & UI primitives (`Modal`, `Sheet`, `ConfirmModal`, `ActionMenu`, `PopoverBackdrop`, `FullScreenLoading`, `Toast`, `use_stale_guard`)
    - `crates/core/` (`nostrblue-core`) - Shared Nostr client, relay pool, NIP-65 outbox/indexers, auth/session, Funding Key core (`onboarding_keys`), reactive stores, payment coordinator types/port, hooks, `RoutePath` URL constructors, and cross-vertical lifecycle/service ports
    - `crates/shared-ui/` (`nostrblue-shared-ui`) - Reusable Nostr UI widgets (`UserAvatar`, `AuthorHeader`, `ResilientImage`, `MarkdownEditor`, `ArticleContent`, `MediaUploader`, `EmojiPicker`, `ComposerBody`, zero-`Route` `ComposerShell`/`ViewerShell`, Shared Reader Kit, `NostrEntityEmbedRegistry`, and cross-vertical UI ports)
  - **Protocol & Engine Crates**:
    - `crates/marmot/` (`nostrblue-marmot`) - NIP-EE / Marmot RFC 9420 MLS group messaging engine (`marmot_media` MIP-04 encrypted-media-v2 lives in `crates/protocol`; Web WASM offloads OpenMLS to lazy `crates/marmot-wasm`)
    - `crates/chess/` (`nostrblue-chess`) - NIP-64 PGN chess logic (`chess` feature)
    - `crates/mostro/` (`nostrblue-mostro`) - Pure 0-Dioxus Mostro P2P exchange protocol types and codecs (`mostro-core 0.18.0`, `mostro` feature)
    - `crates/nests-audio/` (`nostrblue-nests-audio`) - NIP-53 Nests MoQ live audio engine (WebTransport JS interop + desktop `moq-lite`/`cpal`/`opus` + Android foreground JNI, `nests` feature)
    - `crates/cashu-engine/`, `crates/bch/`, `crates/spark/`, `crates/scruple/` - Self-custodial Cashu CDK 0.18, Bitcoin Cash, Spark Lightning, and Scruple dual-layer wallet engines (in-process on native Desktop/FOSS Android; offloaded to standalone lazy Web Worker sidecars `crates/{cashu,bch,spark,scruple}-wasm` on Web WASM; excluded from `playstore`)
  - **Feature Verticals**:
    - `crates/faith/`, `crates/ai-chat/`, `crates/shop/`, `crates/knowledge-base/`, `crates/audio/`, `crates/code/`, `crates/mostro-ui/`, `crates/video-live/`, `crates/social-spaces/`, `crates/events-places/`, `crates/wallets-ui/`, `crates/weather/` - Cleanly isolated vertical UI/store/route crates communicating across boundaries strictly via `crates/core` & `crates/shared-ui` ports (with `crates/mostro-ui` and `crates/wallets-ui` 100% excluded from `playstore`)
- `android/` - Base Android shell (`AndroidManifest.xml`, `MainActivity.kt`, shared AOSP Kotlin/resources) plus isolated flavor overlays under `android/flavors/{mobile,playstore}/`
- `docs/ui-design-system.md` & `docs/guide/` - Tracked UI design system, architecture, payments/wallets, Nostr SDK/relay patterns, Android variants, and testing/CI guides
- `e2e/` & `examples/e2e_relay.rs` - Playwright browser E2E test suite backed by an ephemeral local `MockRelay`
- `scripts/` - Developer, WASM size audit, and release tooling, including Android packaging
- `src/` - Thin root binary crate (`main.rs`, `lifecycle_wiring.rs`, `components/lazy_vertical.rs`, `routes/{route_enum,*_split}.rs`, core social feed/DMs/profile/settings/onboarding/recipes/pinboards/attestations) transparently re-exporting all extracted vertical crates and progressively code-splitting 14 coarse feature verticals on production Web WASM builds (`--wasm-split --features wasm_split`)

## 🚦 Getting Started

### Prerequisites (All Platforms)

- **Rust 1.95+** (install via [rustup](https://rustup.rs/))
- **Node.js 24+** and **npm** (for TailwindCSS, esbuild bundles, and map assets)
- **Dioxus CLI 0.7.x** (development server and bundler)
- **clang** - required even for web builds (dependency crates compile C code for wasm32 via `cc-rs`). Debian/Ubuntu: `sudo apt-get install -y clang`

### Installation

```bash
# Clone the repository
git clone https://github.com/patrickulrich/nostr.blue.git
cd nostr.blue

# Install Rust (if needed)
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh

# Add WASM target (for web builds)
rustup target add wasm32-unknown-unknown

# Install Dioxus CLI (0.7.x required)
cargo install dioxus-cli@0.7

# Install Node dependencies (reproducible install from the lockfile;
# use `npm install` instead if you intentionally want to update dependencies)
npm ci

# Build frontend assets
npm run build:assets
```

### Web Development

```bash
# Build assets and run the Dioxus dev server
npm run dev

# Visit http://localhost:8080
```

The development server includes:
- Hot reload on Rust code changes
- Automatic asset generation for Tailwind CSS, the git worker bundle, the MoQ Nests bundle, and MapLibre/Leaflet map assets
- Source maps for debugging

### Web Production Build

```bash
# Build frontend assets and optimized WASM bundle
npm run build

# Output files in target/dx/nostrblue/release/web/public/
```

Production builds are optimized with:
- Progressive coarse vertical WASM splitting (`--wasm-split --features wasm_split`, deferring 14 vertical chunks + 6 lazy Web Worker sidecars so first-visit Web WASM drops by 60%+ to ~7.7 MiB gzip)
- Link-time optimization (LTO) with `-C link-arg=-O0` (preventing `wasm-ld` `SHF_MERGE` `.rodata` overlap across split module boundaries)
- Size optimization (`opt-level = "z"`) + `wasm-opt -Oz`
- Single codegen unit for minimal binary size
- Panic abort for smaller WASM binaries

### Android Build

#### Prerequisites

- **Android SDK** with platform tools and build tools
- **Android NDK 27** (27.0.12077973 or compatible)
- **aarch64-linux-android** Rust target
- Committed launcher assets under `android/res`

```bash
# Install Android Rust target
rustup target add aarch64-linux-android

# Set environment variables (adjust paths to your setup)
export ANDROID_HOME="$HOME/android-sdk"
export ANDROID_NDK_HOME="$ANDROID_HOME/ndk/27.0.12077973"
```

#### Building Android artifacts (`mobile` FOSS APK vs `playstore` Google Play AAB)

The Android build scripts handle flavor staging (manifest overlays, flavor Gradle dependencies, flavor Kotlin bridges, and package IDs), Rust ARM64 cross-compilation, 16 KB-aligned OpenSSL bundling, ProGuard rules, launcher resources, and Gradle packaging. See [`docs/guide/android-variants.md`](docs/guide/android-variants.md) for the full variant contract.

```bash
# Build the FOSS Android debug APK (com.nostr.blue.foss, zero Play Services)
./scripts/build-android.sh
# Output: ./nostrblue-debug.apk (set ANDROID_BUILD_MODE=release for signed ./nostrblue-release.apk)

# Build the Play Store dry-run debug AAB (com.nostr.blue, Play Services + Android Auto)
ANDROID_BUILD_MODE=debug ./scripts/google-play.sh
# Output: ./nostrblue-android-play-store-debug.aab

# Build the signed Google Play release AAB (requires ANDROID_KEYSTORE_* env vars)
./scripts/google-play.sh
# Output: ./nostrblue-android-play-store-release.aab

# Audit flavor compliance (zero GMS in FOSS APK; zero Cashu/Mostro/crypto schemes in Play AAB)
./scripts/verify-android-variants.sh --source-only --apk nostrblue-debug.apk --aab nostrblue-android-play-store-debug.aab
```

#### Installing on a device

```bash
# Via USB or wireless ADB (side-by-side installable alongside the Play Store edition)
adb install -r nostrblue-debug.apk
```

#### Android-specific features

- **Two Clean Editions** — FOSS APK (`com.nostr.blue.foss`, distributed on GitHub Releases and Zapstore) has zero Google Play Services and full feature parity (Cashu, Mostro, direct AI top-ups, payment URI intents, and system-browser PKCE Google Drive backup); Play Store AAB (`com.nostr.blue`) adds Play Services CredentialManager + Android Auto while staying Google Play policy compliant (NWC-only, BYOK AI Chat).
- **Media3 Background Audio & Android Auto** — Native ExoPlayer/HLS playback with lock-screen, notification, and Bluetooth controls in both editions; Android Auto head-unit browse tree in the Play Store edition.
- **Health Connect Workouts (AOSP)** — Read-only Android 14+ Health Connect workout import for NIP-101e workout posts in both editions.
- **NIP-55 Signer Integration** — Login and sign via Amber or other NIP-55 signer apps using Android's ContentResolver.
- **16 KB Page-Size & ProGuard/R8 Safe** — Repo-vendored 16 KB-aligned OpenSSL libs, `GNU_RELRO` + `zipalign -P 16` verification, and custom JNI keep rules in `android/proguard-rules.pro`.

### Desktop Build (Linux)

```bash
# Install system dependencies (Debian/Ubuntu):
#   pkg-config + libopus-dev - system Opus (avoids CMake >= 4 issues in vendored libopus)
#   cmake + libasound2-dev   - native audio / cpal ALSA backend
#   GTK/WebKit libs          - wry/tao native webview
sudo apt-get install -y pkg-config cmake libopus-dev libasound2-dev libglib2.0-dev libgtk-3-dev libwebkit2gtk-4.1-dev

# Build and run the desktop app
dx serve --platform desktop --no-default-features --features desktop
```

## 🔌 Protocol Support

### Nostr

| NIP | Description | Status |
|-----|-------------|--------|
| [NIP-01](https://github.com/nostr-protocol/nips/blob/master/01.md) | Basic protocol | ✅ |
| [NIP-02](https://github.com/nostr-protocol/nips/blob/master/02.md) | Follow List | ✅ |
| [NIP-03](https://github.com/nostr-protocol/nips/blob/master/03.md) | OpenTimestamps Attestations | ✅ |
| [NIP-04](https://github.com/nostr-protocol/nips/blob/master/04.md) | Encrypted DM (legacy) | ✅ |
| [NIP-05](https://github.com/nostr-protocol/nips/blob/master/05.md) | DNS Identifiers | ✅ |
| [NIP-06](https://github.com/nostr-protocol/nips/blob/master/06.md) | BIP-32 wallet HD key derivation *(Cashu P2PK & Mostro P2P; Nostr identities use CSPRNG `nsec` + NIP-49 `ncryptsec`)* | ✅ |
| [NIP-07](https://github.com/nostr-protocol/nips/blob/master/07.md) | Browser extension signing | ✅ |
| [NIP-09](https://github.com/nostr-protocol/nips/blob/master/09.md) | Event Deletion | ✅ |
| [NIP-10](https://github.com/nostr-protocol/nips/blob/master/10.md) | Text Notes and Threads | ✅ |
| [NIP-11](https://github.com/nostr-protocol/nips/blob/master/11.md) | Relay Information Document | ✅ |
| [NIP-13](https://github.com/nostr-protocol/nips/blob/master/13.md) | Proof of Work | ✅ |
| [NIP-14](https://github.com/nostr-protocol/nips/blob/master/14.md) | Subject tag | ✅ |
| [NIP-15](https://github.com/nostr-protocol/nips/blob/master/15.md) | Nostr Marketplace *(read-only stalls, products & auctions)* | ✅ |
| [NIP-17](https://github.com/nostr-protocol/nips/blob/master/17.md) | Private Direct Messages | ✅ |
| [NIP-18](https://github.com/nostr-protocol/nips/blob/master/18.md) | Reposts | ✅ |
| [NIP-19](https://github.com/nostr-protocol/nips/blob/master/19.md) | bech32 identifiers | ✅ |
| [NIP-21](https://github.com/nostr-protocol/nips/blob/master/21.md) | nostr: URI scheme | ✅ |
| [NIP-22](https://github.com/nostr-protocol/nips/blob/master/22.md) | Comments | ✅ |
| [NIP-23](https://github.com/nostr-protocol/nips/blob/master/23.md) | Long-form Content | ✅ |
| [NIP-24](https://github.com/nostr-protocol/nips/blob/master/24.md) | Extra metadata fields | ✅ |
| [NIP-25](https://github.com/nostr-protocol/nips/blob/master/25.md) | Reactions | ✅ |
| [NIP-27](https://github.com/nostr-protocol/nips/blob/master/27.md) | Text Note References | ✅ |
| [NIP-28](https://github.com/nostr-protocol/nips/blob/master/28.md) | Public Chat | ✅ |
| [NIP-29](https://github.com/nostr-protocol/nips/blob/master/29.md) | Relay-based Groups | ✅ |
| [NIP-30](https://github.com/nostr-protocol/nips/blob/master/30.md) | Custom Emoji | ✅ |
| [NIP-31](https://github.com/nostr-protocol/nips/blob/master/31.md) | Dealing with Unknown Events (`alt` tag) | ✅ |
| [NIP-32](https://github.com/nostr-protocol/nips/blob/master/32.md) | Labeling | ✅ |
| [NIP-34](https://github.com/nostr-protocol/nips/blob/master/34.md) | Git stuff | ✅ |
| [NIP-35](https://github.com/nostr-protocol/nips/blob/master/35.md) | Torrents | ❌ |
| [NIP-36](https://github.com/nostr-protocol/nips/blob/master/36.md) | Sensitive Content | ✅ |
| [NIP-37](https://github.com/nostr-protocol/nips/blob/master/37.md) | Draft Events | ✅ |
| [NIP-38](https://github.com/nostr-protocol/nips/blob/master/38.md) | User Statuses | ✅ |
| [NIP-39](https://github.com/nostr-protocol/nips/blob/master/39.md) | External Identities | ✅ |
| [NIP-40](https://github.com/nostr-protocol/nips/blob/master/40.md) | Expiration Timestamp | ✅ |
| [NIP-41](https://github.com/vitorpamplona/nips/blob/09da0dd779db90f41a557f199cc483be6f4916c5/41.md) | Editable Short Notes | ✅ |
| [NIP-42](https://github.com/nostr-protocol/nips/blob/master/42.md) | Client Auth to Relays | ✅ |
| [NIP-43](https://github.com/nostr-protocol/nips/blob/master/43.md) | Relay Access Metadata | ❌ |
| [NIP-44](https://github.com/nostr-protocol/nips/blob/master/44.md) | Encrypted Payloads | ✅ |
| [NIP-45](https://github.com/nostr-protocol/nips/blob/master/45.md) | Counting results | ✅ |
| [NIP-46](https://github.com/nostr-protocol/nips/blob/master/46.md) | Remote Signing | ✅ |
| [NIP-47](https://github.com/nostr-protocol/nips/blob/master/47.md) | Wallet Connect | ✅ |
| [NIP-48](https://github.com/nostr-protocol/nips/blob/master/48.md) | Proxy Tags | ✅ |
| [NIP-49](https://github.com/nostr-protocol/nips/blob/master/49.md) | Private Key Encryption | ✅ |
| [NIP-50](https://github.com/nostr-protocol/nips/blob/master/50.md) | Search Capability | ✅ |
| [NIP-51](https://github.com/nostr-protocol/nips/blob/master/51.md) | Lists | ✅ |
| [NIP-52](https://github.com/nostr-protocol/nips/blob/master/52.md) | Calendar Events | ✅ |
| [NIP-53](https://github.com/nostr-protocol/nips/blob/master/53.md) | Live Activities | ✅ |
| [NIP-54](https://github.com/nostr-protocol/nips/blob/master/54.md) | Wiki | ✅ |
| [NIP-55](https://github.com/nostr-protocol/nips/blob/master/55.md) | Android Signer Application | ✅ |
| [NIP-56](https://github.com/nostr-protocol/nips/blob/master/56.md) | Reporting | ✅ |
| [NIP-57](https://github.com/nostr-protocol/nips/blob/master/57.md) | Lightning Zaps | ✅ |
| [NIP-58](https://github.com/nostr-protocol/nips/blob/master/58.md) | Badges | ✅ |
| [NIP-59](https://github.com/nostr-protocol/nips/blob/master/59.md) | Gift Wrap | ✅ |
| [NIP-5A](https://github.com/nostr-protocol/nips/blob/master/5A.md) | Static Websites (nsites) | ✅ |
| [NIP-60](https://github.com/nostr-protocol/nips/blob/master/60.md) | Cashu Wallet | ✅ |
| [NIP-61](https://github.com/nostr-protocol/nips/blob/master/61.md) | Nutzaps | ✅ |
| [NIP-62](https://github.com/nostr-protocol/nips/blob/master/62.md) | Request to Vanish | ✅ |
| [NIP-64](https://github.com/nostr-protocol/nips/blob/master/64.md) | Chess (PGN) | ✅ |
| [NIP-65](https://github.com/nostr-protocol/nips/blob/master/65.md) | Relay List Metadata | ✅ |
| [NIP-66](https://github.com/nostr-protocol/nips/blob/master/66.md) | Relay Discovery | ✅ |
| [NIP-68](https://github.com/nostr-protocol/nips/blob/master/68.md) | Picture-first feeds | ✅ |
| [NIP-69](https://github.com/nostr-protocol/nips/blob/master/69.md) | P2P Order events | ✅ |
| [NIP-70](https://github.com/nostr-protocol/nips/blob/master/70.md) | Protected Events | ✅ |
| [NIP-71](https://github.com/nostr-protocol/nips/blob/master/71.md) | Video Events | ✅ |
| [NIP-72](https://github.com/nostr-protocol/nips/blob/master/72.md) | Moderated Communities | ✅ |
| [NIP-73](https://github.com/nostr-protocol/nips/blob/master/73.md) | External Content IDs | ✅ |
| [NIP-75](https://github.com/nostr-protocol/nips/blob/master/75.md) | Zap Goals | ✅ |
| [NIP-77](https://github.com/nostr-protocol/nips/blob/master/77.md) | Negentropy Syncing | ✅ |
| [NIP-78](https://github.com/nostr-protocol/nips/blob/master/78.md) | App-specific data | ✅ |
| [NIP-7D](https://github.com/nostr-protocol/nips/blob/master/7D.md) | Threads | ✅ |
| [NIP-82](https://github.com/nostr-protocol/nips/blob/master/82.md) | Software Application Releases | ✅ |
| [NIP-84](https://github.com/nostr-protocol/nips/blob/master/84.md) | Highlights | ✅ |
| [NIP-85](https://github.com/nostr-protocol/nips/blob/master/85.md) | Trusted Assertions | ✅ |
| [NIP-86](https://github.com/nostr-protocol/nips/blob/master/86.md) | Relay Management API | ❌ |
| [NIP-87](https://github.com/nostr-protocol/nips/blob/master/87.md) | Mint Discoverability | ✅ |
| [NIP-88](https://github.com/nostr-protocol/nips/blob/master/88.md) | Polls | ✅ |
| [NIP-89](https://github.com/nostr-protocol/nips/blob/master/89.md) | App Handlers | ✅ |
| [NIP-90](https://github.com/nostr-protocol/nips/blob/master/90.md) | Data Vending Machines | ✅ |
| [NIP-92](https://github.com/nostr-protocol/nips/blob/master/92.md) | Media Attachments | ✅ |
| [NIP-94](https://github.com/nostr-protocol/nips/blob/master/94.md) | File Metadata | ✅ |
| [NIP-96](https://github.com/nostr-protocol/nips/blob/master/96.md) | HTTP File Storage | ✅ |
| [NIP-98](https://github.com/nostr-protocol/nips/blob/master/98.md) | HTTP Auth | ✅ |
| [NIP-99](https://github.com/nostr-protocol/nips/blob/master/99.md) | Classified Listings | ✅ |
| [NIP-101e](https://nostr.blue/nips/nip-101e) | Fitness Workouts | ✅ |
| [NIP-A0](https://github.com/nostr-protocol/nips/blob/master/A0.md) | Voice Messages | ✅ |
| [NIP-A3](https://github.com/nostr-protocol/nips/blob/master/A3.md) | Payment Targets (payto) | ✅ |
| [NIP-B0](https://github.com/nostr-protocol/nips/blob/master/B0.md) | Web Bookmarks | ✅ |
| [NIP-B7](https://github.com/nostr-protocol/nips/blob/master/B7.md) | Blossom | ✅ |
| [NIP-BE](https://github.com/nostr-protocol/nips/blob/master/BE.md) | BLE Communications | ❌ |
| [NIP-C0](https://github.com/nostr-protocol/nips/blob/master/C0.md) | Code Snippets | ✅ |
| [NIP-C7](https://github.com/nostr-protocol/nips/blob/master/C7.md) | Chats | ❌ |
| [NIP-EE](https://github.com/nostr-protocol/nips/blob/master/EE.md) | E2EE MLS Protocol | ✅ |
| [NIP-F4](https://github.com/nostr-protocol/nips/blob/master/F4.md) | Podcasts | ✅ |
| [NIP-OA](https://nostr.blue/nips/nip-oa) | Owner-to-Agent Delegation | ✅ |
| [DIP-03](https://nostr.blue/nips/dip-03) | Private Zaps | ✅ |

See the in-app `/nips` browser (`crates/protocol/src/nips_registry/registry.rs`) for the live 153-spec canonical registry, `nostr.blue` implementation notes, and legacy-compatibility indicators.

### NBIP (Nostr Blue Improvement Possibilities)

Open Nostr extensions authored by `nostr.blue` where no official NIP home exists yet (bundled locally in `assets/docs/nips/nbip_*.md` and discoverable at `/nips`):

| NBIP | Description | Kinds | Status |
|------|-------------|-------|--------|
| [NBIP-01](https://nostr.blue/nips/nbip-01) | Pinboards (visual curation, Cookbooks, Trip Boards & Moodboards) | 30067, 39067 | ✅ |
| [NBIP-02](https://nostr.blue/nips/nbip-02) | NIP-52 Calendar Extensions (availability, booking, Dinner Party potlucks & encrypted group calendars) | 31926, 31927, 31922–31925 | ✅ |
| [NBIP-03](https://nostr.blue/nips/nbip-03) | Unified Encrypted Client Preferences (NIP-78 schema) | 30078 | ✅ |
| [NBIP-04](https://nostr.blue/nips/nbip-04) | Stealth Private Lists, Encrypted Companion Blobs & Private Outbox | 10013, 30078, 30029, 10026 | ✅ |

### Community & Open Market Specifications

External community protocols supported in `nostr.blue` (each archived locally under `assets/docs/nips/` for long-term offline resilience):

| Spec | Description | Kinds | Status |
|------|-------------|-------|--------|
| [Open Markets (NIP-99)](https://nostr.blue/nips/market-spec) | Marketplace listings, collections, shipping, NIP-17 commerce & Event Markets | 30402, 30405, 30406, 30409, 3841, 30410, 31555, 16, 17 | ✅ |
| [NIPs on Nostr](https://nostr.blue/nips/naddr1qvzqqqrcvypzqprpljlvcnpnw3pejvkkhrc3y6wvmd7vjuad0fg2ud3dky66gaxaqqxku6tswvkk7m3ddehhxarjqk4nmy) | Community-authored protocol specifications | 30817 | ✅ |
| [Attestations & Trusted Lists](https://nostr.blue/nips/naddr1qvzqqqrcvypzp384u7n44r8rdq74988lqcmggww998jjg0rtzfd6dpufrxy9djk8qyfhwumn8ghj7un9d3shjtnyv9ujuct89uqqcct5w3jhxarpw35k7mnnaawl4h) | Verifiable attestations, proficiency declarations & distributed trusted lists | 31871–31874, 11871, 30392–30395 | ✅ |
| [Music Tracks](https://nostr.blue/nips/naddr1qqxx6atnd93j6arjv93kkuczyqduwzspfzelx9k6x0lrez0j8cl8rtz0lxvqylk8z2ustnfy76jpzqcyqqq8scgyxv0z4) | Nostr-native music tracks | 36787 | ✅ |
| [Music Playlists](https://nostr.blue/nips/naddr1qqsx6atnd93j6urvv9ukc6tnw3ej6amfw35z6urr95erqtt8w45kguczyrmey2s2mvl6fhd9am92vtm00mnpt8ml2hsgqdngd35wpquzcdrcsqcyqqq8scg50w9jj) | Curated Nostr music playlists | 34139 | ✅ |
| [Ephemeral Stories & Close Friends](https://nostr.blue/nips/community-stories) | 24h stories, opt-in NIP-59 view receipts & encrypted Close Friends stories | 20, 22, 1417, 30000 | ✅ |
| [Internet Radio](https://nostr.blue/nips/community-radio) | Decentralized radio stations, health, now-playing & signal charts | 31237–31240 | ✅ |
| [Recipes](https://nostr.blue/nips/community-recipes) | Markdown culinary recipes, Cookbooks, PlatedBy, Bites & Kitchen Soundtracks | 30023 | ✅ |
| [Entity Star Ratings](https://nostr.blue/nips/community-entity-ratings) | Structured 1–5 star ratings across recipes, places, products & books | 34259 | ✅ |
| [GeoJSON Places & Reviews](https://nostr.blue/nips/community-places) | Decentralized GeoJSON places, OSM/BTCMap linkage, reviews & check-ins | 37515, 38381, 31555 | ✅ |

### Blossom

| BUD | Description | Status |
|-----|-------------|--------|
| [BUD-01](https://github.com/hzrd149/blossom/blob/master/buds/01.md) | Server requirements | ✅ |
| [BUD-02](https://github.com/hzrd149/blossom/blob/master/buds/02.md) | Blob upload | ✅ |
| [BUD-03](https://github.com/hzrd149/blossom/blob/master/buds/03.md) | User Server List | ✅ |
| [BUD-04](https://github.com/hzrd149/blossom/blob/master/buds/04.md) | Mirroring blobs | ✅ |
| [BUD-05](https://github.com/hzrd149/blossom/blob/master/buds/05.md) | Media optimization | ✅ |
| [BUD-06](https://github.com/hzrd149/blossom/blob/master/buds/06.md) | Upload requirements | ✅ |
| [BUD-07](https://github.com/hzrd149/blossom/blob/master/buds/07.md) | Payment required | ✅ |
| [BUD-08](https://github.com/hzrd149/blossom/blob/master/buds/08.md) | File Metadata Tags | ✅ |
| [BUD-09](https://github.com/hzrd149/blossom/blob/master/buds/09.md) | Blob Report | ✅ |
| [BUD-10](https://github.com/hzrd149/blossom/blob/master/buds/10.md) | Blossom URI Schema | ✅ |
| [BUD-11](https://github.com/hzrd149/blossom/blob/master/buds/11.md) | Nostr Authorization | ✅ |
| [BUD-12](https://github.com/hzrd149/blossom/blob/master/buds/12.md) | Blob management | ✅ |

### Cashu

The wallet is built on [CDK (Cashu Development Kit)](https://github.com/cashubtc/cdk) with a custom IndexedDB storage backend for browser persistence.

| NUT | Description | Status |
|-----|-------------|--------|
| [NUT-00](https://github.com/cashubtc/nuts/blob/main/00.md) | Notation and Encoding | ✅ |
| [NUT-01](https://github.com/cashubtc/nuts/blob/main/01.md) | Mint public keys | ✅ |
| [NUT-02](https://github.com/cashubtc/nuts/blob/main/02.md) | Keysets and fees | ✅ |
| [NUT-03](https://github.com/cashubtc/nuts/blob/main/03.md) | Swapping tokens | ✅ |
| [NUT-04](https://github.com/cashubtc/nuts/blob/main/04.md) | Minting tokens | ✅ |
| [NUT-05](https://github.com/cashubtc/nuts/blob/main/05.md) | Melting tokens | ✅ |
| [NUT-06](https://github.com/cashubtc/nuts/blob/main/06.md) | Mint info | ✅ |
| [NUT-07](https://github.com/cashubtc/nuts/blob/main/07.md) | Token state check | ✅ |
| [NUT-08](https://github.com/cashubtc/nuts/blob/main/08.md) | Overpaid fees | ✅ |
| [NUT-09](https://github.com/cashubtc/nuts/blob/main/09.md) | Signature restore | ✅ |
| [NUT-10](https://github.com/cashubtc/nuts/blob/main/10.md) | Spending conditions | ✅ |
| [NUT-11](https://github.com/cashubtc/nuts/blob/main/11.md) | P2PK | ✅ |
| [NUT-12](https://github.com/cashubtc/nuts/blob/main/12.md) | DLEQ proofs | ✅ |
| [NUT-13](https://github.com/cashubtc/nuts/blob/main/13.md) | Deterministic secrets | ✅ |
| [NUT-14](https://github.com/cashubtc/nuts/blob/main/14.md) | HTLCs | ✅ |
| [NUT-15](https://github.com/cashubtc/nuts/blob/main/15.md) | Multi-path payments | ✅ |
| [NUT-16](https://github.com/cashubtc/nuts/blob/main/16.md) | Animated QR codes | ✅ |
| [NUT-17](https://github.com/cashubtc/nuts/blob/main/17.md) | WebSocket subscriptions | ✅ |
| [NUT-18](https://github.com/cashubtc/nuts/blob/main/18.md) | Payment requests | ✅ |
| [NUT-19](https://github.com/cashubtc/nuts/blob/main/19.md) | Cached responses | ✅ |
| [NUT-20](https://github.com/cashubtc/nuts/blob/main/20.md) | Signature on mint quote | ✅* |
| [NUT-21](https://github.com/cashubtc/nuts/blob/main/21.md) | Clear authentication | ✅ |
| [NUT-22](https://github.com/cashubtc/nuts/blob/main/22.md) | Blind authentication | ✅ |
| [NUT-23](https://github.com/cashubtc/nuts/blob/main/23.md) | Payment Method: BOLT11 | ✅ |
| [NUT-24](https://github.com/cashubtc/nuts/blob/main/24.md) | HTTP 402 Payment Required | ✅ |
| [NUT-25](https://github.com/cashubtc/nuts/blob/main/25.md) | Payment Method: BOLT12 | ✅* |
| [NUT-26](https://github.com/cashubtc/nuts/blob/main/26.md) | Payment Request Bech32m Encoding | ✅ |
| [NUT-27](https://github.com/cashubtc/nuts/blob/main/27.md) | Nostr Mint Backup | ✅ |
| [NUT-28](https://github.com/cashubtc/nuts/blob/main/28.md) | Pay-to-Blinded-Key (P2BK) | ✅ |
| [NUT-29](https://github.com/cashubtc/nuts/blob/main/29.md) | Batched Minting | ✅ |
| [NUT-30](https://github.com/cashubtc/nuts/blob/main/30.md) | Payment Method: Onchain | ✅* |

\* NUT-20 support is detected and surfaced in the mint details UI; cdk 0.18 manages deterministic NUT-20 quote-locking keys internally (including key recovery via `fetch_mint_quote_with_key_search`), while response-level signature verification remains mint-side. NUT-25/30 are mint-gated: the flows activate only when a mint advertises the method.

### NKBIP (Nostr Knowledge Base Implementation Possibilities)

An 8-spec Nostr-native proposal series (`nkbip-01`..`nkbip-08`) maintained on Nostr by Silberengel for curated publications, citations, directories, embeddings, MIME metadata, and book wikilinks (see [`docs/guide/nkbips.md`](docs/guide/nkbips.md) for verified `naddr` references and archival copies of reference-only specs `NKBIP-05` & `NKBIP-07`). `nostr.blue` implements the following six specs:

| NKBIP | Description | Kinds / Tags | Status |
|-------|-------------|--------------|--------|
| [NKBIP-01](https://nostr.blue/nips/nkbip-01) | Curated Publications | 30040, 30041 | ✅ |
| [NKBIP-02](https://nostr.blue/nips/nkbip-02) | Vector Embeddings | 1987 | ✅ |
| [NKBIP-03](https://nostr.blue/nips/nkbip-03) | Citations | 30, 31, 32, 33 | ✅ |
| [NKBIP-04](https://nostr.blue/nips/nkbip-04) | Directories (Public & Private) | 30045 | ✅ |
| [NKBIP-06](https://nostr.blue/nips/nkbip-06) | Nostr MIME Types | `m`, `M` tags | ✅ |
| [NKBIP-08](https://nostr.blue/nips/nkbip-08) | Book Wikilinks | `book::` macro | ✅ |

**Knowledge Base Features:**
- **Publications (NKBIP-01)**: Nested curated publications (`kind 30040` indexes + `kind 30041`/mixed leaves) with 4th-element version pinning, chapter-by-chapter & continuous scroll reading flows, offline `.adoc`/`.md` export, and Djot/AsciiDoc/Markdown rendering
- **Wiki (NIP-54)**: Direct-to-best `/wiki/:slug` resolution with version switcher drawer, Djot-first + AsciiDoc composer, `[[wikilink]]` syntax, cross-kind `#w` backlinks, `kind 30819` redirects, and `kind 818` merge requests
- **Embeddings (NKBIP-02)**: Parses `kind 1987` vector embeddings for cosine-similarity "Related via Embeddings" discovery on publications
- **Citations (NKBIP-03)**: Regular-event citations (`nevent1…`) across internal Nostr (Kind 30), web (Kind 31), hardcopy (Kind 32), and AI prompt (Kind 33) types plus inline `[[citation::…]]` markup
- **Directories & Bookshelf (NKBIP-04)**: UNIX-style nested `kind 30045` directories with NIP-44 encrypted private items powering the Publications Bookshelf (`my-book-collection`) and `/<naddr>` browsing
- **Book References (NKBIP-08)**: `book::` macro syntax for deep-linking publication sections (e.g., `book::bible:genesis 2:4-9 | kjv`) across both `30040` books and `30041` sections

## 🤝 Contributing

Contributions are welcome! Please follow these guidelines:

### Development Guidelines

- Read [`AGENTS.md`](AGENTS.md), [`docs/ui-design-system.md`](docs/ui-design-system.md), and [`docs/guide/`](docs/guide/) before making changes
- Follow Rust conventions and keep `cargo clippy -- -D warnings` clean across all targets
- Use `crates/ui` primitives (`Modal`, `Sheet`, `PopoverBackdrop`) and `use_stale_guard()`
- Keep components focused and test across desktop, tablet, and mobile viewports

### Verification

Run the unified pre-commit gate before submitting PRs (see [`docs/guide/testing-and-ci.md`](docs/guide/testing-and-ci.md) for conditional E2E, WASM size, and Android gates):

```bash
# Fast iteration check
./scripts/precommit.sh --fast

# Full Tier 1 pre-commit gate (matches CI across wasm32, lean-core, desktop, mobile, and playstore)
./scripts/precommit.sh --full
```

### Pull Request Process

1. Fork the repository and branch off the active integration branch (`up/<version>` or `main`)
2. Make focused changes and run `./scripts/precommit.sh --full`
3. Open a Pull Request targeting `up/<version>` (or `main` for hotfixes) — CI automatically checks `up/*`, `release/*`, and `main` PRs

## 📄 License

MIT License - See [LICENSE](LICENSE) file for details

## 🙏 Acknowledgments

- **[Nostr Dev Kit](https://nostrdevkit.org/)** (formerly rust-nostr) - Comprehensive Nostr SDK by [@yukibtc](https://github.com/yukibtc)
- **[CDK (Cashu Development Kit)](https://github.com/cashubtc/cdk)** - Production-grade Cashu ecash wallet implementation
- **[Dioxus](https://dioxuslabs.com/)** - Modern Rust web framework with excellent reactive state management
- **[Nostr Protocol](https://nostr.com)** - Decentralized communication protocol
- **The Nostr Community** - For building the decentralized social web

## 🔗 Links

- **Website**: [https://nostr.blue](https://nostr.blue)
- **Repository**: [https://github.com/patrickulrich/nostr.blue](https://github.com/patrickulrich/nostr.blue)
- **Nostr Protocol**: [https://nostr.com](https://nostr.com)
- **Nostr Dev Kit**: [https://nostrdevkit.org](https://nostrdevkit.org)

## 🔒 Security

Please report vulnerabilities privately via [GitHub security advisories](https://github.com/patrickulrich/nostr.blue/security/advisories/new) — see [SECURITY.md](.github/SECURITY.md) for scope and disclosure policy. Do not open public issues for security reports.

## 📞 Support

- Open an [issue](https://github.com/patrickulrich/nostr.blue/issues) for bug reports
- Find the developer on Nostr: `npub1patrlck0muvqevgytp4etpen0xsvrlw0hscp4qxgy40n852lqwwsz79h9a`

---

**Built with ⚡ Rust + Dioxus + Nostr Dev Kit + CDK**
