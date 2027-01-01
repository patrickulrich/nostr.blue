# nostr.blue Architecture, Components & Hooks Guide

Deep reference for the workspace crate layering, feature flags, routes, reusable UI building blocks, overlay primitives, hooks, and platform boundaries.

For visual styling, scrollbars, the global `+` create launcher, `Fast Pass`, and responsive navigation chrome, see [`docs/ui-design-system.md`](../ui-design-system.md).

---

## 1. Project Overview & Stack

**nostr.blue** is a multi-platform Nostr social client built with Rust + Dioxus, compiling to WebAssembly (browsers), Android (WebView — FOSS APK and Google Play AAB), and Linux Desktop (AppImage). It contains **230+ routes**, **450+ component files**, **29 workspace library crates**, **7 standalone lazy Web WASM sidecars** (`crates/cashu-wasm`, `crates/scruple-wasm`, `crates/spark-wasm`, `crates/marmot-wasm`, `crates/bch-wasm`, `crates/btc-wasm`, `crates/qr-wasm`), lazy `public/webrtc-call.js`, and **18 coarse `wasm-split` deferred vertical chunks** on production Web builds.

- **Stack**: Rust Edition 2024 (`1.96.1+`), Dioxus `0.7.10`, `dioxus-stores 0.7.10`, `wasm-splitter 0.7.10` (`wasm_split` feature), Nostr Dev Kit `nostr-sdk 0.45.8` / `nostr 0.45.12` / `nostr-sqlite 0.45.3` (web SQLite WASM) / `nostr-ndb` (native LMDB with `PolicyNdb`), CDK `0.18.9` (`crates/cashu-engine`: `cdk-redb` in-process on native, lazy `/cashu-worker.js` IndexedDB worker on web), `mostro-core 0.18.0`, Dual Bitcoin L1 (`nostrblue-btc` / `/btc-worker.js`: BIP-84 Native SegWit default + NIP-BC BIP-341 Taproot + BIP-352 Silent Payments), Spark Lightning (`nostrblue-spark` / `/spark-worker.js`), Bitcoin Cash L1 (`nostrblue-bch` / `/bch-worker.js`), Scruple SIP-0002 eCash & SQIsign L1 (`nostrblue-scruple` / unified `/scruple-worker.js`), Marmot Post-Quantum OpenMLS & MIP-05 (`nostrblue-marmot` / `/marmot-worker.js`), native RSX MathML (`pulldown-latex`), TailwindCSS 4. On Web (`feature = "web"`), `secp256k1/lowmemory` shrinks the precomputed ecmult table out of the main bundle, `assets/data/emoji-catalog.json` (regenerated via `scripts/gen-emoji-catalog.py`) lazy-loads the Unicode emoji picker catalog, all 7 heavy crypto/wallet/QR engines load lazily in dedicated Web Workers, production builds (`--wasm-split --features wasm_split`) defer 18 coarse vertical chunks on demand (keeping first-visit Web WASM ~8.15 MiB gzip under the `scripts/wasm-budget.env` ceiling), and `[web.wasm_opt]` runs `wasm-opt -Oz` with debug/name stripping.
- **Static asset pipeline** (`npm run build:assets`, 18 steps):
  1. `tailwind:build`: `tailwindcss -i tailwind.css -o public/tailwind.css --minify`
  2. `git-worker:build`: esbuild bundles `src/js/git-worker.js` → `public/git-worker.js`
  3. `scruple-worker:build` + `./scripts/ensure-scruple-wasm.sh`: unified Scruple SDK + Winterfell STARK prover worker (`public/scruple-worker.js` + `public/scruple-sdk/`)
  4. `spark-worker:build` + `./scripts/ensure-spark-wasm.sh`: lazy Spark Lightning SDK worker (`public/spark-worker.js` + `public/spark-sdk/`)
  5. `qr-worker:build` + `./scripts/ensure-qr-wasm.sh`: lazy QR fallback decoder worker (`public/qr-worker.js` + `public/qr-sdk/`)
  6. `marmot-worker:build` + `./scripts/ensure-marmot-wasm.sh`: lazy Marmot OpenMLS worker (`public/marmot-worker.js` + `public/marmot-sdk/`)
  7. `bch-worker:build` + `./scripts/ensure-bch-wasm.sh`: lazy Bitcoin Cash BIP-44 + Fulcrum worker (`public/bch-worker.js` + `public/bch-sdk/`)
  8. `btc-worker:build` + `./scripts/ensure-btc-wasm.sh`: lazy Dual Bitcoin L1 (BIP-84 SegWit + NIP-BC Taproot + BIP-352 + Esplora) worker (`public/btc-worker.js` + `public/btc-sdk/`)
  9. `cashu-worker:build` + `./scripts/ensure-cashu-wasm.sh`: lazy Cashu CDK 0.18 + IndexedDB worker (`public/cashu-worker.js` + `public/cashu-sdk/`)
  10. `moq:build`: esbuild bundles `@moq/net` → `public/vendor/moq-net.esm.js`
  11. `map:build`: `node scripts/map-assets.mjs` (MapLibre / Leaflet vendor assets)

---

## 2. Workspace Layout

