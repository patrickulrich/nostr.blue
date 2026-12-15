# nostr.blue Agent Guidelines

## Git

**Use `git add -A`** before committing (not `git commit -a` which misses new files).

## Build & CI

### Pre-commit Checks

Run these before committing (all must pass):

```bash
# Dioxus
dx check --platform web

# Web (WASM) - default feature (with `full` verticals) & lean-core gate
cargo check --target wasm32-unknown-unknown
cargo clippy --target wasm32-unknown-unknown -- -D warnings
cargo check --no-default-features --features web

# Desktop
cargo check --no-default-features --features desktop
cargo clippy --no-default-features --features desktop --all-targets -- -D warnings

# Mobile
cargo check --no-default-features --features mobile
cargo clippy --no-default-features --features mobile -- -D warnings
cargo check --no-default-features --features playstore
cargo clippy --no-default-features --features playstore -- -D warnings

# Tests (~2,080+ #[test] fns across root + workspace crates —
# count with: grep -rc '#\[test\]' src crates | awk -F: '{s+=$2} END {print s}')
cargo test --workspace
cargo test --no-default-features --features desktop
cargo test --no-default-features --features web

# Fast per-crate test shortcuts while iterating on lower layers:
cargo test -p nostrblue-protocol --all-features
cargo test -p nostrblue-platform
cargo test -p nostrblue-services-api
cargo test -p nostrblue-marmot
cargo test -p nostrblue-weather
```

**Validation priority order:** a task is not finished until the code type-checks and builds. Treat the order as: `dx check --platform web` / `cargo check` (compile) → `cargo clippy -D warnings` (lint) → `cargo test` (correctness). A failure at any level blocks the next. Code that compiles but fails clippy is not done.

### Local Dev

```bash
npm install                   # Install TailwindCSS 4 + esbuild
npm run dev                   # Build assets + dx serve (hot reload)
npm run build                 # Production build (assets + dx build --release)
```

### npm Build Pipeline

`npm run build:assets` runs two steps:
1. **TailwindCSS 4**: `tailwindcss -i tailwind.css -o public/tailwind.css --minify`
2. **esbuild**: Bundles `src/js/git-worker.js` → `public/git-worker.js` (ESM, es2020, minified)

### Desktop Build Dependencies

Desktop builds require `cmake` (for vendored libopus), `libasound2-dev` (for cpal ALSA backend), and GTK/WebKit dev libraries (for the wry/tao webview):

```bash
sudo apt-get install -y cmake libasound2-dev libglib2.0-dev libgtk-3-dev libwebkit2gtk-4.1-dev
```

### CI/CD

- **CI** (`ci.yml`): Runs on PRs to `main` and `up/*`. Six jobs: `check` (WASM check+clippy + lean-core `--no-default-features --features web` gate), `wasm-conformance` (headless browser IndexedDB conformance), `native-checks` (desktop/mobile/playstore clippy + workspace tests), `android-build` (Android APK), `web-e2e` (Playwright browser E2E backed by ephemeral local `MockRelay`), and `wasm-size` (WASM bundle size budget gate).
- **Deploy** (`deploy.yml`): Runs on push to `main`. Builds web (GitHub Pages), Linux AppImage, signed Android APK + AAB. Creates GitHub Release with all artifacts + changelog from `public/docs/changelogs/{version}.md`.
- Version is read from `Cargo.toml` (currently `0.8.24`).

## Engineering Principles

### Verify, Don't Guess

Don't assert a diagnosis you haven't reproduced. This repo gives you cheap verification tools — `cargo test` (~2,080 inline tests), `dx check --platform web`, and `dx serve` for live reload. If a claim is checkable in under a minute, check it before stating it: reproduce the failure first, then explain it. Read the actual SDK source under `/home/patrick/nostr` and Dioxus under `/home/patrick/dioxus` rather than assuming an API's behavior — relay flag semantics and connection lifecycle in particular are easy to get wrong from memory.

### Dependency Licensing

**MANDATORY whenever you introduce a new crate** to `Cargo.toml`. This project ships under **MIT**. Determine the dependency's license from its actual `LICENSE`/`COPYING` file or crates.io — **not from memory** — then classify:

- **Permissive** (MIT, Apache-2.0, BSD, ISC, MPL-2.0, zlib) → OK, proceed.
- **LGPL, or GPL/EPL with a linking/Classpath exception** → WARN. Acceptable to link, but call it out in your summary. Confirm the exception actually exists in the license text.
- **Stricter than LGPL** — GPL/AGPL without a linking exception, SSPL, proprietary → STRONGLY WARN and STOP. Surface it prominently and require an explicit maintainer call-out. Prefer a permissive alternative.

### Repository Naming Rule

No third-party client names anywhere in the repository — not in code, comments, identifiers, commit messages, README, this file, or shipped docs (`public/docs`). Describe a rule by its standard or by the idea behind it ("the NIP-18 quote rule", "a per-relay loading cursor"), never by the client that inspired it. Protocol wire values are not names and stay as they are (`mialuna.story` is a label value, not a reference), and standards sources may be cited. Check with `git grep -niE "amethyst|mia ?luna|gc-alexandria" -- src crates AGENTS.md README.md public/docs | grep -vi 'mialuna\.story'`, which must print nothing.

## Project Overview

**nostr.blue** is a comprehensive Nostr social client built with Rust + Dioxus, compiled to WebAssembly for browsers, Android via WebView, and Linux Desktop. It is a full-featured social platform with **230+ routes**, **439+ component files** (plus extracted icon/UI/weather crates), and **10 workspace library crates**.

**Stack**: Rust Edition 2024, Dioxus 0.7.10 (reactive UI), dioxus-stores 0.7.10 (fine-grained global stores), rust-nostr SDK 0.45.4 / nostr 0.45.5, `nostr-sqlite` (web SQLite WASM) / `nostr-ndb` (native LMDB with `PolicyNdb`), CDK 0.18.8 (Cashu ecash; `cdk-redb` on native, IndexedDB on web), `mostro-core 0.17.5`, TailwindCSS 4

**Platforms**: Web (WASM), Android (WebView), Linux Desktop (AppImage)

**Key Dependencies**: `nostr-sdk`, `nostr-database`, `nostr-blossom`, `cdk`, `mostro-core`, `bitcoin`, `lightning-invoice`, `pulldown-cmark`, `ammonia`, `quick-xml`, `reqwest`, `tokio`, `image`, `rschess`, `geohash`, `zeroize`, `dioxus-primitives`

### Feature Areas

| Feature | Route Prefix | Key Paths |
|---------|-------------|-----------|
| Home Feed / Welcome | `/`, `/welcome` | `routes/home/`, `routes/welcome.rs`, `components/note_card.rs` |
| Explore / Search / Trending | `/explore`, `/search`, `/trending` | `services/search/`, `crates/services-api/src/{brainstorm.rs,query_parser.rs}` |
| Notifications | `/notifications` | `routes/notifications/`, `stores/ui/notifications.rs` |
| DMs & MLS Groups (NIP-17 / NIP-EE) | `/dms` | `stores/social/dms/`, `stores/social/marmot_store.rs`, `crates/marmot/` |
| Channels | `/chats` | `stores/social/channel_store.rs` |
| Communities (NIP-72) | `/communities` | `stores/social/community_store/` |
| Groups (NIP-29) | `/groups` | `stores/social/group_store/`, `components/groups/` |
| Topics (Reddit-like) | `/topics` | `stores/social/topic_store/`, `components/topic/` |
| Notes | `/note/:id`, `/notes/new` | `components/note_card.rs`, `components/note_composer.rs`, `components/viewers/note_viewer/` |
| Articles (NIP-23) | `/articles` | `routes/articles/`, `components/article_card.rs` |
| Publications | `/publications` | `routes/articles/`, `stores/content/publication_store.rs` |
| Videos / Live Streams | `/videos` | `routes/video/`, `components/video_card.rs`, `components/live/` |
| Music | `/music` | `routes/music/`, `components/music/`, `stores/audio/`, `services/wavlake.rs` |
| Podcasts (`podcasts`) | `/podcast` | `routes/podcast/`, `components/podcast/`, `services/podcasts/` |
| Radio | `/radio` | `routes/radio/`, `components/music/radio_card.rs` |
| Nests (NIP-53, `nests`) | `/nests` | `routes/nests/`, `components/nests/`, `crates/nests-audio/` |
| Code Hosting (NIP-34, `code_hosting`) | `/code` | `routes/code/` (40 routes), `components/code/` (30 files), `services/git_hosting/` (17 files) |
| Marketplace (NIP-99, `marketplace`) | `/marketplace` | `routes/shop/`, `components/shop/`, `stores/shop_store/` (incl. Brainstorm Trusted Sellers) |
| P2P Exchange (`mostro`) | `/mostro` | `routes/mostro/`, `components/mostro/`, `stores/mostro/`, `crates/mostro/` |
| Wiki (NIP-54) | `/wiki` | `routes/wiki/`, `components/wiki/`, `stores/content/wiki_store.rs` |
| Recipes | `/recipes` | `routes/recipes/`, `components/recipe/` |
| Pinboards | `/pinboards` | `routes/pin/`, `components/board/` |
| Events / Calendar (NIP-52) | `/events`, `/calendar` | `routes/events/`, `components/calendar/`, `stores/calendar_store/` |
| Photos | `/photos` | `routes/photos/`, `components/photo_card.rs` |
| Stories | `/photos` (rail), `/story/new` | `components/stories/`, `stores/stories_store/`, `utils/stories.rs` |
| Voice Messages | `/voicemessages` | `routes/voice/`, `components/voice/` |
| Polls (NIP-88) | `/polls` | `routes/polls/`, `components/poll/` |
| Games / Chess (`chess`) | `/games` | `routes/games/`, `components/chess/`, `stores/chess/`, `crates/chess/` |
| Bible & Quran (`scripture`) | `/bible`, `/quran` | `routes/bible/`, `routes/quran/`, `stores/{bible_store,quran_store}.rs` |
| Weather (`weather`) | `/weather` | `crates/weather/` (routes, components, stores, OpenMeteo/NWS/RainViewer) |
| Places (`places`) | `/places` | `routes/places/`, `components/places/`, `stores/places_store.rs`, `services/places.rs` |
| AI Chat & MCP (`ai_chat`) | `/ai-chat` | `routes/ai_chat/`, `services/ai_chat.rs`, `services/ai_tools.rs`, `crates/services-api/src/mcp_client.rs` |
| Attestations & Trusted Lists | `/attestations` | `routes/attestations.rs`, `components/attestations/`, `components/viewers/attestation_viewer.rs`, `stores/social/attestation_store.rs`, `crates/protocol/src/attestations.rs` |
| Badges (NIP-58) | `/badges` | `routes/badges/`, `components/badge_detail_modal.rs` |
| Emoji Packs | `/packs` | `routes/packs/`, `stores/social/packs_store.rs` |
| Citations | `/citations` | `routes/citations.rs`, `stores/content/citation_store.rs` |
| Highlights (NIP-84) | `/highlights` | `routes/highlights.rs`, `components/highlight/` |
| Cashu Wallet (`cashu`) | `/cashuwallet` | `routes/cashu_wallet.rs`, `components/cashu/`, `stores/cashu/` (37 files) |
| Blossom Media | `/blossom` | `routes/blossom/`, `stores/media/blossom_store.rs` |
| Zap Goals (NIP-75) | `/zapgoals` | `routes/zapgoals.rs`, `stores/content/zap_goals_store.rs` |
| Web Bookmarks | `/webbookmarks` | `routes/webbookmarks.rs`, `stores/webbookmarks.rs` |
| Profile | `/profile/:pubkey` | `components/viewers/profile_viewer.rs`, `components/viewers/profile/` |
| Settings | `/settings` | `routes/settings/` |
| NIPs Browser | `/nips` | `routes/nips/`, `crates/protocol/src/nips_registry/` |
| Static Sites (NIP-5A) | (internal) | `services/pages.rs` |

