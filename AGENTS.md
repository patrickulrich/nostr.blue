# nostr.blue Agent Guidelines

Compact, always-loaded rulebook and navigation index for `nostr.blue` (Rust Edition 2024 + Dioxus 0.7 + `nostr-sdk` 0.45 + CDK 0.18 + TailwindCSS 4 across Web WASM, Linux Desktop, FOSS Android APK, and Google Play AAB).

> **Why this file is compact**: Detailed deep-dives live under [`docs/guide/`](docs/guide/) and [`docs/ui-design-system.md`](docs/ui-design-system.md) so this entrypoint never truncates in context windows. Open the relevant guide below before modifying a subsystem.

---

## Where to Look

| When working on… | Read first | Key source anchors |
|---|---|---|
| Visual style, scrollbars, `+` create launcher, `Fast Pass`, responsive shell, **marketplace** | [`docs/ui-design-system.md`](docs/ui-design-system.md) | `tailwind.css`, `src/routes/{layout,sidebar,app_directory}.rs`, `src/routes/shop/` |
| **Payments, `/wallet` hub, Dual BTC L1 (BIP-84 + NIP-BC), NIP-B1 BOLT12, CLINK, NWC, 24-word Funding Key, Cashu, Spark, BCH, Scruple, & Wallet Rust API** | [`docs/guide/payments-and-wallets.md`](docs/guide/payments-and-wallets.md), [`docs/guide/wallet-api-reference.md`](docs/guide/wallet-api-reference.md) | `crates/protocol/src/{wallet_keys,wallet_uri,cashu_types,nips/{clink,bch_tips,bch_uri,bolt12,nip_b1,nip_bc,cashu_req,cashu_ur,spark_uri,scruple_tips,scruple_uri}}.rs`, `crates/core/src/{stores/{onboarding_keys,nwc_store,bolt12_store,clink_store,wallet_balance_cache}.rs,services/payments/}`, `crates/{cashu-engine,btc,bch,scruple,spark,wallets-ui}/`, `crates/{cashu,btc,bch,scruple,spark}-wasm/`, `src/services/payments/`, `src/routes/settings/settings_payments.rs` |
| Crates, routes, feature flags, components, overlays (`Modal`/`Sheet`), hooks, state, Privacy Lock, NIP-AC Calls, **29-crate workspace layering, 7 lazy Web Worker sidecars & 18 coarse `wasm-split` vertical chunks** | [`docs/guide/architecture.md`](docs/guide/architecture.md) | `Cargo.toml`, `crates/{core,shared-ui,ui,cashu-engine,btc,faith,ai-chat,shop,knowledge-base,audio,code,marmot-ui,mostro-ui,video-live,social-spaces,events-places,wallets-ui,weather}/`, `crates/{cashu,scruple,spark,marmot,bch,btc,qr}-wasm/`, `public/webrtc-call.js`, `src/components/lazy_vertical.rs`, `src/routes/{route_enum,*_split}.rs`, `src/lifecycle_wiring.rs`, `src/hooks/` |
| `nostr-sdk` 0.45 fetches, subscriptions, adaptive relays, NIP-43/45/86, NIP-AC calls, push (`3079–3083`/MIP-05), indexers, signer gating, NIP-78 blobs, NIPs | [`docs/guide/nostr-sdk-and-relays.md`](docs/guide/nostr-sdk-and-relays.md) | `crates/core/src/stores/{nostr_client,relay,publish_queue,call_store,privacy_lock}/`, `crates/protocol/src/nips/{nip43,nip86,nip_ac,nip_push}.rs`, `src/stores/{user_prefs,account_reset}/`, `clippy.toml` |
| Android `mobile` (FOSS APK) vs `playstore` (Play AAB), Kotlin/Gradle flavors, GMS isolation, Zapstore | [`docs/guide/android-variants.md`](docs/guide/android-variants.md) | `android/`, `android/flavors/{mobile,playstore}/`, `scripts/{build-android,google-play,verify-android-variants}.sh` |
| Knowledge Base (`/nips`, `/wiki`, `/publications`, `/citations`), **NBIPs**, **NKBIPs**, 3-format markup (`Djot`/`AsciiDoc`/`Markdown`), local spec archive | [`docs/ui-design-system.md`](docs/ui-design-system.md) (§14), [`docs/guide/nkbips.md`](docs/guide/nkbips.md), [`docs/guide/nostr-sdk-and-relays.md`](docs/guide/nostr-sdk-and-relays.md) (§6) | `crates/protocol/src/nips_registry/`, `crates/protocol/src/parsing/{djot,markdown}.rs`, `src/stores/content/{wiki,publication,citation}_store.rs`, `scripts/sync-specs.sh` |
| Tests, `source_hygiene`, Playwright E2E, CI/release jobs, **GitHub Actions RAM/disk/cache budgets**, `wasm-split` builds, branch flow (`up/*` → `release/*` → `main`) | [`docs/guide/testing-and-ci.md`](docs/guide/testing-and-ci.md) | `tests/{source_hygiene,sdk45_semantics}.rs`, `e2e/`, `.github/workflows/{ci,deploy}.yml`, `scripts/{build-web-split,precommit}.sh`, `scripts/ci/` |