```text
crates/                   # 29 workspace library crates + 7 standalone lazy WASM sidecars
├── protocol/             # nostrblue-protocol: pure Rust NIPs (13/43/54/85/86/101e/AC/B1/BC/attestations, CLINK 21001-21003, encrypted push 3079-3083, BCH/Scruple tips 10133/9323/10022/9322, wallet_keys, wallet_uri/BIP-321, marmot_media MIP-04, Cashu DTOs + BOLT12 + NUT-16/18/26 codecs), NKBIPs (03/04/06/08), 8-family 165-spec nips_registry, 3-format parsing (Djot, AsciiDoc, Markdown), CompactSortExt (sort.rs), recipes, stories, anti_spam, media_strip (incl. AVIF/ISOBMFF), validation (0 Dioxus)
├── marmot/               # nostrblue-marmot: NIP-EE / Marmot Post-Quantum (0x0020) RFC 9420 OpenMLS + MIP-05 marmot-push-v2 engine (native in-process; Web uses lazy crates/marmot-wasm)
├── marmot-ui/            # nostrblue-marmot-ui: Marmot MLS group chat & settings UI vertical (deferred in `wasm-split` `module="marmot"`)
├── marmot-wasm/          # standalone lazy Web WASM Marmot OpenMLS worker sidecar (`public/marmot-sdk/`, excluded from main app WASM)
├── chess/                # nostrblue-chess: NIP-64 PGN chess engine integration
├── mostro/               # nostrblue-mostro: Mostro P2P exchange protocol helpers (mostro-core 0.18.0; pure 0-Dioxus protocol)
├── cashu-engine/         # nostrblue-cashu-engine: CDK 0.18.9 wallet engine, IndexedDB/redb WalletDatabase, NUT-17 native WS & RPC dispatcher (native in-process via `cashu_native`; Web uses lazy crates/cashu-wasm; excluded from `playstore`)
├── cashu-wasm/           # standalone lazy Web WASM Cashu CDK 0.18 + IndexedDB worker sidecar (`public/cashu-sdk/`, excluded from main app WASM)
├── btc/                  # nostrblue-btc: Dual On-Chain Bitcoin L1 engine (default BIP-84 Native SegWit Funding Key + NIP-BC BIP-341 Taproot + BIP-174 PSBT + BIP-352 Silent Payments + Esplora; native in-process via `btc_native`; Web uses lazy crates/btc-wasm; excluded from `playstore`)
├── btc-wasm/             # standalone lazy Web WASM Dual Bitcoin L1 worker sidecar (`public/btc-sdk/`, excluded from main app WASM)
├── bch/                  # nostrblue-bch: Bitcoin Cash BIP-44 L1 + Fulcrum WSS wallet engine (native in-process via `bch_native`; Web uses lazy crates/bch-wasm; excluded from `playstore`)
├── bch-wasm/             # standalone lazy Web WASM Bitcoin Cash worker sidecar (`public/bch-sdk/`, excluded from main app WASM)
├── spark/                # nostrblue-spark: self-custodial Spark Bitcoin Lightning wallet wrapper (native in-process via `spark_native`; Web uses lazy crates/spark-wasm; excluded from `playstore`)
├── spark-wasm/           # standalone lazy Web WASM Spark SDK worker sidecar (`public/spark-sdk/`, excluded from main app WASM)
├── scruple/              # nostrblue-scruple: Scruple SIP-0002 eCash + L1 SQIsign/Electrum HD wallet & bridge (native in-process via `scruple_native`; Web uses lazy crates/scruple-wasm; excluded from `playstore`)
├── scruple-wasm/         # standalone lazy Web WASM unified Scruple SDK + Winterfell STARK prover worker sidecar (`public/scruple-sdk/`, excluded from main app WASM)
├── qr-wasm/              # standalone lazy Web WASM QR fallback decoder (`rqrr`, `public/qr-sdk/`, used only on browsers without native `BarcodeDetector`)
├── platform/             # nostrblue-platform: cross-platform abstraction (clipboard, download, storage, secure_storage, timer, timezone, web_image, tts, privacy_lock, webrtc, spawn, http/SOCKS5h proxy + webview_proxy loopback bridge, timestamp, dom, indexeddb, mpris, os_notify, android_*)
├── services-api/         # nostrblue-services-api: stateless external HTTP/API clients (Brainstorm ORE WoT, Streamable HTTP MCP, NIP-50 extended query_parser, scripture, wavlake, podcast RSS, ppq, routstr, geocoding, btcmap, social_graph, mempool, cloud_backup, git_native)
├── icons/                # nostrblue-icons: shared SVG icon components (re-exported as crate::components::icons)
├── ui/                   # nostrblue-ui: shared overlay & UI primitives (Modal, Sheet, ConfirmModal, ActionMenu, PopoverBackdrop, FullScreenLoading, Toast, overlay stack, use_stale_guard)
├── core/                 # nostrblue-core: shared Nostr runtime foundation (nostr_client + ephemeral RPC, adaptive relay pool, auth_store, privacy_lock, call_store, bolt12_store, pow_queue, user_status_store, publish_queue, ndb, profiles, event_cache, blossom_store, WoT/lists/bookmarks/NWC/CLINK[FOSS]/wallet_balance_cache/settings/theme/i18n/emoji stores, payment coordinator types/port, NIP-19/57/58/84/89/98/A3 utils, core hooks, RoutePath URL constructors, lifecycle hook registries & cross-vertical service ports incl. BtcOnChainPort & CashuBolt12PayPort)
├── shared-ui/            # nostrblue-shared-ui: reusable Nostr UI widgets (UserAvatar, AuthorHeader, ResilientImage, MarkdownEditor, MarkdownToolbar, ArticleContent, SanitizedMarkdown, MediaUploader, BlossomLibraryPicker, EmojiPicker, ReadAloudButton, LightningInvoicePanel, QrCodeSvg, QrScanner, zero-Route ComposerShell & ViewerShell, Shared Reader Kit, NostrEntityEmbedRegistry & RichContent/NostrUriRenderer ports)
├── nests-audio/          # nostrblue-nests-audio: NIP-53 Nests MoQ audio engine (web/mobile JS interop, desktop moq-lite+cpal+opus, Android foreground JNI)
├── faith/                # nostrblue-faith: Faith & Scripture vertical (Bible & Quran readers, search, journal, highlights, audio via PlaybackCommandPort, VerseCardModal; feature `scripture`)
├── ai-chat/              # nostrblue-ai-chat: AI Chat vertical (`/ai-chat`, QuickAiDrawer, PPQ/Routstr/BYOK/MCP settings, Nostr & MCP tools, encrypted provider/chat persistence; feature `ai_chat`; BYOK-only on `playstore`)
├── shop/                 # nostrblue-shop: Decentralized Marketplace vertical (NIP-99, Event Markets, read-only NIP-15, multi-asset checkout & seller studio via ShopWalletSettlementPort; feature `marketplace`; zero wallet crate deps)
├── knowledge-base/       # nostrblue-knowledge-base: Knowledge Base vertical (NIP-23 Articles, NIP-54 Wiki, NKBIP-01/08 Publications, NKBIP-03 Citations, NKBIP-04 Directories, semantic embeddings, and 8-family `/nips` Protocol Specs directory via EngagementPort & shared-ui ports)
├── audio/                # nostrblue-audio: Audio vertical (Music, Podcasts 2.0, Radio, persistent player, V4V streaming/boosts, and unified offline media downloads; `podcasts`, `android_auto`, `mobile_platform`)
├── code/                 # nostrblue-code: Decentralized Git Code Hosting vertical (NIP-34 repos, issues, PRs, reviews, discussions, bounties, NIP-C0 snippets, GRASP, Pages; owns native `git2` dep; feature `code_hosting`)
├── mostro-ui/            # nostrblue-mostro-ui: Mostro P2P Exchange UI vertical (`/mostro`, `/settings/mostro`, P2P orders, encrypted trade chat, disputes, daemon health, deep links; zero wallet crate deps; feature `mostro`; 100% excluded from `playstore`)
├── video-live/           # nostrblue-video-live: Video, Verts & NIP-53 Live Streaming vertical (`/videos`, `/videos/verts`, `/videos/live`, video/live composers, `LiveMiniPlayer`, `VideoCard`, `LiveStreamViewer`, `live_store`, `video_store`)
├── social-spaces/        # nostrblue-social-spaces: NIP-72 Communities, NIP-29 Relay Groups, NIP-28 Public Chats & Topics vertical (`/chats`, `/communities`, `/groups`, `/topics`, `CommunityViewer`, `ChannelChat`, `GroupQueryPort`, `channel_store`, `community_store`, `group_store`, `pinned_communities`, `topic_store`, `topic_draft_store`)
├── events-places/        # nostrblue-events-places: NIP-52 Calendar Events, Places, DeFlock & Maps vertical (`/events`, `/calendar`, `/maps`, `/places`, `/deflock`, `MapCanvas`/`MiniMap`, `CalendarEventViewer`, `PlaceViewer`, `calendar_store`, `places_store`, `deflock_store`, `downloads::maps`, `trip_companion_store`, `ics`; sub-feature `places`)
├── wallets-ui/           # nostrblue-wallets-ui: Unified /wallet multi-currency hub (Portfolio, grouped BTC [On-Chain SegWit+NIP-BC/Spark/Cashu/NWC/CLINK/Move], BCH, Scruple, Universal QR, shared workspaces/modals; legacy /cashuwallet, /scruplewallet, /sparkwallet, /bchwallet redirect here via src/routes/redirects.rs), stores/{btc,cashu,scruple,spark,bch}, services/payments/rails/{btc_onchain,cashu,scruple_*,spark,bch_onchain}; talks to lazy Web Worker sidecars on `web` and native engines on `*_native`; 100% excluded from `playstore`
└── weather/              # nostrblue-weather: Weather vertical (OpenMeteo, NWS alerts, RainViewer radar, stores, components, routes)

src/
├── main.rs               # Entry point: feature gating, lifecycle wiring, service init, Router<Route>, re-exports nostrblue_platform & nostrblue_core
├── lifecycle_wiring.rs   # Boot-time registration of root hooks, payment coordinator backend, emoji asset URLs, and RichContent/NostrUriRenderer ports
├── components/           # Root app components + transparent re-exports from crates/{icons,ui,shared-ui}
├── routes/               # 230+ routes (route_enum.rs, layout.rs, sidebar.rs, app_directory.rs, home/, welcome/, code/, shop/, music/, video/, settings/, ...)
├── stores/               # App-level & not-yet-extracted vertical stores + account_reset.rs + transparent re-exports from crates/core
├── services/             # App-level domain services (aggregation, git_hosting, payment rails, search, sync, ...) + re-exports from crates/core & vertical crates
├── hooks/                # App-level hooks + transparent re-exports from crates/core
├── utils/                # Helpers + SDK-coupled NIP implementations (re-exports nostrblue-protocol & nostrblue-core)
└── js/                   # Web Worker sources bundled by esbuild (`git-worker.js`, `scruple-worker.js`, `spark-worker.js`, `qr-worker.js`, `marmot-worker.js`, `bch-worker.js`, `btc-worker.js`, `cashu-worker.js`); plus dynamic `public/webrtc-call.js`

android/
├── AndroidManifest.xml   # Base Android manifest with flavor merge markers
├── MainActivity.kt       # Base Activity & JNI bridge (delegates to CloudAuthBridge, AutoMediaBridge, PushBridge, OriginGuardedWebChromeClient)
├── kotlin/               # Shared Android Kotlin (MediaPlaybackService, NativeAudioBridge, HealthConnectBridge, NotificationRelayService + Boot/Action/CatchUp, BiometricLockHelper, CallForegroundService, NestForegroundService, TextToSpeechBridge)
├── flavors/mobile/       # FOSS APK overlay (com.nostr.blue.foss, zero GMS, Browser PKCE OAuth, UnifiedPushBridge, payment URI queries)
├── flavors/playstore/    # Play Store AAB overlay (com.nostr.blue, GMS CredentialManager, FcmPushBridge, Android Auto, zero crypto URI queries)
├── res/ & prebuilt/      # Shared launcher resources & 16 KB-aligned OpenSSL prebuilts
└── proguard-rules.pro
```