## Architecture

```
crates/                   # 10 workspace library crates (lower layers & isolated verticals)
├── protocol/             # nostrblue-protocol: pure Rust NIPs (13/85/attestations 31871–31874,11871,30392–30395), NKBIPs, nips_registry, parsing, recipes, stories, anti_spam, media_strip, validation (0 Dioxus)
├── marmot/               # nostrblue-marmot: NIP-EE / Marmot RFC 9420 MLS group messaging + encrypted-media-v2 + large-blob vault
├── chess/                # nostrblue-chess: NIP-64 PGN chess engine integration
├── mostro/               # nostrblue-mostro: Mostro P2P exchange protocol helpers (mostro-core 0.17.5)
├── platform/             # nostrblue-platform: platform abstraction (clipboard, download, storage, secure_storage, timer, spawn, http/SOCKS5 proxy, timestamp, dom, indexeddb, mpris, os_notify, android_*)
├── services-api/         # nostrblue-services-api: stateless external HTTP/API clients (Brainstorm ORE WoT, Streamable HTTP MCP client, NIP-50 query_parser & dialect formatter, bible/quran/offline sqlite, wavlake, podcast RSS, ppq, routstr, geocoding, openlibrary, social_graph, profile_stats, mempool, cloud_backup, git_types/git_native/github_import)
├── icons/                # nostrblue-icons: shared SVG icon components (re-exported as crate::components::icons)
├── ui/                   # nostrblue-ui: shared overlay & UI primitives (Modal, Sheet, ConfirmModal, ActionMenu, Popover, Toast, overlay stack, use_stale_guard)
├── nests-audio/          # nostrblue-nests-audio: NIP-53 Nests MoQ audio engine (web/mobile JS interop, desktop moq-lite+cpal+opus, Android foreground JNI)
└── weather/              # nostrblue-weather: Weather vertical (OpenMeteo, NWS alerts, RainViewer radar, stores, components, routes)

src/
├── main.rs               # Entry point: feature gating, service init, Router<Route>, re-exports nostrblue_platform as platform
├── error.rs              # NostrBlueError enum
├── components/           # 439+ component files across 38 directories (icons & overlay primitives re-exported from crates/icons & crates/ui)
│   ├── viewers/          # 38+ content-type viewers (note, article, attestation, video, profile, etc.)
│   ├── attestations/     # Attestation status badges, O(1) summary pills, detail/publish/request/recommend modals, inline embed cards
│   ├── cashu/            # Cashu wallet UI (20+ files, feature-gated)
│   ├── code/             # Code hosting components (30+ files, feature-gated)
│   ├── shop/             # Marketplace components (15+ files, feature-gated)
│   ├── music/            # Music player + cards
│   ├── nests/            # NIP-53 live audio room UI (feature-gated)
│   ├── groups/           # NIP-29 group components (10 files)
│   ├── live/             # Livestream player + chat (7 files)
│   ├── podcast/          # Podcast player + cards (feature-gated)
│   ├── recipe/           # Recipe components (12 files)
│   ├── board/            # Pinboard/mosaic grid
│   ├── calendar/         # Calendar views + event cards
│   ├── poll/             # Poll card + creator
│   ├── topic/            # Topic/forum components
│   ├── community/        # Community cards/posts
│   ├── voice/            # Voice recorder/player
│   ├── wiki/             # Wiki page components
│   ├── places/           # Places/map UI (feature-gated)
│   ├── rich_content/     # Rich content rendering (embeds, mentions, minicards, attestation cards)
│   └── ...
├── routes/
│   ├── mod.rs            # Layout, route module wiring
│   ├── route_enum.rs     # Route enum (230+ routes), Section classification, wide layout & back fallback
│   ├── attestations.rs   # /attestations workspace (Feed, Requests, Trust & Proficiency)
│   ├── home/             # Home feed (following/global/relay/people list)
│   ├── code/             # 40 code hosting routes (feature-gated)
│   ├── shop/             # 13 marketplace routes (feature-gated)
│   ├── music/            # 13 music routes
│   ├── video/            # 10 video/live stream routes
│   └── ...
├── stores/               # Global reactive state via GlobalStore / GlobalEntityStore / GlobalSignal
│   ├── entity_store.rs   # O(1) per-key GlobalEntityStore (SelectorScope::hash_child_unmapped)
│   ├── event_cache.rs    # Unified reactive event cache (notes + addressables)
│   ├── account_reset.rs  # Central logout reset registry + AST test covering src/ and crates/*/src/
│   ├── account_roster.rs # Multi-account switching roster
│   ├── onboarding.rs     # Unified welcome, terms, BIP-39 funds key & legacy wallet conversion
│   ├── auth_store/       # Authentication (NIP-07/46/49/55, Google Sign-In, login/logout)
│   ├── signer.rs         # Unified BlueSigner abstraction
│   ├── nostr_client/     # Core Nostr SDK client (fetch facade, streaming, observe, eose, ephemeral)
│   ├── relay/            # Relay management (pool, auth_coordinator, nip11_info, nip65, nip51_lists, specialty, coverage, health, hints)
│   ├── profiles.rs       # Profile metadata cache (LRU 5000) + O(1) PROFILE_REGISTRY
│   ├── cashu/            # Cashu ecash wallet (37 files, feature-gated)
│   ├── social/           # Social features: attestation_store, wot_store, marmot_store, dms, communities, groups, topics, reactions
│   ├── content/          # Content creation: drafts, articles, wiki, recipes, citations
│   ├── ui/               # UI state: theme, settings (GlobalStore), ai_provider_store, notifications, sidebar, online status
│   ├── audio/            # Music player, podcast subscriptions, voice messages
│   ├── media/            # Blossom, NIP-96, GIF, lightbox
│   ├── publish_queue/    # Event publishing pipeline (enqueue, sign, publish, retry, coalescence)
│   ├── user_prefs/       # Unified NIP-78 encrypted preference blobs
│   ├── feed_cache.rs     # Feed caching with IndexedDB persistence
│   ├── subscription_manager.rs & subscription_coordinator.rs  # Subscription lifecycle & coordination
│   ├── notification_dispatcher.rs  # Single app-lifetime pub/sub event multiplexer
│   ├── ndb/              # Native PolicyNdb wrapper (`native` feature: NIP-09/40/62 enforcement; halves mapsize down to 512 MiB floor for Android VA space)
│   └── ...
├── services/             # External APIs + service layer
│   ├── admission_policy.rs # Relay AdmitPolicy (per-kind tag/size limits incl. 30392–30395, blocked relays, NIP-42 AUTH)
│   ├── git_hosting/      # Full git hosting service (17 files, feature-gated)
│   ├── search/           # Brainstorm WoT observer, dialect-aware NIP-50 content/profile search, local search, trending
│   ├── podcasts/         # Podcast Index API + RSS parsing (feature-gated)
│   ├── payments/         # BTC price, LNURL, mempool.space
│   ├── cloud_backup/     # Google Drive passphrase-encrypted key backup
│   ├── aggregation/      # Batch interaction counting with verified NIP-57 zaps & LRU cache
│   ├── ai_chat.rs        # AI chat (OpenAI-compatible, streaming, multi-round tool calling, feature-gated)
│   ├── ai_tools.rs       # Nostr, Attestations, Brainstorm MCP/ORE, and custom MCP tools (feature-gated)
│   ├── bible_api.rs & quran_api.rs  # Scripture APIs (feature-gated)
│   ├── wavlake.rs        # Wavlake music API
│   ├── nip05.rs          # NIP-05 verification with O(1) reactive TTL cache
│   ├── sync.rs           # Negentropy sync service
│   └── ...
├── hooks/                # Custom Dioxus hooks
│   ├── use_feed.rs       # Feed loading with pagination
│   ├── use_infinite_scroll.rs  # IntersectionObserver-based infinite scroll
│   ├── use_composer_editor.rs  # Post composer state management
│   ├── use_reaction.rs   # NIP-25 reactions with optimistic updates
│   ├── use_relay_subscription.rs  # Generic relay subscription with cleanup
│   ├── use_nostr_resource.rs  # Generic resource fetcher (loading/error state)
│   ├── use_stale_guard.rs  # Re-exported from crates/ui; request stamps for dropping superseded answers
│   ├── use_global_interaction.rs  # Global interaction count batching
│   ├── use_profile_typeahead.rs   # Local + streaming NIP-50 / Brainstorm WoT profile picker
│   ├── use_mute_block_cache.rs  # Mute/block cache with auto-invalidation
│   ├── use_unsaved_changes.rs  # Form dirty tracking with beforeunload
│   ├── use_paginated_feed.rs  # A page that scrolls back through time: gates, stale guard, dedup, sentinel
│   ├── use_new_feed_items.rs  # Counts arrivals since a feed loaded; show refreshes
│   ├── use_comment_thread.rs  # The comments on an event, as a viewer shows them
│   └── ...
├── utils/                # Helpers + NIP implementations (re-exports nostrblue-protocol)
│   ├── nips/             # NIP parsers/builders (pure NIPs incl. attestations/nip85 live in crates/protocol; SDK-coupled ones stay here)
│   ├── nips_registry/    # Re-exported from crates/protocol
│   ├── nkbips/           # Re-exported from crates/protocol (nkbip03, nkbip06, nkbip08)
│   ├── parsing/          # Content parsing (markdown, asciidoc, mentions, thread tree)
│   ├── audio/            # Audio utilities (podcast, radio, v4v payment)
│   ├── recipes/          # Re-exported from crates/protocol
│   ├── format.rs         # Text formatting (pure helpers re-exported from crates/protocol)
│   ├── time.rs           # Relative time on the sanctioned clock
│   ├── repost.rs         # FeedItem extraction, feed processing
│   ├── route_for_kind.rs # Maps Nostr event kinds (incl. 31871–31874, 11871, 30392–30395) to app routes
│   └── ...
├── context/
│   └── app_context.rs    # AppContext facade + app_context!() macro
└── js/
    └── git-worker.js     # Isomorphic-git web worker source (built by esbuild)
```