---

## Non-Negotiable Rules

### 1. Git & Workflow
- **Always use `git add -A`** before committing (never `git commit -a`, which misses untracked files).
- **Branch promotion flow**: feature/experiment branch → `up/<version>` → `release/<version>` → `main` (auto-deploys). PRs into `release/*` and `main` require a non-empty changelog at `public/docs/changelogs/<version>.md`.
- **No concurrent Cargo builds**: Never run `npm run build` / `dx build` while a background `cargo` check/clippy/test is running (`dx` hides Cargo's lock-wait message and appears hung).

### 2. Verify, Don't Guess
- Reproduce failures before explaining them. Check `/home/patrick/nostr` (SDK `v0.45`) and `/home/patrick/dioxus` rather than guessing API semantics from memory.
- **Validation priority order**: `dx check` / `cargo check` (compile) → `cargo clippy -D warnings` (lint) → `cargo test` (correctness). A failure at any level blocks the next; code that compiles but fails clippy or tests is not done.

### 3. Dependency Licensing (MANDATORY for any new crate in `Cargo.toml`)
This repo ships under **MIT**. Verify the license from the crate's actual `LICENSE`/`COPYING` file or crates.io — **never from memory**:
- **Permissive** (`MIT`, `Apache-2.0`, `BSD`, `ISC`, `MPL-2.0`, `zlib`) → OK.
- **LGPL, or GPL/EPL with a linking/Classpath exception** → WARN; confirm exception text exists and call it out in summary.
- **Stricter than LGPL** (GPL/AGPL without linking exception, SSPL, proprietary) → STRONGLY WARN and STOP; require explicit maintainer approval.

### 4. Repository Naming Rule
Zero third-party client names anywhere in code, comments, identifiers, commit messages, `README.md`, `AGENTS.md`, `public/docs`, or tracked `docs/`. Describe rules by their standard or mechanism ("the NIP-18 quote rule", "a per-relay loading cursor"); protocol wire values (such as `mialuna.story` as a label value) and standards sources are exempt. Enforced automatically by `./scripts/precommit.sh`.

---

## Core Engineering Guardrails (Enforced by Clippy & `tests/source_hygiene.rs`)

1. **Nostr SDK wrappers (`clippy.toml` denials)**: Never call raw `client.fetch_events`, `subscribe`, `stream_events`, `notifications`, or `send_event` outside wrapper modules (`client.fetch_events` is retired even inside wrappers in favor of `nostr_client::streaming` / quorum facade). Use `nostr_client::fetch`, `use_relay_subscription_to` / `subscription_manager`, `nostr_client::streaming`, and `publish_queue::enqueue_builder`.
2. **DISCOVERY-only indexers**: Plain `stream_events()` / `fetch()` cannot reach indexers. Always fetch kind `0`/`10002`/`10050` via `relay::nip65::fetch_events_from_indexers` (or `stores::profiles`) and advertise user discovery events via `relay::nip65::publish_event_to_indexers`.
3. **Signer & relay readiness**: Gate authenticated fetches/subscriptions on `HAS_SIGNER` + `USER_RELAYS_APPLIED` (`relay::wait_for_user_relays`); `auth_store::get_pubkey()` is NOT a readiness signal.
4. **Platform wrappers, clocks, lazy sidecars, `wasm-split` & WASM hygiene**: Always use `platform::storage`, `platform::timer::{sleep, sleep_ms}`, `platform::timestamp::{now_secs, now_millis}` / `universal_time::Instant`, `platform::timezone` (browser `Intl` on Web, `chrono-tz` on native), `platform::web_image` (browser Canvas + native `BarcodeDetector` / lazy `/qr-worker.js` on Web instead of `image`/`rqrr`), `platform::download::{create_object_url, revoke_object_url}`, and `platform::http::http_client()`. Never call `std::time`, `chrono::Utc::now`, `Timestamp::now`, `local_storage`, or `gloo_timers` directly; never re-add `chrono-tz`, `emojis`, `image`, `rqrr`, `cdk`, `cdk-common`, `cashu`, `ciborium`, `lightning`, `openmls`, `k256`, `nostrblue-marmot`, `nostrblue-btc`, `nostrblue-bch`, `nostrblue-scruple`, or `nostrblue-cashu-engine` to main `wasm32` targets (heavy crypto/wallet engines run in 7 lazy Web Worker sidecars under `crates/*-wasm/` on Web, and WebRTC loads lazily via `public/webrtc-call.js`); prefer `nostrblue_protocol::CompactSortExt` (`sort_compact_by` / `sort_compact_by_key`) over raw slice `sort_by`/`sort_by_key` in UI/store code to avoid WASM monomorphization bloat. Production Web builds run `--wasm-split --features wasm_split --debug-symbols=false` with **`RUSTFLAGS="-C link-arg=-O0 ..."`** (required to prevent `wasm-ld` `SHF_MERGE` suffix-merging from corrupting `main.wasm` `.rodata` during unused-data zeroing; always invoke via `npm run build` / `scripts/build-web-split.sh`, which defaults `RAYON_NUM_THREADS=1` with glibc arena/mmap tuning to hold peak RSS at ~7.7 GiB instead of OOMing 16 GiB CI runners or freezing multi-core hosts); keep all 18 coarse vertical chunks (`define_vertical_loader!` + `LazyVerticalBoundary` in `src/routes/*_split.rs`) strictly isolated from `main`/`Layout`/`AppWatchers`/`lifecycle_wiring`/`account_reset` via `crates/core/src/lifecycle.rs` ports, `VerticalPrefsAdapter`, and `register_vertical_*_hook` (verified by `WASM_REQUIRE_SPLIT=1 ./scripts/check-wasm-size.sh`).
5. **UI primitives, `+` launcher, foundation crates & semantic tokens**: Use `Modal`, `Sheet`, `PopoverBackdrop`, `FullScreenLoading` from `crates/ui` (no raw `fixed inset-0`). Reusable Nostr widgets (`UserAvatar`, `AuthorHeader`, `ResilientImage`, `MarkdownEditor`, `ArticleContent`, `MediaUploader`, `EmojiPicker`, `LightningInvoicePanel`, `QrCodeSvg`, `QrScanner`, zero-`Route` `ComposerShell`/`ViewerShell`, Shared Reader Kit, and `NostrEntityEmbedRegistry`) live in `crates/shared-ui`; shared Nostr client/relay/auth/blossom/hooks/route-paths/lifecycle-ports live in `crates/core` (re-exported transparently in root `src/`). Vertical crates navigate via `nostrblue_core::route_paths` (`RoutePath` → `NavigationTarget`) and never depend upward on root `Route`. Use semantic tokens (no hardcoded `dark:bg-gray-800` / `bg-gray-50` / `bg-gray-100` / `text-gray-900` / `border-gray-200` / `border-gray-700`). Never add redundant `+ New` buttons to hub headers when the global `+` Create Launcher already maps that route (preserve empty-state CTAs, scoped sub-resource actions, and `/dms`'s compact inline compose icon). Every route rendering `ComposerShell` must be listed in `Route::is_composer()`. Use `use_stale_guard()` (no hand-rolled counter signals). Never call scope-bound `spawn` in `use_drop` (use `spawn_forever_catch_unwind`).
6. **Reactive state & logout resets**: Never store a `HashMap`/`BTreeMap`/`LruCache` in a `GlobalSignal` — use `GlobalEntityStore<K, V>`. Never mutate and read/peek the same signal in one statement (`AlreadyBorrowed`), and never hold signal guards across `.await`. In non-render async stores and `onclick` handlers, use `.peek()` or atomic `std::mem::replace(&mut *sig.write(), ...)` instead of `.read().clone()`, and never wrap non-idempotent mutations (like cloud uploads) in `use_action` (its re-invocation cancels the in-flight task). Register every new `GlobalSignal`/`Global` in `src/stores/account_reset.rs` (`CLEARED_AT_LOGOUT` or `NOT_CLEARED_AT_LOGOUT`).
7. **Android variant isolation**:
   - Shared Android code gates on `#[cfg(feature = "mobile_platform")]` — **never** `#[cfg(feature = "mobile")]`.
   - `mobile` (`com.nostr.blue.foss`, FOSS/Zapstore APK): full feature parity (`btc`, `cashu`, `spark`, `bch`, `scruple`, `mostro`, `direct_digital_payments`, `external_payment_uris`, `UnifiedPush`), **ZERO** Google Play Services (`play_services` / `android_auto` / `FCM` OFF).
   - `playstore` (`com.nostr.blue`, Google Play AAB): `play_services` + `android_auto` + silent-wake `FCM` + NIP-AC calls ON; `/wallet`, `clink_store`, `CLINK_DEBIT`, `btc`, `btc_native`, `cashu`, `spark`, `bch`, `scruple`, `mostro`, `nostrblue-btc`, `nostrblue-cashu-engine`, `nostrblue-mostro-ui`, `nostrblue-wallets-ui`, `UnifiedPush`, `direct_digital_payments` (BYOK AI only), and `external_payment_uris` (NWC + QR/copy only; gate all `lightning:`/`bitcoin:`/`bitcoincash:`/`cashu:`/`payto:`/`scruple:`/`scash:`/`scruple-ecash:`/`spark:` `href`s and `open_payment_uri` calls behind `#[cfg(feature = "external_payment_uris")]`) OFF.
8. **Zaps & lists**: Verify zap receipts strictly fail-closed via `services::aggregation` (`nip57_verify` for `9735`, `nip_b1::Bolt12ProofVerifier` for `9736`, and opt-in Esplora `OnchainZapVerifier` for `8333`); validate BOLT11 via `utils::bolt11::validate_invoice`; mutate account lists strictly as deltas via `replaceable_publish` / `OptimisticListSync`.
9. **Protocol specs & local archiving**: Never drop unreferenced `.md` files into `assets/docs/nips/` (enforced 1:1 with `SUPPORTED_SPECS` by `test_all_notes_files_exist_and_are_synced_on_disk`). Archive reference-only fragile specs under `docs/specs/`, document unstandardized `nostr.blue` extensions as **NBIPs** (*Nostr Blue Improvement Possibilities*), classify external community specs under `SpecType::Community`, and refresh upstream snapshots via `./scripts/sync-specs.sh`.

---

## Build, Pre-Commit & Test Commands

```bash
# Local dev & production web build (18-step asset pipeline: tailwind, git-worker, scruple/spark/qr/marmot/bch/btc/cashu worker+wasm sidecars, moq, map)
npm ci
npm run dev                         # build:assets + dx serve
npm run build                       # ./scripts/build-web-split.sh (RAYON_NUM_THREADS=1 + glibc tuning + remapped -C link-arg=-O0 wasm-split)

# Tier 0: Fast iteration loop (assets, dx check, naming rule, variant audit, source_hygiene)
./scripts/precommit.sh --fast

# Tier 1: Full pre-commit gate (mandatory before commit/handoff — matches CI)
./scripts/precommit.sh --full
```

If running Tier 1 commands individually:
```bash
npm run build:assets
dx check --platform web
dx check --platform linux --no-default-features --features desktop
./scripts/verify-android-variants.sh --source-only

cargo clippy --workspace --target wasm32-unknown-unknown -- -D warnings
cargo clippy --features wasm_split --target wasm32-unknown-unknown -- -D warnings
cargo clippy --no-default-features --features web --target wasm32-unknown-unknown -- -D warnings
cargo clippy --no-default-features --features desktop --all-targets -- -D warnings
cargo clippy --no-default-features --features mobile -- -D warnings
cargo clippy --no-default-features --features playstore -- -D warnings

cargo test --test source_hygiene
cargo test --workspace
cargo test --no-default-features --features desktop
cargo test --no-default-features --features web
cargo test --no-default-features --features playstore
```

**Conditional gates** (run when touching matching areas — details in [`docs/guide/testing-and-ci.md`](docs/guide/testing-and-ci.md)):
- **UI / routes / onboarding / maps**: `npm run e2e:relay && npm run e2e:build && npm run e2e` (and `npm run e2e:build:split && E2E_WEB_ROOT=target/dx/nostrblue/release/web/public E2E_REQUIRE_SPLIT=1 npm run e2e` when touching split vertical boundaries)
- **New crates / large assets / split boundaries**: `npm run build && WASM_REQUIRE_SPLIT=1 WASM_VERBOSE_AUDIT=1 ./scripts/check-wasm-size.sh ./target/dx/nostrblue/release/web/public` (enforces shared `scripts/wasm-budget.env` ceiling and 18-chunk vertical leakage gate used by both CI and deploy)
- **Android / Kotlin / Gradle**: `./scripts/build-android.sh` + `ANDROID_BUILD_MODE=debug ./scripts/google-play.sh` + `./scripts/verify-android-variants.sh`

> **Note on `dx` banner**: `dioxus-cli 0.7.12` prints a benign `dx and dioxus versions are incompatible` notice against `dioxus 0.7.10` and exits `0`. Always keep `--debug-symbols=false` on release WASM builds.