---

## 3. Feature Areas & Route Map

| Feature | Route Prefix | Key Paths |
|---|---|---|
| Home Feed / Welcome | `/`, `/welcome` | `routes/home/`, `routes/welcome/`, `components/note_card.rs` |
| Explore / Search / Trending | `/explore`, `/search`, `/trending` | `services/search/`, `crates/services-api/src/{brainstorm.rs,query_parser.rs}` |
| Notifications | `/notifications` | `routes/notifications/`, `stores/ui/notifications.rs` |
| DMs, MLS Groups & WebRTC Calls (NIP-17 / NIP-EE / NIP-AC) | `/dms` | `stores/social/dms/`, `stores/social/marmot_store/`, `crates/{marmot,marmot-ui}/`, `crates/core/src/stores/call_store.rs`, `public/webrtc-call.js` |
| Channels / Communities / Groups / Topics | `/chats`, `/communities`, `/groups`, `/topics` | `crates/social-spaces/` (`routes/{chats,community,groups,topics}/`, `components/{chat,community,groups,topic,viewers}/`, `stores/{channel_store,community_store,group_store,pinned_communities,topic_store,topic_draft_store}`) |
| Notes / Articles / Publications / Citations | `/note/:id`, `/articles`, `/publications`, `/publications/new?:edit`, `/publications/search?:query`, `/citations` | `components/note_card.rs`, `crates/knowledge-base/` (`routes/{articles,citations}`, `components/{article_card,publication,citation,viewers}`, `stores/{article_progress,publication_store,citation_store,directory_store,embedding_store}`) |
| Videos / Verts / Live Streams | `/videos`, `/videos/verts`, `/videos/live` | `crates/video-live/` (`routes/`, `components/{video,live,video_card,video_composer_form,viewers}/`, `stores/{live_store,video_store}`) |
| Music / Podcasts (`podcasts`) / Radio | `/music`, `/podcast`, `/radio` | `crates/audio/` (`routes/{music,podcast,radio}/`, `components/{music,podcast,downloads,viewers}/`, `stores/{audio,downloads}/`, `services/{podcasts,music_explore}`, `utils/audio/{radio,v4v_payment}`) |
| Nests (NIP-53, `nests`) | `/nests` | `routes/nests/`, `components/nests/`, `crates/nests-audio/` |
| Code Hosting (NIP-34, `code_hosting`) | `/code` | `crates/code/` (`routes/code/`, `components/{code,viewers}/`, `services/{git_hosting,git_worker,pages}`, `stores/{code_store,grasp_servers}`, `utils/{nip34,nip5a,permissions}`, `hooks/use_code_*`) |
| Marketplace (NIP-99, Event Markets, read-only NIP-15, `marketplace`) | `/marketplace`, `/marketplace/{merchants,store/:npub,events,collections,legacy}` | `crates/shop/` (`routes/`, `components/`, `stores/{shop_store,shop_database}`), `crates/core/src/utils/nips/nip99.rs`, `crates/protocol/src/nips/{nip15,nip99_commerce}.rs` |
| P2P Exchange (`mostro`) | `/mostro`, `/settings/mostro` | `crates/mostro-ui/` (`routes/`, `components/`, `stores/`, `services/`, `hooks/`), `crates/mostro/` (pure 0-Dioxus protocol) |
| Wiki / Recipes / Pinboards | `/wiki`, `/wiki/new?:edit&:fork&:topic`, `/recipes`, `/pinboards` | `crates/knowledge-base/` (`routes/wiki/`, `components/wiki/`, `stores/wiki_store.rs`), `routes/{recipes,pin}/` |
| Events / Calendar / Maps / Places (`places`) / DeFlock | `/events`, `/calendar`, `/maps`, `/places`, `/deflock` | `crates/events-places/` (`routes/{events,maps,places,deflock}/`, `components/{calendar,map,places,deflock,viewers}/`, `stores/{calendar_store,places_store,deflock_store,map_cache,downloads/maps,trip_companion_store}`, `services/{places,places_directory,btcmap_account,deflock}`, `utils/ics`) |
| Photos / Stories / Voice / Polls / Workouts | `/photos`, `/story/new`, `/voicemessages`, `/polls`, `/workouts` | `components/{stories,voice,poll,workout}/` |
| Games / Chess (`chess` only gates chess routes) | `/games`, `/games/view/:naddr`, `/games/submit`, `/games/chess` | `routes/games/`, `stores/games/`, `crates/protocol/src/games.rs`, `crates/chess/` |
| NIP-5A Sites & NIP-5D Napplets | `/sites`, `/sites/new`, `/sites/open/:address` | `routes/sites/`, `stores/nsite/`, `services/nsite/`, `crates/protocol/src/nsite.rs`, `public/{sw,nsite-shim,nsite-host-bridge}.js` |
| Blossom Media Storage (BUD-01–BUD-13 + Local Cache) | `/blossom` | `routes/blossom/`, `stores/media/blossom_store/`, `components/{blossom_server_manager,blossom_library_picker,blossom_payment_modal}.rs`, `routes/settings/settings_media.rs` |
| Bible & Quran (`scripture`) | `/faith`, `/faith/bible`, `/faith/quran` | `crates/faith/` (`stores/{faith,bible,quran}_store`, `components/scripture/`, `routes/`) |
| Weather (`weather`) / Places & Maps (`places`) | `/weather`, `/places` | `crates/weather/`, `routes/places/`, `components/map/` |
| AI Chat & MCP (`ai_chat`) | `/ai-chat` | `crates/ai-chat/` (`routes/`, `components/`, `services/{ai_chat,ai_tools}.rs`, `stores/`) |
| Attestations & Trusted Lists | `/attestations` | `routes/attestations.rs`, `components/attestations/`, `stores/social/attestation_store.rs` |
| Unified Wallet Hub, Dual BTC L1, CLINK & Payments | `/wallet`, `/settings/payments` (legacy redirects: `/sparkwallet`, `/cashuwallet`, `/bchwallet`, `/scruplewallet`) | `crates/wallets-ui/src/{routes/wallet_hub/,components/{wallet_shared,btc,spark,cashu,nwc,clink,bch,scruple}/,stores/}`, `crates/core/src/{stores/{nwc_store,bolt12_store,clink_store,wallet_balance_cache}.rs,services/payments/}`, `crates/protocol/src/{wallet_keys,wallet_uri,nips/{clink,nip_b1,nip_bc}}.rs`, `src/routes/{redirects.rs,settings/settings_payments.rs}` |
| Badges / Packs / Citations / Highlights / Zap Goals / Bookmarks | `/badges`, `/packs`, `/citations`, `/highlights`, `/zapgoals`, `/webbookmarks` | `routes/`, `stores/` |
| Profile / Settings / NIPs Browser | `/profile/:pubkey`, `/settings`, `/nips`, `/nips/new?:edit` | `components/viewers/profile/`, `routes/settings/`, `crates/knowledge-base/src/routes/nips/` |