### Static Assets

```
public/
├── manifest.json         # PWA manifest
├── sw.js                 # Service worker (network-first for nav, cache-first for assets)
├── sw-register.js        # SW registration + hourly update checks
├── spa-redirect.js       # SPA URL restoration from 404 redirect
├── moq-nest.js           # Nests audio via MoQ/WebTransport
├── hls-manager.js        # HLS radio streaming (lazy-loads hls.js)
├── voice-recorder.js     # Voice recording via MediaRecorder API
├── google-drive.js       # Encrypted key backup to Google Drive
├── git-worker.js         # Bundled isomorphic-git worker
├── tailwind.css          # Compiled Tailwind CSS v4 output
├── css/chessboard.css    # Chess board styles
├── icons/                # PWA icons (PNG + SVG)
├── pieces/chess/         # Chess piece SVGs (12 files)
└── docs/                 # Static docs
    ├── changelogs/       # Release changelogs (consumed by deploy.yml)
    └── pinboard.md       # Draft Pinboard NIP spec
```

## Feature Flags

Defined in `Cargo.toml` with a platform + vertical feature hierarchy:

| Feature | Enables | Description |
|---------|---------|-------------|
| `web` (default, with `full`) | `dioxus/web`, `nostr-sqlite`, WASM crates, `cashu` | Browser WASM build |
| `desktop` | `full`, `dioxus/desktop`, `native`, `native_audio`, `cashu_native` | Linux desktop |
| `mobile` | `full`, `dioxus/mobile`, `native`, `jni`, `ndk-context`, `mobile_platform`, `cashu`, `cashu_native` | Android direct APK (with Cashu wallet) |
| `playstore` | `full`, `dioxus/mobile`, `native`, `jni`, `ndk-context`, `mobile_platform` | Android Play Store AAB (omits `cashu`/`cashu_native` for Play Store compliance) |
| `full` | All 10 vertical feature flags below | Enabled by default across shipped web/desktop/mobile/playstore targets |
| `mostro`, `code_hosting`, `marketplace`, `scripture`, `ai_chat`, `chess`, `weather`, `places`, `podcasts`, `nests` | Optional feature verticals & their crates (`nostrblue-mostro`, `git2`, `nostrblue-chess`, `nostrblue-weather`, `nostrblue-nests-audio`) | Individually toggleable verticals; verified compile- and clippy-clean without `full` by the lean-core CI gate (`--no-default-features --features web`) |
| `native` | `nostr-ndb`, `rusqlite`, `nostr-gossip-sqlite`, tokio MT | Shared native deps |
| `cashu` | `cdk` 0.18.8, `cdk-common` 0.18.8 | Cashu wallet core |
| `cashu_native` | `cashu` + `cdk-redb` 0.18.8 | Cashu with the pure-Rust Redb backend (`cdk-sqlite` is not used: its `rusqlite` pin conflicts with nostr-sqlite's via the `links = "sqlite3"` rule) |
| `e2e` | Local `?e2e_relay=ws://127.0.0.1:<port>` override | Opt-in browser E2E test harness only — MUST NEVER be enabled in production builds |

Gate code with: `#[cfg(feature = "cashu")]`, `#[cfg(feature = "native")]`, `#[cfg(feature = "mobile_platform")]`, and vertical flags (`#[cfg(feature = "ai_chat")]`, `#[cfg(feature = "marketplace")]`, `#[cfg(feature = "mostro")]`, `#[cfg(feature = "code_hosting")]`, `#[cfg(feature = "scripture")]`, `#[cfg(feature = "chess")]`, `#[cfg(feature = "weather")]`, `#[cfg(feature = "places")]`, `#[cfg(feature = "podcasts")]`, `#[cfg(feature = "nests")]`). Core social features (feeds, DMs/Marmot, Brainstorm WoT search, Attestations & Trusted Lists, NIP-51 lists, notifications) stay in core.

## Nostr SDK Access Decision Table

All nostr-sdk interaction goes through the wrappers in `src/stores/nostr_client/`. Raw `client.fetch_events(...)` is a **clippy build failure** outside the allowlisted wrapper modules (`stores/nostr_client`, `stores/relay`, `tests/sdk45_semantics.rs`) — see `clippy.toml`.

| You need to… | Use | Never |
|---|---|---|
| Fetch events once (any UI/content read) | `nostr_client::fetch(filter, FetchProfile)` — readiness-gated facade; profiles: Fast(3s)/Ui(5s)/Std(10s)/Slow(15s)/Backfill(30s, 50k cap)/Search(5s, nip50-relaxed validation) | raw `client.fetch_events(filter).timeout(...)` |
| Fetch with an explicit client (services, specialty relays) | `nostr_client::fetch_with_client(&client, FetchTarget::Auto/Targeted, profile)` | hand-rolled acquire+wait+fetch |
| Fetch one event by `note1`/`nevent1`/`naddr1`/hex | `nostr_client::fetch_event_by_id(input, profile)` | `Filter::new().id(...)` hand-rolls |
| Load profile metadata (kind 0) | `stores::profiles::fetch_profile` / `queue_profile_request` (PROFILE_CACHE → DB → indexers) | `sdk_compat::fetch_metadata` in UI paths |
| Fetch kind 0/10002/10050 (metadata/relay lists/DM relays) | `relay::nip65::fetch_events_from_indexers` — the ONLY path that reaches DISCOVERY-only indexers | plain REQs (silently miss indexers) |
| Subscribe from a component | `use_relay_subscription_to` (targeted-capable, pool-membership fallback) | raw `client.notifications()` loops |
| Subscribe from a store/service task | `subscription_manager::spawn_subscription` (dispatcher-backed, stale-gated, leak-safe guard); `spawn_stream_listener` for one handler over a *set* of REQs | hand-rolled spawn+loop boilerplate |
| Wait for the reply to something you send (a Mostro order, a Cashu payment) | `subscription_manager::ReqWatcher`: `open` (listener attached before the REQ), send, `wait` / `wait_polling`, `close` | `subscribe` + `notifications()` + `select!` — a one-shape loop never sees a raw `Message(Event)` echo |
| Stream one filter as its events arrive | `nostr_client::streaming::stream_events_from` (auto or targeted relays) | raw `client.stream_events` |
| Publish an event | `stores::publish_queue::enqueue_builder` (`enqueue` for an event already signed, or one with relay targets) | direct `client.send_event` (exceptions: nip65 indexer advertise, `ephemeral_client` — each carries an inline allow with its reason) |
| Build a throwaway client (payment transports, warmup) | `nostr_client::ephemeral::ephemeral_client(keys, relays, caps)` | hand-rolled `Client::builder()` + add_relay + connect |
| Wait for readiness (signer/relays/any gate) | `nostr_client::wait_for_gate(...)` (used by `wait_for_signer`, `relay::wait_for_user_relays`) | copy-pasted 50ms poll loops |
| EOSE/quorum thresholds | `nostr_client::eose::{fetch_quorum_threshold, realtime_liveness_threshold}` | re-derived threshold math |

The four SDK denials (`subscribe`, `stream_events`, `notifications`, `send_event`) are active in `clippy.toml`: a raw call outside a wrapper module fails every `clippy -D warnings`. The notification stream is never read at a call site — and both of its shapes matter: the client emits `Event` only the first time it sees an event and never for one it sent itself, so everything else (a reply another listener already persisted, the echo of a request) arrives only as a raw `Message(Event)`.

The same is true of the raw web-platform APIs, each of which has one owner in `crates/platform/src/` (re-exported as `crate::platform`):

| You need to… | Use | Denial active for |
|---|---|---|
| Read / write / delete a persistent key-value | `platform::storage::{get, get_string, set, set_string, delete}` | `web_sys::Window::local_storage`, `gloo_storage::Storage::{get,set,delete,clear}` |
| Sleep | `platform::timer::{sleep, sleep_ms}` | `gloo_timers::future::sleep`, `gloo_timers::future::TimeoutFuture::new`, `gloo_timers::callback::Timeout::new` |
| Create / revoke an object URL | `platform::download::{create_object_url, revoke_object_url}` | — (source-hygiene rule) |
| Match a kind-9735 receipt to what it paid for | `services::aggregation::verified_zap_for_coordinate` | — (source-hygiene rule) |

The platform layer's own use of what it wraps carries an inline allow and its reason, as do the panic hooks (`main.rs`, `platform/spawn.rs`: a hook must not depend on the layer that may have panicked), `platform/logging.rs` (one key read before the log facade exists) and the one callback-style timer in `utils/timed_serializer.rs`. Every copy goes through `platform::clipboard` behind the shared `CopyButton`; no raw `web_sys::Clipboard` call is left.

Rules about *where* code may live, which neither the compiler nor clippy can express, are source-scanning tests in `tests/source_hygiene.rs`. Each runs two ways — against `src/`, where what it flags must equal an explicit allowlist, and against a fixture tree that must fail: a `use_drop` body may not call a scope-bound `spawn`; `crates/platform/` may not import upward (`crate::hooks`, `crate::routes`, `crate::components`, `crate::stores`); zap receipts are matched only in `nip57_verify` and the aggregation service; `dangerous_inner_html` only in the reviewed files; object URLs only in `platform::download`; raw `fixed inset-0` overlay dialogs outside `crates/ui/` and the explicit allowlist (`no_raw_fixed_inset_overlay`); a constructed `document::eval` script only in files that route values through `js_string_literal` or `serde_json`; a stale guard only through `use_stale_guard`. Run `cargo test --test source_hygiene` when you touch any of these; a new legitimate site is an allowlist edit, made on purpose.

Results from facade fetches are already deduplicated (SDK `BTreeSet` semantics + pool-level dedup) and re-validated client-side against the originating filter (`Filter::match_event`) — don't re-dedup at call sites.

## Key Patterns

### Components

```rust
#[component]
pub fn MyComponent(prop: String) -> Element {
    rsx! { div { class: "...", "{prop}" } }
}
```

Register in `src/components/mod.rs`:
```rust
pub mod my_component;
pub use my_component::MyComponent;
```

### Cards, Menus and Viewers

The pieces a card, a menu and a viewer page are made of. Write the card's own part and take the rest:

| You need… | Use | Note |
|---|---|---|
| An author's picture | `UserAvatar { picture, name, class, disc_class }` | Only an http(s) URL is loaded; anything else is a disc with the initial |
| A card's author row | `AuthorHeader { pubkey, name, picture, subtitle?, .. }` | `children` is the slot at the right |
| Media that may carry a NIP-36 warning | `SensitiveGuard { reason, children }` | The media is written once |
| To hide a muted or blocked post | `use_content_filter` + `HiddenPostBanner` | The lists from `use_mute_block_cache` first, the relays when one is missing |
| A 3-dot menu | `ActionMenuTrigger` / `ActionMenuPanel`, `use_follow_action` | ARIA roles; Escape and outside click close |
| A track, album or artist card | `TrackCard`, `ExploreTrackCard`, `AlbumCard { layout: CardLayout }`, `ArtistCard { layout }` | One account of the data per card; a row or a cover |
| A viewer's bar | `ViewerHeader { back_to, back_label, title, title_icon }` | `back_to: None` goes back in history |
| A viewer page for one fetched event | `ViewerShell { back_to, title, what, loading, error, content }` | The client gate, the spinner, the error and not-found are its |
| The comments under an event | `use_comment_thread` + `CommentThreadSection { thread, root, .. }` | Fetched when the root is known, live afterwards, counted |
| A click or key press inside a card that is itself a button | `platform::dom::target_matches(event, CONTROL_IN_CARD_SELECTOR)` | The card's root carries `data-card-root` |

### Zaps and Invoices

Two amounts are shown or paid only after they have been checked, and each has one way to check it:

- **A zap total** comes from `services::aggregation` (a card reads it through `use_global_interaction` or its counts), which verifies every kind-9735 receipt with `utils::nips::nip57_verify::verify_zap_receipt(receipt, &ZapExpectation)` before its amount counts. A card never reads the satoshis out of the receipt's `description` JSON itself: an unverified receipt can claim any amount.
- **A BOLT11 invoice** that came back from a service goes through `utils::bolt11::validate_invoice(pr, InvoiceExpectation)` before it is paid or shown — the amount is the one the user approved, it has not expired, it is mainnet bitcoin, and for a zap its description hash is the zap request's (`InvoiceExpectation::for_sats` is the plain-payment shape; `for_zap` binds the invoice to the zap request) — and is then paid through `platform::lightning` or the wallet.

### Routes

A route belongs to exactly one section (`Route::section()`, in `src/routes/route_enum.rs`), and everything that classifies pages is derived from it: `is_wide_layout()` (the layout's width), `fallback_route()` (where the system back button goes) and `NavLink`'s bold state. `section()` matches every variant with no rest arm, so adding a route means placing it — never add an `is_*_page` list or a `(link, page)` table beside it. A page that only sends the visitor on (`/:address` reads the kind off the address) is an entry in `src/routes/redirects.rs`, not a file.

### State

- **Local**: `use_signal(|| value)`
- **Global (scalar / small struct)**: `pub static MY_STATE: GlobalSignal<MyType> = Signal::global(|| default);` or `GlobalStore<T>` (`#[derive(Store)]`) for per-field fine-grained lenses (e.g. `SETTINGS`, `RELAY_POOL`, `PUBLISH_QUEUE`).
- **Global reactive entity maps (O(1) per-key)**: NEVER store a `HashMap`, `BTreeMap`, or `LruCache` inside a `GlobalSignal` (writes broadcast to every mounted card). Use `GlobalEntityStore<K, V>` (`stores/entity_store.rs`, backed by `SelectorScope::hash_child_unmapped`, e.g. `PROFILE_REGISTRY`, `ATTESTATIONS_BY_TARGET`, `EDIT_REGISTRY`, `WOT_EVENT_REPORTS`, `event_cache::NOTES`) for reactive lookups and `LazyLock<Mutex<LruCache<K, V>>>` for non-reactive caches.

### AppContext

`AppContext` in `src/context/app_context.rs` provides a facade over commonly-needed stores (auth, signer, client, profiles, bookmarks, theme). Use the `app_context!()` macro for quick access.

### Icons

All in `crates/icons/` (`nostrblue_icons`, re-exported as `crate::components::icons`):
```rust
SearchIcon { class: "w-5 h-5".to_string() }
```

### Overlays (`Modal`, `Sheet`)

A blocking dialog is one of two components, both on the dialog primitive and on one stack (`crates/ui/src/overlay.rs`, re-exported through `crate::components`): `Modal` (a centred panel; `anchor: ModalAnchor::Top` for a tall panel that scrolls) and `Sheet` (a panel that slides in from an edge). Do not hand-roll a `fixed inset-0` backdrop with its own panel — enforced by `tests/source_hygiene.rs` (`no_raw_fixed_inset_overlay`). The ones still in the tree are menus' click-catchers, full-screen viewers and slide-overs — not dialogs.

```rust
#[component]
pub fn CloneHelpModal(
    clone_urls: Vec<String>,
    naddr: String,
    on_close: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    rsx! {
        Modal {
            open,
            size: ModalSize::Md,
            on_close: Some(EventHandler::new(move |_| on_close.call(()))),
            div { class: "flex justify-between",
                DialogTitle { "Clone Repository" }
                button { onclick: move |_| on_close.call(()), "×" }
            }
            // … the rest of the panel
        }
    }
}

// The caller mounts it under its own condition and takes it away in `on_close`.
if *show_clone_help.read() {
    CloneHelpModal {
        clone_urls,
        naddr,
        on_close: move |_| show_clone_help.set(false),
    }
}
```

- A modal does not close itself. Escape, the backdrop and the close button of a `title` header are *requests*, and they go to `on_close` like any close button; the caller decides there and closes the modal itself — by unmounting it, or by setting `open` to `false` for a modal it keeps in the tree. So a guard lives in `on_close` (`if !*is_sending.read() { show.set(false) }`): while it refuses, the dialog stays. A modal taken out of the tree on close needs only a signal that starts `true` for `open`.
- Every dialog has a name: a `DialogTitle` in its content (what its first heading becomes), or `title:` (which also draws a header with a close button), or `label:` when it has neither.
- `dismissible: false` for a dialog that must be answered: its backdrop and Escape ask for nothing.
- The panel's width is `size:`; everything else goes through `class:`. The Modal supplies the backdrop, the border, the radius, `bg-card` and the panel's maximum height.
- Stacking is automatic and not styled: each overlay sits one layer above the last, a close request is for the top one, and focus returns to the element that had it when the overlay was shown. Do not give a `Modal` or a `Sheet` a `z-*` class.
- `Sheet` is the other kind, for a panel that belongs at an edge. It takes `open` as a bool and `on_open_change`, and a request arrives as `on_open_change(false)`: set `open` to `false` there — in the caller's own signal for a sheet kept in the tree, or in a local signal that starts `true` for a sheet the caller takes out of the tree, which then tells its caller from the same handler. `SheetContent { side: SheetSide::Bottom, … }` holds the panel, and `SheetTitle` / `SheetDescription` name and describe it.

### Hooks

Custom hooks in `src/hooks/` wrap reactive state with loading/error handling:
```rust
let resource = use_nostr_resource(|| fetch_my_data(id));
// resource.state() -> NostrResourceState<T> (Initializing, AuthRequired, Loading, Loaded, Error)
```

When an answer can arrive after its question was superseded — a route that refetches when its parameter changes, a modal that loads on open, a debounced search — take a stamp from `use_stale_guard()` and drop the answer if it has gone stale:

```rust
let stale = use_stale_guard();
use_effect(use_reactive(&id, move |id| {
    let stamp = stale.bump();
    spawn(async move {
        let data = load(id).await;
        if stale.is_stale(stamp) { return; }
        loaded.set(data);
    });
}));
```

`current()` is the untracked read, for a task that compares; `track()` subscribes the reading scope — use it where the read is meant to be a dependency (an effect or resource that should re-run on a bump, or a component body feeding `use_reactive`). Do not declare a counter signal of your own for this (`request_gen`, `fetch_generation`, `load_version`…). The hygiene test `a_stale_guard_is_use_stale_guard` fails on a zero-initialised signal named like a stamp, and lists by name the few counters that legitimately stay signals — each a change trigger or the memory of a value from elsewhere, never a stamp.

A page that scrolls backwards through time (a feed) is written on `hooks::use_paginated_feed`: it owns the canonical readiness triple-gate (`CLIENT_INITIALIZED`, signer restoration, and `USER_RELAYS_APPLIED`), account and `client_generation()` reloads, uniform first-page replacement (with `FeedPage::keep_painted` for offline cache fallbacks), the stale guard, the reset that re-attaches the scroll observer, the deduplicating append and the sentinel. The route says what a page of its feed is (`FeedPage<T>`: the items, where the next one starts, whether one follows) and how it is fetched, and hands the shell its signal-backed parameters (never mutating `params` on fallback — use a separate page-owned effective-feed signal for display/cache). Pages that page by a button pass `PagingMode::Manual` via `use_paginated_feed_with_mode` and call `load_more` without mounting a sentinel; failed later pages land in `load_more_error` (pausing sentinel auto-loads) and retry via `retry_load_more` + `LoadMoreNotice`. Eleven routes are on it (the videos and live pages use `PagingMode::Manual`).

The home feed keeps its own, with five load paths; its teardown is one all the same: `Live::take` in `routes/home/mod.rs`, handed `Keep::EPOCH` (the same feed reloads), `Keep::REKEY` (a new follow set) or `Keep::NOTHING` (another feed takes over, or the route goes away). A `Keep` says which of two things stay running — the interaction-count stream, and the GOSSIP-only relays the relay feed added; those stay only where the feed's realtime session is rebuilt at once, because removing them would race that rebuild.

### Publish Queue

Events are published via `stores/publish_queue/` which handles enqueue, signing, relay publishing, and retry with coalescence of replaceable events (`is_replaceable() || is_addressable()`).

An event leaves through `publish_queue::enqueue_builder(builder, QueueEventType)`: it signs the builder with the unified signer, enqueues it with no relay targets and no metadata, and returns the signed event (its id is its own), so a caller can record or show it. `enqueue_builder_tracked` also returns the queue entry's id; plain `enqueue(event, event_type, target_relays, metadata)` is for an event that is already signed or needs targets. A store does not wrap these again: the per-store enqueue wrappers were that, and are gone.

### Account Lists

One of the signed-in account's lists — bookmarks, pins, follows, mutes, the emoji list, podcast or topic subscriptions, favorites — is one replaceable or addressable event. A change to it is a `ListMutation` through `replaceable_publish::publish_verified_replaceable`: the newest version is established first, and every tag the delta does not name is carried over. Never publish a whole list rebuilt from a signal or from what was last read — an edit made from a stale copy silently drops what another device put there and every tag the rebuild does not know about. (The `replaceable_publish` module docs give the base rules and what each one costs the user.) A list kept in a signal and changed optimistically goes through `OptimisticListSync<L>`: implement `OptimisticList` for a marker type and call `OptimisticListSync::<L>::apply`; pin what your deltas do on the wire with the test-only `preview_mutation`. A store that republishes a list from memory is an account-isolation hazard as well as a data-loss one — after logout, the previous account's entries become the next account's publish.

### Account-Scoped State Resets (logout)

Every in-memory signal/static that belongs to the signed-in account is reset in ONE place: `stores/account_reset.rs` (`reset_all_account_state`, called from `auth_store::logout` right after `clear_auth`). A new account-scoped signal must be added to `reset_account_signals` AND to the `LISTED` contract in that file's test — the test seeds every listed signal, runs the reset, and fails if any survives. Every global reactive static (`Signal::global(`, `GlobalSignal::new(`, or `Global::new(` — across both `src/` and `crates/*/src/`) is also on exactly one of two tables in that file — `CLEARED_AT_LOGOUT` (naming the file that writes it, which the test checks) or `NOT_CLEARED_AT_LOGOUT` — and `every_global_signal_is_classified` fails until a new static is on one: clear it in the registry and add it to the first, or record on the second that it is not account state. The registry's contract-tested half must stay pure signal writes — on a native host the storage layer writes real files — so a store whose reset also deletes storage sits outside it; split the store's reset on that line rather than leaving a memory reset untested (Mostro's is `reset_mostro_memory` / `reset_mostro_state`). The list that is not cleared is where the account-scoped misses have been found: an account list that is *republished from memory* (the emoji list, bookmarks, pins) is cleared at logout for that reason — a toggle must never rebuild a public list from the previous account's entries. Keep the registry call after `clear_auth()` and after the publish-queue drain (inside `set_read_only`): the relay admission policy reads the relay-list signals while a signer is attached, and no reactive effect may run between the resets while the account is still signed in. Order-sensitive steps stay in `logout` itself (queue drain + client rebuild, prefs flush/stop, `signer::clear_signer`).

### Feed Caching

`stores/feed_cache.rs` + `stores/feed_cache_db.rs` provide persistent feed caching via IndexedDB with optimistic inserts, network merge, and LRU eviction (5000 items).

### Platform Abstraction

`crates/platform/src/` (re-exported as `crate::platform`) provides platform-specific implementations behind a unified API. Each module uses `#[cfg(feature = "...")]` to select the appropriate backend (web JS interop vs native Rust library), and `platform::http::http_client()` routes all outbound HTTP through the user's configured native SOCKS5/Tor proxy when active (`is_full_proxy_active()` fails closed for background/speculative external fetches).

Two rules the platform layer carries that are easy to get wrong. **The clock is `platform::timestamp`** (`now_secs` / `now_millis`) and the sleep is `platform::timer` (`sleep` / `sleep_ms`): define no other `now_*` helper and reach for no other clock (`std::time`, `chrono::Utc::now`, the SDK's `Timestamp::now`) — `no_std_clock_outside_the_sanctioned_sites` (in `platform/timestamp.rs`) rejects a std clock outside its short sanctioned list, and the reason is the same everywhere: a clock picked by `cfg(feature = "web")` panics in one of the two places (the browser, or `cargo test` on a native host). Gate on `target_arch = "wasm32"` when the difference is the *target*, not the feature. **A scope-bound `spawn` dies with its component**: in a `use_drop` body or from a task that must outlive its caller, use `spawn_forever_catch_unwind` (the source-hygiene test rejects the former). The platform layer imports nothing upward (`hooks`, `routes`, `components`, `stores`) and takes from `utils` only what the hygiene test lists.

### Signer & Relay Readiness Gating

Components that fetch or subscribe **on behalf of a signed-in user** MUST gate on signer + relay readiness before issuing relay queries. Otherwise subscriptions fire against an incomplete pool (the user's NIP-65 relays are absent) and sign-requiring actions fail with "Not authenticated."

Two global signals:
- `HAS_SIGNER` (`stores/nostr_client`) — flips `true` **synchronously** when a signer attaches (`set_signer`).
- `USER_RELAYS_APPLIED` (`stores/relay`) — flips `true` only **after** the user's NIP-65 relay list is fetched + connected (a background task). This lags `HAS_SIGNER` by several network round-trips.
- `auth_store::get_pubkey()` returns `Some` **immediately** from localStorage at boot — it is **NOT** a readiness signal.

Pattern (all must hold for authenticated users; logged-out users proceed on `DEFAULT_RELAYS`):
- Call `relay::wait_for_user_relays(timeout, context)` before a fetch/subscribe. It is a no-op when `!HAS_SIGNER` and only blocks authenticated users until `USER_RELAYS_APPLIED`.
- In a `use_effect`, reactively read `HAS_SIGNER` + `USER_RELAYS_APPLIED` and early-return when `has_signer && !relays_applied`; the effect re-runs when they flip.
- For `use_relay_subscription` / `use_relay_subscription_to`, pass `None` as the filter until `!has_signer || user_relays_applied`, then `Some(filter)` — the hook (re)subscribes on the `None`→`Some` transition.
- For sign-requiring actions (NIP-98 HTTP auth, publishing, reactions), pre-check `nostr_client::get_signer().is_some()` / `*HAS_SIGNER.read()` and disable the UI control while false.

**Signer invariants** (the unified signer lives in `stores/signer.rs`; never handle raw keys directly):
- Sign operations are inherently async and may **never** resolve — external signers can be dismissed (NIP-07), remote signers time out (NIP-46), relays drop messages. Always handle timeout/dismissed at the call site; do not roll your own retry (the SDK coalesces duplicate requests).
- Never log or propagate private keys / session keys. The NIP-46 session keypair is **not** the user identity key — never surface it as "your pubkey".
- All encryption (NIP-44, NIP-04 legacy, NIP-59 gift-wrap) goes through the signer abstraction, never direct key access.

Reference implementations, by name (line numbers rot): `routes/home/mod.rs` (`Home` — the gates before the first load), `routes/dms.rs` (`DMs` — the canonical triple-gate), `hooks/use_lists.rs` (`use_user_lists`), `stores/ui/notifications.rs` (`start_realtime_subscription`), `routes/nests/home.rs` (presence poll + fetch gate), `components/viewers/nest_viewer.rs` (room subscription gate + Join Audio signer guard), `stores/user_prefs/load.rs` (unified NIP-78 blob loader — `wait_for_user_relays` + `USER_RELAYS_APPLIED` check + quorum-EOSE fetch), `stores/auth_store.rs` (`warmup_profiles` — DB-warm-immediate + network-phase-gated follow-metadata bootstrap).

### Relay Routing & Discovery

The relay pool has several relay *categories* (by purpose) and each is added to the pool with different SDK *service flags*, which determine which APIs can reach it. Getting this wrong is the single most common source of "metadata/relay-list fetches silently return nothing" bugs.

**Relay taxonomy** (constant → purpose):

| Category | Source | Holds | Flags |
|----------|--------|-------|-------|
| Default/General | `pool::DEFAULT_RELAYS` (damus.io, nos.lol, snort.social, nostr.wine, primal.net) | General events. Bootstrap pool for logged-out users. | READ+WRITE |
| **Indexer** | User's kind 10086 NIP-51 private list (`INDEXER_RELAYS`, decrypted-mirrored per pubkey), falling back to `nip65::DEFAULT_INDEXER_RELAYS` (purplepag.es, coracle, user.kindpag.es, directory.yabu.me, profiles.nostr1.com, nos.social) | **kind 0 metadata + kind 10002 relay lists + kind 10050 DM relays** — profile-directory data, NOT general events | DISCOVERY-only |
| NIP-65 | user kind 10002 (`USER_RELAY_METADATA` + `RELAY_COVERAGE`) | User-defined read/write relays. **Write** relays = download events FROM the user; **read** relays = download events ABOUT the user | READ and/or WRITE |
| DM | NIP-17 kind 10050 (`DEFAULT_DM_RELAYS`) | Encrypted gift-wrapped DMs | GOSSIP (isolated) / READ |
| Search | NIP-50, kind 10007 (`DEFAULT_SEARCH_RELAYS`: `wss://search.brainstorm.world` default + `relay.ditto.pub`, `nostr.wine`; respects user's configured kind-10007 list) | Full-text & Brainstorm Web-of-Trust search (per-relay `SearchRelayDialect`) | GOSSIP-only (`verify_subscriptions(false)`) |
| Attestation | `specialty::urls::ATTESTATION` (`wss://relay.attestr.xyz`) | Attestations & Trusted Lists (`31871–31874`, `11871`, `30392–30395`) — strict kind-allowlist & 20-sub limit | GOSSIP-only (targeted reads/writes only; honors `BLOCKED_RELAYS` & E2E) |
| Specialty | `specialty::urls` (video/GIF/radio/music/livestream), marketplace (`conduit`/`ditto`/`plebeian`), Mostro daemon | Specific content types / persistent GiftWrap | GOSSIP-only (marketplace/P2P) or READ+GOSSIP |
| Favorite/Feed (10012), Outbox (10013), Blocked (10006), Search (10007) | NIP-51 private lists (`stores/relay/nip51_lists.rs` codec: public `relay` tags ∪ NIP-44-encrypted `.content`, NIP-04 legacy fallback) | Feed aggregation, personal storage, blocklist, search | varies |
| Indexer (10086), Proxy (10087), Broadcast (10088), Trusted (10089) | Community-convention NIP-51 private lists (same codec; always carry an `alt` tag) | Custom indexer/proxy/broadcast/trusted relay sets; broadcast = Nostr list ∪ local storage | DISCOVERY-only (indexer) / varies |

> **NIP-51 private-list wire format (issue #374):** relay lists of kinds 10006/10007/10012/10013 plus the community-convention 10086/10087/10088/10089 are plain replaceable events — relay URLs as public `["relay", url]` tags and/or a JSON tag array NIP-44-encrypted-to-self in `.content`; readers MUST merge both (see `stores/relay/nip51_lists.rs`). Publishing encrypts by default (no public relay tags). **Never gift-wrap these kinds** — no other client can read that. The user's kind 10086 list is made pool-authoritative via `nip65::reconcile_indexer_pool` (removes stale default indexers, DISCOVERY-only-safe), and all decrypted lists seed from the per-pubkey localStorage mirror at boot (`stores/relay/persistence.rs`).

**SDK capability model (nostr-sdk 0.45)** (the mechanism): `RelayCapabilities` (`nostr_sdk::relay::RelayCapabilities`; source at `/home/patrick/nostr` branch `origin/v0.45`, `nostr-sdk/src/relay/options.rs`) — `READ`, `WRITE`, `DISCOVERY`, `GOSSIP` (+ per-relay `RelayOptions::ping(bool)`). Which APIs query which:
- `client.fetch_events()` / `subscribe()` with a plain filter target **only READ-capability** relays (via `client.relays().with_capabilities(RelayCapabilities::READ)`).
- `client.send_event(&event).broadcast()` → **only WRITE** relays; plain `client.send_event(&event)` uses **gossip routing when gossip is configured** (author outbox + p-tag inbox relays + WRITE relays) — this is what replaces our custom p-tag propagation task.
- Targeted builders (`fetch_events(targets)` / `subscribe(targets)` / `send_event().to(urls)` with `Vec<(url, Vec<Filter>)>`) are capability-independent for connected pool members. `client.relays()` default returns only READ|WRITE relays — use `.all()` for every member (indexers!) or `.with_capabilities(...)`.

> **CRITICAL — read side:** Indexers are DISCOVERY-only, so a plain-filter `fetch_events()` **cannot reach them**. Fetching metadata / relay lists from indexers MUST go through `relay::nip65::fetch_events_from_indexers(client, filter, timeout)` — the only sanctioned entry point. Never use plain `fetch_events()` for indexer data; it will silently return nothing.
>
> **CRITICAL — write side (the one exception):** targeted sends to a DISCOVERY-only indexer are refused. The user's **own** discovery events (kind 0 metadata, 10002 relay list, 10050 DM relays) MUST additionally be advertised to indexers via `relay::nip65::publish_event_to_indexers(client, event)` (ephemeral connect + targeted send) so other clients can discover the user (NIP-65). This is infrequent (profile/relay edits only); do NOT give indexers a WRITE capability (causes broadcast fan-out on all subscriptions).

**Connection lifecycle:** indexer relays must be both in the pool AND connected before targeted fetches work. `client.connect()` connects **every** pool member regardless of capabilities. `run_post_login_init` therefore adds indexers (`add_indexer_relays_to_client` → `client.add_relay(url).capabilities(RelayCapabilities::DISCOVERY)`) **before** the post-login `client.connect()` so they're connected DISCOVERY members. For ad-hoc targeted fetches to relays not yet in the pool, use `relay::coverage::connect_ephemeral_relays` (temporarily adds + connects, idles out).

**Signer & client rebuild (0.45)**: there is no `client.set_signer()` — signers attach at build time via `ClientBuilder::authenticator(...)`. nostr.blue wraps every backend behind `stores::signer::BlueSigner` (composite of upstream's decomposed `AsyncGetPublicKey + AsyncSignEvent + AsyncNip44 + AsyncNip04` traits) and rebuilds the whole client on login/logout (`rebuild_client`, private to `stores/nostr_client`, run by the login and the logout init) while sharing the database + gossip store across rebuilds. `NotificationDispatcher` is the single app-lifetime `notifications()` funnel (feeding `EoseTracker`, `event_cache`, and `relay::coverage` provenance directly), and `Monitor` (`relay::health::start_monitor_sync()`) drives relay status signals event-driven across client rebuilds.

**Outbox model** (per-author NIP-65 routing): `relay::coverage` resolves each pubkey's write/read relays into `RELAY_COVERAGE`. For author-scoped fetches (a user's posts), prefer `nostr_client::fetch_events_aggregated_outbox` (waits for `USER_RELAYS_APPLIED`, then gossip-routes to each author's write relays). For metadata, use the indexer helper instead (indexers aggregate everyone's kind 0).

**Interactive NIP-42 AUTH Coordinator** (`stores/relay/auth_coordinator.rs` + `RelayAuthBanner`): three-tier admission policy — Tier 1 auto-approves user-configured relay lists and joined NIP-29 group relays; Tier 2 honors per-relay persisted `AllowAlways` / `DenyAlways` decisions; Tier 3 surfaces an interactive banner prompt (`Allow Once` / `Always` / `Never`) instead of silently dropping unapproved AUTH challenges. Observer-capable WoT search relays (such as `wss://search.brainstorm.world`) skip unsolicited connect-time AUTH unless persisted `Always`, using explicit `observer:<hex>` search lenses instead.

### Metadata & Profile Loading

Profile metadata (kind 0) is loaded through a batched, debounced pipeline backed by the **indexer relays** (not the general pool):

- `PROFILE_CACHE` / `PROFILE_REGISTRY` (`stores/profiles.rs`) — LRU 5000, 24h TTL. `get_cached_profile()` is an untracked `.peek()` for non-UI code; UI components read `get_cached_profile_tracked(&pk)` / `get_profile_tracked(&pk)` which subscribe O(1) to that pubkey's hashed child slot in `PROFILE_REGISTRY` (`GlobalEntityStore`), eliminating whole-feed re-renders when unrelated profiles arrive. Similarly, `SETTINGS` (`stores/ui/settings_store.rs`) is a `GlobalStore<AppSettings>` exposing per-field lenses (`AppSettingsStoreExt`).
- `PROFILE_REQUEST_QUEUE` — NoteCards enqueue missing pubkeys via `queue_profile_request(pubkey)`; the app-shell `use_effect` (`routes/mod.rs`) drains it after a 200ms debounce, collapsing N per-card REQs into one batched `fetch_profiles_batch_native` call.
- `fetch_profiles_batch_native` — cache check → SDK database → **indexer relays** (`fetch_events_from_indexers`) for the still-missing authors, fetching kinds `[0, 10002, 10050]` in one chunked REQ (chunk size 200). Kind 10002 results feed `record_relay_list_from_event` to build the outbox coverage map.
- `PROFILE_EXHAUSTED` — pubkeys whose indexer fetch returned nothing are tracked (2 attempts, 5-min cooldown) so we don't hammer the indexers for pubkeys that genuinely have no kind 0, while still retrying later.
- **Login bootstrap** (`warmup_profiles` in `auth_store.rs`): Phase 1 streams DB-cached follows into `PROFILE_CACHE` immediately; Phase 2 (network) is gated on `wait_for_user_relays` then batch-fetches every followed pubkey's metadata.

**Rule:** never fetch kind 0 / 10002 / 10050 via `client.fetch_events()` — it can't reach the DISCOVERY-only indexers. Always go through `fetch_events_from_indexers`. Reference: `stores/profiles.rs` (`fetch_profiles_batch_native`, `fetch_profile_from_indexers`), `routes/mod.rs` (drain effect).

### Unified NIP-78 Preference Blobs (`stores/user_prefs/`)

User preferences are consolidated into two encrypted blobs (kind 30078):

- **`nostr.blue/prefs`** — `UserPrefsBlob` encrypted via NIP-44 to self using the **main signer** (async). Contains settings, sidebar, reactions, AI credentials, notification read-pointer, and terms flags.
- **`nostr.blue/p2p`** — `MostroPrefsBlob` encrypted via NIP-44 to self using the **Mostro identity key** (sync NIP-06 keypair). Contains Mostro settings, node config, and bounded (last-50) trade history with archival spillover at `nostr.blue/p2p/trades-archive`.

**One implementation for both.** Everything that differs between the two is data — a `const BlobSlot` (`MAIN_SLOT`, `MOSTRO_SLOT`: d-tag, cache prefix, debounce, the marker signals) — or one of the five `PrefsBlob` methods (`snapshot`, `apply`, `seal`, `open`, `queue`). `load`, `save` and `sidecar` are each written once over that trait. To add a field: put it on the struct, write it in `snapshot`, read it in `apply`.

**Lifecycle** (see `stores/user_prefs/sidecar.rs`):
- Load: `user_prefs::migration::load_preferences()` — the only entry point, called from `run_post_login_init`. It reads the unified blobs first (`load_slot::<UserPrefsBlob>`, then `::<MostroPrefsBlob>`: the main blob may restore the Mostro identity the p2p blob is encrypted with) and the legacy per-store d-tags **only where a blob was not found**. Never call a legacy loader from anywhere else (`settings_store::load_settings`, `sidebar_store::load_sidebar_preferences`, `reactions_store::load_preferred_reactions`, `notifications::fetch_and_merge_from_nip78`, `ai_provider_store::sync_provider_state_from_relays`, `p2p_settings::load_legacy_settings`): they are migration fallbacks, and run beside a blob they race it.
- Save: `user_prefs::sidecar::enqueue_main_from_signals()` / `enqueue_mostro_from_signals()` — after the signal is written (the snapshot reads the signals). 2s debounce (main) / 500ms (Mostro), surviving route changes via `spawn_forever_catch_unwind`. `publish_main_now()` / `publish_mostro_now()` skip the debounce for an explicit user action (a terms acceptance, a Save button) and report a failed publish, keeping the snapshot for the next flush.
- Live sync: `user_prefs::sidecar::start_subscriptions()` — persistent subscriptions on both d-tags for cross-device realtime sync. Self-published events are skipped via `LAST_PUBLISHED_EVENT_ID` to prevent phantom-decrypt prompts on NIP-07/46/55.
- Cleanup: `stop_subscriptions()` + `flush_all()` called from `logout()`.

**Legacy per-store events.** Still written, for pre-upgrade clients: `nostr.blue/settings`, `nostr.blue/sidebar`, `nostr.blue/reactions` and the notification pointer. No longer written — only read, as the fallback for an account that has no unified blob yet: `nostr.blue/p2p/settings`, `nostr.blue/p2p/terms`, `nostr.blue/cashu/terms`, `nostr.blue/ai_credentials`. Nothing is published at login to migrate an account; the legacy values reach the blob through the user's next save (a publish at login would be a signing prompt nobody asked for).

**Terms acceptance** (`mostro::nip78`, `cashu::init`): a terms question has three sources, in order — the local cache, the main blob (`p2p_terms_accepted` / `cashu_terms_accepted`), then the legacy standalone event, and only when the blob did not answer (`user_prefs::migration::resolve_terms_acceptance`). The blob's load is waited for: answer before it settles and a user who accepted on another device is prompted again. The legacy event can only turn acceptance on. Accepting records it on the device at once and publishes the main blob now.

**AI provider state**: save a change with `ai_provider_store::schedule_provider_state_save`; it writes the local stores, reports on `PROVIDER_STATE_SAVE_EVENT`, and queues the main blob, which carries the credentials.

**Quorum-EOSE fetch** (`nostr_client::fetch_newest_with_quorum`, in `stores/nostr_client/fetching.rs`): replaces the old `client.fetch_events(filter, timeout)` (which waits for ALL relays) with a manual subscribe + EOSE-count + early-exit using `nostr_client::eose::realtime_liveness_threshold` (`max(3, 30%)`, floor of 3 relays) behind an 800 ms min-collect window. It answers the newest version of one replaceable event; `nostr_client::fetch_events_quorum` is the everything-that-matches shape. Both live in the sanctioned fetch module — call them, never re-roll the collector.

## Protocol documentation

**Supported specs** are tracked in the hardcoded registry at
`crates/protocol/src/nips_registry/registry.rs` (`SUPPORTED_SPECS`, re-exported
through `src/utils/nips_registry`), surfaced on the in-app `/nips` page (including
custom NIPs such as Pinboards and Attestations). That registry is the source of truth for which NIPs/NUTs/BUDs/
NKBIPs/Market specs nostr.blue implements. To look up the *canonical* spec text
itself (not nostr.blue's support status), use the MCP tools or the upstream
repos:

| Protocol | Source | Description |
|----------|--------|-------------|
| NIPs | `mcp__nostrbook__read_nip` / [nostr-protocol/nips](https://github.com/nostr-protocol/nips) | Nostr specs (01-100+, including hex-coded) |
| NUTs | [cashubtc/nuts](https://github.com/cashubtc/nuts) | Cashu specs (00-30) |
| BUDs | [hzrd149/blossom](https://github.com/hzrd149/blossom/tree/master/buds) | Blossom media (00-12) |
| Market | [GammaMarkets/market-spec](https://github.com/GammaMarkets/market-spec) | NIP-99 marketplace |
| NKBIPs | [limina1/NKBIPs](https://github.com/limina1/NKBIPs) | external proposal series ("Nostr Knowledge Base Implementation Possibilities"); texts live as kind 30817 and 30818 events; see the chart below |

NKBIP numbers belong to that external series. nostr.blue implements the
specs below and never assigns a number of its own. Number 05 does not
exist in the series — the gap in the table is the series' own, not an
omission.

| NKBIP | Title | Kinds |
|---|---|---|
| 01 | Curated Publications | 30040, 30041 |
| 02 | Vector Embeddings | 1987 |
| 03 | Citations | 30–33 |
| 04 | Directory System | 30042–30045 |
| 06 | Nostr MIME Types | NIP-94 `m` |
| 07 | Hierarchical Blossom Piece Indexes | 32176 |
| 08 | Book Wikilinks | `book::` macro |

```text
01  naddr1qvzqqqrcvypzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqy2hwumn8ghj7un9d3shjtnyd968gmewwp6kyqghwaehxw309aex2mrp0yhxgun9v9kkjarg9e6x7qqgde4ky6ts95crzcsyn4q
02  naddr1qqyxu6mzd9cz6vpjqgs06gywary09qmcp2249ztwfq3ue8wxhl2yyp3c39thzp55plvj0sgrqsqqq7rz2zsdd8
03  naddr1qvzqqqrcvypzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqy2hwumn8ghj7un9d3shjtnyd968gmewwp6kyqghwaehxw309aex2mrp0yhxgun9v9kkjarg9e6x7qqgde4ky6ts95crxh6x466
04  naddr1qvzqqqrcvypzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqy2hwumn8ghj7un9d3shjtnyd968gmewwp6kyqghwaehxw309aex2mrp0yhxgun9v9kkjarg9e6x7qqgde4ky6ts95crg4ppucs
06  naddr1qqyxu6mzd9cz6vpkqgs06gywary09qmcp2249ztwfq3ue8wxhl2yyp3c39thzp55plvj0sgrqsqqq7rzl4h0rj
07  naddr1qvzqqqrcvypzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqy2hwumn8ghj7un9d3shjtnyd968gmewwp6kyqghwaehxw309aex2mrp0yhxgun9v9kkjarg9e6x7qqgde4ky6ts95crwfwzey8
08  naddr1qqyxu6mzd9cz6vpcqgs06gywary09qmcp2249ztwfq3ue8wxhl2yyp3c39thzp55plvj0sgrqsqqq7rzh6fgk6
```

## Nostr Data Modeling

### NIP/Kind Pre-flight Checklist

Before implementing any Nostr feature, check the full list of existing NIPs/kinds (use the in-app `/nips` registry at `crates/protocol/src/nips_registry/registry.rs`, the `mcp__nostrbook__*` tools, or the upstream repos linked above) to see what's already in use. Read the relevant NIPs thoroughly — several may apply. **Prefer extending an existing kind over creating a new one**, even if it requires minor compromises: custom kinds aren't interoperable with other clients. Only generate a new kind number if no existing kind fits after comprehensive research. NKBIP numbers belong to an external proposal series; never assign one to a nostr.blue feature. Build nostr.blue conventions on existing NIPs (labels, expiration, tags) and document them in `public/docs/`.

### Kind Ranges

An event's kind determines its storage/replacement behavior. Use the SDK helpers (`event.kind.is_replaceable()`, `is_addressable()`) rather than hardcoding ranges:

- **Regular** (1000–9999): stored permanently (e.g. kind 1 notes).
- **Replaceable** (0, 3, 10000–19999): only the latest per `pubkey+kind` is kept; newest `created_at` wins in place.
- **Addressable** (30000–39999): keyed by `pubkey+kind+d-tag`; only the latest per combination.
- **Ephemeral** (20000–29999): may not be stored at all.

This drives the publish queue's coalescence (`is_replaceable() || is_addressable()`) and route dispatch (`utils/route_for_kind.rs`).

### Tag Design

- **Kind = schema/structure; Tags = semantics.** Don't fork a kind just to add a category — add tags.
- **Read tags through `utils::event`** (`tag_value`, `tag_values`, `first_tag_value`, `all_tag_values`, the `imeta_*` readers, `parse_dimensions`) and build an address with `build_naddr(kind, pubkey, d_tag)`; no card or store keeps its own tag reader.
- **Relays only index single-letter tags.** Use `t` tags for categorization (multiple `t` tags = multiple categories), not multi-letter names like `product_type`. Design tags for relay-level filtering with `#t: ["x"]`; avoid client-side filtering when the relay could do it.

### Content-Field Rules

The `content` field is for semantically-important data that does NOT need to be queried (large text, freeform content, industry-standard JSON). **Structured data generally shouldn't go in `content`** (kind 0 metadata is the historical exception). Queryable/structured data belongs in **tags** — relays only index tags. Empty `content` is valid.

### Custom-Kind Publishing

Always include a NIP-31 `alt` tag with a human-readable description on custom-kind events (so other clients can explain what they're seeing). We do this in `gif_store.rs`, `nip53.rs`, `list_encryption.rs`; formalize it for any new custom kind.

### Query Efficiency

Minimize the number of separate REQs (each consumes relay resources and may rate-limit). Combine related kinds in one `Filter` (`kinds:[1,6,16]`), use multiple `Filter`s in one `subscribe(vec![...])`, and separate event types client-side after receiving results. For kinds with strict required tags, re-validate shape client-side — relays are untrusted.

### NIP-19 Addressing

- Handle NIP-19 identifiers at the **URL root** (`/npub1…`, `/note1…`, `/naddr1…`), not nested under `/profile/` etc. See `Route::Nip19Handler { identifier }` → `routes/address_viewer.rs` (`AddressViewer`).
- The readers are `utils::nips::nip19` (`parse_pubkey`, `parse_event_id`, `parse_naddr`) and `utils::nips::nip19_urls` (the `nostr:` URI extraction). No file keeps a NIP-19 parser of its own.
- **Always decode bech32 → hex/coordinate before building a `Filter`** — filters take hex, never pass a bech32 string into `ids`/`authors`/`#d`.
- Prefer `naddr1` (embeds author pubkey) over a bare `d` tag for secure addressable-event filters.
- `note1` = event ID only (kind 1); `nevent1` = event ID + optional relay hints + author (any kind). `npub1` = pubkey only; `nprofile1` = pubkey + optional relay hints + petname.

## Styling (TailwindCSS 4)

TailwindCSS v4 with CSS-based config (`tailwind.css`). Source scanning: `@source "./src/**/*.rs"` and `@source "./index.html"`.

### Theme Colors

- Background: `bg-background`, `bg-muted`, `bg-accent`
- Text: `text-foreground`, `text-muted-foreground`
- Border: `border-border`

### Responsive

```rust
class: "lg:hidden"        // Mobile only
class: "hidden lg:block"  // Desktop only
class: "hidden xl:block"  // XL only
```

### Common Patterns

```rust
// Interactive button
class: "p-2 hover:bg-accent rounded-lg transition"

// Card
class: "bg-card border border-border rounded-lg p-4"

// A blocking dialog: a Modal (or a Sheet) — never a hand-rolled backdrop
Modal { open, on_close, DialogTitle { "Delete list?" }, /* … */ }
```

### Custom CSS Files

| File | Purpose |
|------|---------|
| `crates/ui/src/sheet.css` | Bottom sheet animations |
| `crates/ui/src/toast/style.css` | Toast notification styles |
| `public/css/chessboard.css` | Chess board grid layout |

### Custom Utilities

Defined in `tailwind.css`: `scrollbar-hide`, `min-h-dynamic-screen`, `min-h-mobile-shell`, `pt-safe-top`, `pb-safe-bottom`, `pb-safe-controls`, `pb-safe-player`, `bottom-safe-banner`.

## Nests (NIP-53)

Live audio rooms powered by MoQ (Media over QUIC). Each Nest is a NIP-53 live event with real-time audio and chat; the audio engine lives in `crates/nests-audio/` (`nostrblue-nests-audio`, gated under `#[cfg(feature = "nests")]`).

### Audio Engine Architecture

| Platform | Path | Transport |
|----------|------|-----------|
| Web | `crates/nests-audio/src/lib.rs` JS interop → `public/moq-nest.js` | WebTransport (WASM) |
| Android | `crates/nests-audio/src/lib.rs` JS interop → WebView + `android.rs` JNI notification | WebTransport (WebView) |
| Desktop | `crates/nests-audio/src/native.rs` → moq-lite + cpal + opus (`native_audio`) | WebTransport (native) |

## Testing

Tests are inline `#[cfg(test)]` modules across root and workspace crates (~2,080+ `#[test]` fns) plus integration tests (`tests/sdk45_semantics.rs`, `tests/source_hygiene.rs`) and a Playwright browser E2E suite (`e2e/`, backed by `examples/e2e_relay.rs` `MockRelay`). Run with:

```bash
cargo test --workspace                                # Full workspace (default web + full features)
cargo test --no-default-features --features desktop   # Native desktop (as run in CI)
cargo test --no-default-features --features web       # Lean-core gate (no vertical features)
```

Test coverage includes: Cashu wallet operations, Attestations & Trusted Lists, Brainstorm ORE/MCP & NIP-50 dialects, NIP implementations, Marmot MLS, content parsing, account-reset signal classification, source-hygiene invariants, utilities, services, stores, components, and route handlers.