---

## 4. Cargo Feature & Capability Flags

Defined in root `Cargo.toml` and propagated to workspace crates:

| Feature | Enables | Purpose |
|---|---|---|
| `web` (default, with `full`) | `dioxus/web`, `nostr-sqlite`, WASM crates, `external_payment_uris`, `cashu`, `scruple` | Browser WASM build (STARK prover lazy-loaded in Worker) |
| `desktop` | `full`, `dioxus/desktop`, `native`, `native_audio`, `cashu_native`, `scruple_native` | Linux desktop AppImage |
| `mobile` | `full`, `dioxus/mobile`, `native`, `mobile_platform`, `cashu`, `cashu_native`, `scruple`, `scruple_native` | FOSS / GitHub / Zapstore APK (`com.nostr.blue.foss`, **zero Play Services**) |
| `playstore` | `playstore_verticals`, `dioxus/mobile`, `native`, `mobile_platform`, `play_services`, `android_auto` | Google Play AAB (`com.nostr.blue`, **no Cashu, no Scruple, no Mostro, no in-app digital top-ups, no crypto URI intents**) |
| `playstore_verticals` | `marketplace`, `code_hosting`, `scripture`, `ai_chat`, `chess`, `weather`, `places`, `podcasts`, `nests` | Play-Store-compliant vertical set |
| `full` | `playstore_verticals`, `mostro`, `scruple`, `direct_digital_payments`, `external_payment_uris` | Complete vertical + direct-payment bundle |
| `play_services` / `android_auto` | Capability flags on `nostrblue-platform` / `nostrblue-services-api` | Gate Google Play Services & Android Auto hooks |
| `direct_digital_payments` | Capability flag | Gates in-app AI credit top-ups (PPQ/Routstr Lightning & Cashu); OFF on `playstore` (BYOK-only) |
| `external_payment_uris` | Capability flag on `nostrblue-platform` | Gates `lightning:` / `bitcoin:` / `cashu:` / `payto:` / `scruple:` / `scash:` OS URI handoff; OFF on `playstore` (NWC + QR/copy) |
| `btc` / `btc_native` | `nostrblue-wallets-ui/btc` (+ `nostrblue-btc` on native; lazy `/btc-worker.js` on Web) | Opt-in Dual On-Chain Bitcoin L1 wallet (BIP-84 Native SegWit default + NIP-BC Taproot + BIP-352 Silent Payments); **OFF** on `playstore` |
| `cashu` / `cashu_native` | `nostrblue-wallets-ui/cashu`, `nostrblue-protocol/cashu` (+ `nostrblue-cashu-engine/native` / `cdk-redb` on native; lazy `/cashu-worker.js` on Web) | Cashu ecash wallet (`cdk-sqlite` is never used due to `links = "sqlite3"` conflict with `rusqlite 0.38`); **OFF** on `playstore` |
| `scruple` / `scruple_native` | `nostrblue-wallets-ui/scruple` (+ `nostrblue-scruple/native-prover` on native; unified lazy `/scruple-worker.js` on Web) | Opt-in Scruple dual-layer wallet (SIP-0002 eCash + SQIsign L1); **OFF** on `playstore` |
| `bch` / `bch_native` | `nostrblue-wallets-ui/bch` (+ `nostrblue-bch` on native; lazy `/bch-worker.js` on Web) | Opt-in Bitcoin Cash BIP-44 L1 wallet; **OFF** on `playstore` |
| `spark` / `spark_native` | `nostrblue-wallets-ui/spark` (+ `nostrblue-spark/native` on native; lazy `/spark-worker.js` on Web) | Opt-in self-custodial Spark Bitcoin Lightning wallet; **OFF** on `playstore` |
| `native` | `nostr-ndb`, `rusqlite`, `nostr-gossip-sqlite`, `tokio` MT, `rustls` | Shared native backend |
| `wasm_split` | `dep:wasm-splitter` | Enables coarse vertical WASM splitting (`dx build --release --wasm-split --features wasm_split`); zero-overhead synchronous direct calls when OFF (`dx serve`, native, Android) |
| `e2e` | `?e2e_relay=ws://127.0.0.1:<port>` override | E2E harness only — **never** enabled in production builds |

> **Rule**: Never gate shared Android code on `#[cfg(feature = "mobile")]` — always use `#[cfg(feature = "mobile_platform")]` (shared Android) or a capability flag (`play_services`, `android_auto`, `cashu`, `mostro`, `direct_digital_payments`, `external_payment_uris`). Enforced by `tests/source_hygiene.rs` (`no_direct_mobile_feature_cfg`).

---

## 5. Key UI, State & Hook Patterns

### Reusable Cards, Menus & Viewers

| You need… | Use | Note |
|---|---|---|
| Author avatar | `UserAvatar { picture, name, class, disc_class }` | Only http(s) URLs load; fallback disc with initial |
| Card author row | `AuthorHeader { pubkey, name, picture, subtitle?, .. }` | `children` is the right-hand slot |
| NIP-36 media warning | `SensitiveGuard { reason, children }` | Single implementation |
| Hide muted/blocked post | `use_content_filter` + `HiddenPostBanner` | Uses `use_mute_block_cache` first |
| 3-dot action menu | `ActionMenuTrigger` / `ActionMenuPanel`, `use_follow_action` | ARIA roles; Escape + outside click close |
| Music/Podcast cards | `TrackCard`, `ExploreTrackCard`, `AlbumCard { layout }`, `ArtistCard { layout }` | Unified layout enum |
| Viewer header / shell | `ViewerHeader`, `ViewerShell`, `ADDRESS_CUSTOM_HEADER_ACTIVE` | Client gate, spinner, error, not-found handled; `AddressViewer` suppresses duplicate mobile headers for routed viewers (incl. standalone `30041` sections & `30045` directories) |
| Shared Reader Kit | `ArticleDisplayModal` (`show_reading_flow`), `ArticleTocList`, `ArticleSelectionToolbar`, `RenderedArticle` | Unified Djot/AsciiDoc/Markdown reader settings, outline rail, NIP-84 highlights, and NBIP-03 synced `PublicationReadingFlow` |
| Crash-safe Composer Drafts | `LocalDraftStore` + `nip37_drafts` (`kind 31234`) | Synchronous local autosave + opt-in NIP-44 encrypted cloud drafts across `/nips/new`, `/wiki/new`, `/publications/new`, and `/articles/new` |
| Event comments | `use_comment_thread` + `CommentThreadSection` | Live subscription + count |
| Click inside card button | `platform::dom::target_matches(event, CONTROL_IN_CARD_SELECTOR)` | Card root carries `data-card-root` |
| Icons | `crate::components::icons::*` (`crates/icons/`) | SVG components only; avoid raw emojis in shell chrome |

### Overlays (`Modal`, `Sheet`, `PopoverBackdrop`)

All blocking dialogs and non-modal click-catchers live in `crates/ui/` (re-exported via `crate::components`) — **never** hand-roll a raw `fixed inset-0` overlay (`tests/source_hygiene.rs: no_raw_fixed_inset_overlay`):

- **`Modal`**: Centered dialog (`size: ModalSize::*`, optional `anchor: ModalAnchor::Top`). A modal never closes itself — `Escape`, backdrop, and header close invoke `on_close`, where the caller unmounts or sets `open` to `false`. Always provide `DialogTitle`, `title:`, or `label:`. Never pass a `z-*` class (stacking is automatic).
- **`Sheet`**: Edge-sliding drawer (`SheetContent { side: SheetSide::Bottom/Left/Right, … }`, `SheetTitle`, `SheetDescription`).
- **`PopoverBackdrop`**: Click-outside + `Escape` scrim for non-modal popovers (`All Apps`, create launcher, emoji/reaction pickers).
- **`FullScreenLoading`**: Full-viewport loading screen.

### Routes

Every route belongs to exactly one `Section` in `Route::section()` (`src/routes/route_enum.rs`) with no wildcard catch-all. `is_wide_layout()`, `fallback_route()`, `NavLink` active highlighting, and the global `+` context-aware keystone all derive from `Route::section()`. Pure redirects (`/:address`) live in `src/routes/redirects.rs`.

### Reactive State

- **Local**: `use_signal(|| value)`
- **Global scalar / small struct**: `GlobalSignal<T>` or `GlobalStore<T>` (`#[derive(Store)]`, e.g., `SETTINGS`, `RELAY_POOL`, `PUBLISH_QUEUE`) for fine-grained field lenses.
- **Global entity maps (O(1) per-key)**: **NEVER** put a `HashMap`, `BTreeMap`, or `LruCache` inside a `GlobalSignal` (every write broadcasts to all mounted cards). Use `GlobalEntityStore<K, V>` (`stores/entity_store.rs`, e.g., `PROFILE_REGISTRY`, `ATTESTATIONS_BY_TARGET`, `EDIT_REGISTRY`, `event_cache::NOTES`) for reactive lookups and `LazyLock<Mutex<LruCache<K, V>>>` for non-reactive caches.

### Hooks (`use_stale_guard`, `use_paginated_feed`)

- **`use_stale_guard()`**: Whenever an async fetch can settle after a newer request (route param change, modal load, search debounce), bump `let stamp = stale.bump();` and bail if `stale.is_stale(stamp)`. Never declare hand-rolled `request_gen`/`fetch_generation` signals (enforced by `source_hygiene.rs: a_stale_guard_is_use_stale_guard`).
- **`use_paginated_feed` / `use_paginated_feed_with_mode`**: Canonical chronological feed hook owning the readiness triple-gate, account & `client_generation()` reloads, `FeedPage::keep_painted` offline fallback, stale guard, dedup append, infinite-scroll sentinel (`PagingMode::Manual` for button paging), and `LoadMoreNotice` retries.
- **Home feed teardown**: Uses `Live::take` (`routes/home/mod.rs`) with `Keep::EPOCH`, `Keep::REKEY`, or `Keep::NOTHING`.

### Platform Abstraction & Clocks

`crates/platform/src/` (re-exported as `crate::platform`) owns all platform backends and routes outbound HTTP through native SOCKS5/Tor proxy when active (`platform::http::http_client()`, failing closed when `is_full_proxy_active()`).
- **Clock & Timezones**: Always use `platform::timestamp::{now_secs, now_millis}` or `universal_time::Instant` — never `std::time` / `chrono::Utc::now` / `Timestamp::now` (panics on `wasm32`, enforced by `no_std_clock_outside_the_sanctioned_sites`). Always use `platform::timezone` (`is_valid_timezone`, `all_timezones`, `offset_secs_at`, `local_to_utc_timestamp`, `timezone_abbrev`) — backed by browser `Intl.DateTimeFormat` on `wasm32` and `chrono-tz` on native — instead of adding `chrono-tz` to Web WASM.
- **Web Images & QR**: On `wasm32`, image decoding, EXIF orientation, resizing, cropping, RGBA thumbnail extraction, and JPEG/PNG encoding go through `platform::web_image` (`createImageBitmap` + `HTMLCanvasElement`), and QR scanning uses native `BarcodeDetector` with lazy `/qr-worker.js` (`crates/qr-wasm`) fallback on Firefox/Safari. Keep `image` and `rqrr` native-only (`not(target_arch = "wasm32")`).
- **Compact Sorting**: Prefer `nostrblue_protocol::CompactSortExt` (`sort_compact_by` / `sort_compact_by_key`) in UI/store code instead of raw `slice::sort_by` / `slice::sort_by_key`, collapsing hundreds of per-`(T, Closure)` `core::slice::sort::stable` WASM monomorphizations into one `usize` permutation sort.
- **Timers**: Always use `platform::timer::{sleep, sleep_ms}`.
- **Storage**: Always use `platform::storage::{get, get_string, set, set_string, delete}`.
- **Detached tasks / `use_drop`**: Never call scope-bound `spawn` inside `use_drop` — use `platform::spawn::spawn_forever_catch_unwind` (or pure sync signal resets). Use `use_drop` (not deprecated `use_on_unmount`).
- **Dioxus 0.7 async & signal rules**: In non-render async store functions and `onclick` closures, use `.peek()` or atomic `std::mem::replace(&mut *sig.write(), ...)` instead of `.read().clone()`, and never hold signal guards across `.await` (`AlreadyBorrowed`). Do not wrap non-idempotent mutations (like Google Drive uploads) in `dioxus-hooks` `use_action` because re-invocation cancels the in-flight task. For heavy synchronous crypto (e.g., NIP-49 scrypt), transition to a `Working` state first, yield a paint frame on WASM (`platform::timer::sleep_ms(0).await`), and use `tokio::task::spawn_blocking` on native.
- **Target vs feature**: Gate on `target_arch = "wasm32"` when the difference is the compilation target rather than the Cargo feature.

### Zaps & Invoices

- **Zap totals**: Always come from `services::aggregation` (which verifies every kind-9735 receipt via `utils::nips::nip57_verify::verify_zap_receipt`, kind-9736 BOLT12 proofs via `nostrblue_protocol::nips::nip_b1::Bolt12ProofVerifier`, and opt-in kind-8333 on-chain zaps via `OnchainZapVerifier`). Never parse satoshis directly out of a receipt's `description` JSON (`zap_receipts_are_matched_only_by_the_verifier`).
- **BOLT11 invoices**: Always validate via `utils::bolt11::validate_invoice(pr, InvoiceExpectation)` (`for_sats` / `for_zap`) before displaying or paying.

### Lazy Web Worker Sidecars (`crates/*-wasm/`)

On Web WASM (`target_arch = "wasm32"`), all 7 heavy crypto/wallet/QR engines run in standalone excluded crates (`crates/{cashu,scruple,spark,marmot,bch,btc,qr}-wasm`) built into `public/<name>-sdk/` with a content-hash `version.json` and an esbuild-bundled worker shim `src/js/<name>-worker.js` → `public/<name>-worker.js` (registered in `ROOT_NETWORK_FIRST` and `isBuildArtifact` in `public/sw.js`). WebRTC call media (`public/webrtc-call.js`) is also loaded lazily on first call. Because browser NIP-07 extensions (`window.nostr`) are inaccessible inside Web Workers, the **main thread** retains lightweight Nostr event signing/NIP-44 encryption/relay subscriptions and Dioxus signals, while each **Worker** lazily loads pure crypto engines, mint/Electrum/Esplora HTTP/WS connectors, and Worker-scoped IndexedDB state on first use. Native builds (`desktop`, `mobile`) call the corresponding workspace engine crates (`nostrblue-cashu-engine`, `nostrblue-btc`, `nostrblue-scruple`, `nostrblue-spark`, `nostrblue-bch`, `nostrblue-marmot`) in-process without a Worker.

### Progressive Coarse Vertical WASM Splitting (`wasm_split`)

Production Web builds (`npm run build`) pass `--wasm-split --features wasm_split --debug-symbols=false` with **`RUSTFLAGS="-C link-arg=-O0 ..."`** (set `RAYON_NUM_THREADS=4` on constrained-RAM hosts to bound `wasm-opt` peak memory), splitting 18 coarse vertical chunks out of the first-visit `main.wasm` (`~8.15 MiB` gzip vs `19.45 MiB` baseline):

- **Direct `wasm-splitter 0.7.10` dependency (never `dioxus/wasm-split`)**: Enabling `dioxus/wasm-split` would activate `dioxus-config-macros/wasm-split` and emit ~275 per-route micro-chunks. Instead, `src/components/lazy_vertical.rs` exposes `define_vertical_loader!` + `LazyVerticalBoundary`, defining **one** coarse `wasm_splitter::lazy_loader!` entry point per vertical (`src/routes/*_split.rs`):
  - `ai_chat`, `audio`, `code`, `events_places`, `faith`, `games_chess`, `kb` (`knowledge_base`), `marmot` (Marmot MLS + DMs + `ActiveCallOverlay`), `mostro`, `nests_sites_dvm`, `recipes_tools` (Recipes, Pinboards, Bookmarks, Lists, PhotoNew, StoryNew), `settings_ops` (Settings sub-pages incl. `SettingsAi`), `shop`, `social_spaces`, `video_live`, `wallets`, `weather`, and `welcome`.
  - Separating `welcome` from other deferred chunks ensures signed-out first-time visitors redirected `/` → `/welcome` only download the lightweight onboarding chunk, while returning signed-in visitors pay zero bytes for onboarding.
  - On native builds (`desktop`, `mobile`, `playstore`) and non-split dev builds (`dx serve`), `define_vertical_loader!` compiles to a direct synchronous function pointer with zero `__wasm_split.js` import.
- **Zero-leakage call-graph rules**: `wasm-split-cli` partitions functions by static reachability from `main`. A single static reference from `main.rs`, `Layout`, `AppWatchers`, `lifecycle_wiring.rs`, `user_prefs`, or `account_reset.rs` back into a vertical pulls that entire vertical into `main.wasm`. Keep all cross-vertical wiring behind lazy ports and lightweight mirror signals in `crates/core/src/lifecycle.rs` and `src/stores/account_reset.rs`:
  - `VerticalPrefsAdapter` (NIP-78 prefs read/apply/migrate without linking vertical stores into `user_prefs`).
  - Lazy service ports (`MostroRuntimePort`, `AiClientPort`, `GroupQueryPort`, `PlaybackCommandPort`, `CashuEcashPort`, `BtcOnChainPort`, `CashuBolt12PayPort`, `MarmotUiPort`, `ShopWalletSettlementPort`).
  - Dynamic cleanup hooks (`register_vertical_signal_reset_hook`, `register_vertical_trim_hook`, `register_vertical_legacy_sync_hook`) registered when a vertical chunk initializes.
  - Lightweight shell mirror signals (`CART_DRAWER_OPEN`, `LIVE_MINI_PLAYER_ACTIVE`, `AUDIO_PLAYER_CHROME`, `MOSTRO_ACTIVATED` / `MOSTRO_UNREAD_TOTAL` / `MOSTRO_HAS_BLOCKERS`, `NEST_ROOM_ACTIVE`, `CALL_STATE`) so `Layout` only mounts lazy vertical overlays/chrome when active.
  - Enforced automatically in CI & deploy by `WASM_REQUIRE_SPLIT=1 ./scripts/check-wasm-size.sh` (per-chunk raw byte floors across all 18 chunks + zero forbidden vertical literals in `main.wasm`).
- **Mandatory `-C link-arg=-O0` on split release builds**: `wasm-ld`'s default optimization level runs `SHF_MERGE | SHF_STRINGS` suffix tail-merging across `.rodata` constants (including NUL-terminated Dioxus `Template` `node_paths` arrays), causing overlapping `DataSymbol` byte ranges between `main` and split chunks that corrupt live `main` templates when `wasm-split-cli` zeroes unused data. `-C link-arg=-O0` disables only linker `.rodata` tail-merging while keeping single-segment merging, LLVM `opt-level = "z"` + full LTO, and `wasm-opt -Oz` intact.
- **Service Worker retention (`public/sw.js`)**: `discoverActiveAssets()` matches `/./assets/module_*.wasm` and `/./assets/chunk_*.wasm` from `__wasm_split.js` and normalizes `/./assets/` → `/assets/` so cached split chunks survive SW activation without eagerly precaching unvisited verticals.

### Nests (NIP-53 Audio), Desktop WebRTC & Feed Caching

- **Nests**: MoQ audio engine in `crates/nests-audio/` (`nests` feature): Web (`public/moq-nest.js` WebTransport), Android (WebView + `NestForegroundService.kt` with `AudioFocusRequest`, wake lock, Bluetooth/headset logging, and Wi-Fi↔cellular QUIC handover bus), Desktop (`moq-lite` + `cpal` + `opus` under `native_audio`).
- **WebRTC Calls (NIP-AC)**: Dynamic `public/webrtc-call.js` engine mediated on Linux Desktop via WebKitGTK `v2_38` `permission-request` (`UserMediaPermissionRequest`) and on Android via delegating `OriginGuardedWebChromeClient` + `CallForegroundService.kt`.
- **Feed caching**: `stores/feed_cache.rs` + `stores/feed_cache_db.rs` provide IndexedDB-backed feed caching with optimistic inserts, network merge, and LRU eviction (5000 items).
