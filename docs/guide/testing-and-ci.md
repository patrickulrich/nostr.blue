# Testing, Pre-Commit & CI Promotion Guide

Complete test map, 4-tier validation workflow, branch promotion ladder, and CI performance notes for `nostr.blue`.

---

## 1. Branch Promotion & CI Triggers

Standard maintainer workflow:
`feature / experiment branch` → PR into **`up/<version>`** → PR into **`release/<version>`** → PR into **`main`** (auto-deploys GitHub Pages, Linux AppImage, signed FOSS APK, signed Play Store AAB, GitHub Release, and optional Zapstore publish).

- **`.github/workflows/ci.yml`** runs automatically on PRs targeting `main`, `up/*`, and `release/*`:
  1. `check`: WASM workspace check + clippy (`-D warnings`), `wasm_split` feature clippy (`cargo clippy --features wasm_split --target wasm32-unknown-unknown -- -D warnings`), `cargo check` for all 7 lazy WASM sidecars (`crates/{scruple,spark,qr,marmot,bch,btc,cashu}-wasm`), lean-core WASM check + clippy (`--no-default-features --features web --target wasm32-unknown-unknown`), `./scripts/verify-android-variants.sh --source-only`, and release changelog presence check (`public/docs/changelogs/{version}.md`) on `release/*` and `main` PRs.
  2. `wasm-conformance`: Headless browser (`wasm-bindgen-test` via Chromium or Firefox/`geckodriver`) IndexedDB `WalletDatabase` conformance suite targeted directly at `crates/cashu-engine` (`cargo test -p nostrblue-cashu-engine --no-default-features --features web --target wasm32-unknown-unknown`).
  3. `native-checks`: `dx check --platform linux`, per-crate + root `desktop --all-targets` clippy (including `nostrblue-cashu-engine --no-default-features --features native` and `nostrblue-btc`), `wasm32` clippy, `mobile` clippy, `playstore` clippy, workspace/desktop/host-web/`playstore` test suites (including `tests/sdk45_semantics.rs` and `tests/source_hygiene.rs`). Post-Phase-1B single-process `rustc --test` peak RSS dropped from **15.11 GiB → 7.35 GiB (-51.4%)**, enabling `CARGO_BUILD_JOBS=2` on test-binary compilation.
  4. `android-build`: Builds **both** the FOSS `mobile` debug APK (`com.nostr.blue.foss`) and Play Store dry-run debug AAB (`com.nostr.blue`), auditing both via `./scripts/verify-android-variants.sh`.
  5. `web-e2e`: Builds `examples/e2e_relay.rs` (`MockRelay`) + `web,e2e` bundle and runs the Playwright E2E suite (`e2e/`).
  6. `wasm-size`: Builds all 7 lazy WASM worker sidecars + split release WASM (`RAYON_NUM_THREADS=4 RUSTFLAGS="-C link-arg=-O0 --remap-path-prefix=..." dx build --release --wasm-split --features wasm_split --debug-symbols=false`) and runs `WASM_REQUIRE_SPLIT=1 ./scripts/check-wasm-size.sh`, enforcing BOTH the shared first-visit gzip budget from `scripts/wasm-budget.env` AND the 18-chunk vertical isolation & leakage gate (including the `wallets` chunk backing `/wallet` and `marmot` chunk backing DMs/calls/MLS; **also enforced identically in `.github/workflows/deploy.yml`** so production deploys cannot drift above budget or leak verticals into `main.wasm`).

---

## 2. Four-Tier Validation Ladder

**Validation priority order**: `dx check` / `cargo check` (compile) → `cargo clippy -D warnings` (lint) → `cargo test` (correctness). A failure at any level blocks the next.

### Tier 0 — Fast Iteration Loop (seconds)
```bash
./scripts/precommit.sh --fast
# Or per-crate shortcuts while iterating on lower layers:
cargo test -p nostrblue-protocol --all-features
cargo test -p nostrblue-platform
cargo test -p nostrblue-services-api
cargo test -p nostrblue-core --no-default-features --features "desktop,full,cashu,scruple,bch,spark"
cargo test -p nostrblue-shared-ui --no-default-features --features "desktop,full,cashu,scruple,bch,spark"
cargo test -p nostrblue-faith --no-default-features --features "desktop,ai_chat,places"
cargo test -p nostrblue-ai-chat --no-default-features --features "desktop,direct_digital_payments,external_payment_uris,cashu"
cargo test -p nostrblue-shop --no-default-features --features "desktop,ai_chat,direct_digital_payments,external_payment_uris,cashu,bch,scruple,spark"
cargo test -p nostrblue-knowledge-base --no-default-features --features "desktop,ai_chat"
cargo test -p nostrblue-audio --no-default-features --features "desktop,podcasts,scripture,cashu,spark,external_payment_uris"
cargo test -p nostrblue-code --no-default-features --features "desktop,ai_chat,cashu,spark,external_payment_uris"
cargo test -p nostrblue-mostro-ui --no-default-features --features "desktop,cashu,scruple,bch,spark,external_payment_uris"
cargo test -p nostrblue-video-live --no-default-features --features "desktop,marketplace,nests,external_payment_uris"
cargo test -p nostrblue-social-spaces --no-default-features --features "desktop,external_payment_uris"
cargo test -p nostrblue-events-places --no-default-features --features "desktop,places,weather,scripture,cashu,marketplace,nests,external_payment_uris"
cargo test -p nostrblue-btc
cargo test -p nostrblue-cashu-engine --no-default-features --features native
cargo test -p nostrblue-wallets-ui --no-default-features --features "desktop,btc,btc_native,cashu,cashu_native,scruple,scruple_native,bch,bch_native,spark,spark_native,marketplace,mostro,external_payment_uris"
cargo test -p nostrblue-marmot
cargo test -p nostrblue-marmot-ui --no-default-features --features desktop
cargo test -p nostrblue-mostro
cargo test -p nostrblue-ui
```

### Tier 1 — Standard Pre-Commit Gate (mandatory before handoff / commit)
Run `./scripts/precommit.sh --full` (or the individual steps below):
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

### Tier 2 — Conditional Domain Gates
- **UI / routes / onboarding / navigation / maps / split boundaries**:
  ```bash
  npm run e2e:relay && npm run e2e:build && npm run e2e
  # Full Playwright suite against the release wasm-split bundle (with strict chunk assertions):
  npm run e2e:build:split && E2E_WEB_ROOT=target/dx/nostrblue/release/web/public E2E_REQUIRE_SPLIT=1 npm run e2e
  # Or a single spec:
  npx playwright test e2e/22-wasm-split.spec.ts
  ```
- **Adding crates, large UI assets, or touching vertical split boundaries** (WASM bundle budget + 18-chunk leakage gate — shared ceiling in `scripts/wasm-budget.env`; set `RAYON_NUM_THREADS=4` on constrained-RAM hosts):
  ```bash
  RAYON_NUM_THREADS=4 npm run build
  WASM_REQUIRE_SPLIT=1 WASM_VERBOSE_AUDIT=1 ./scripts/check-wasm-size.sh ./target/dx/nostrblue/release/web/public
  # Standalone WASM section/crate/vertical/monomorphization audit:
  python3 ./scripts/audit-wasm-symbols.py <optimized.wasm> --named target/wasm32-unknown-unknown/wasm-release/nostrblue.wasm
  ```
- **Android / Gradle / Kotlin / capability flags**:
  ```bash
  ./scripts/build-android.sh && ./scripts/verify-android-variants.sh --source-only --apk nostrblue-debug.apk
  ANDROID_BUILD_MODE=debug ./scripts/google-play.sh && ./scripts/verify-android-variants.sh --no-cargo-tree --aab nostrblue-android-play-store-debug.aab
  ```

---

## 3. Automated Test Suites Overview

- **Inline unit tests (~4,040+ `#[test]` fns)** across root + workspace crates (`protocol`, `btc`, `bch`, `services-api`, `mostro`, `marmot`, `platform`, `ui`, `chess`). Count with: `grep -rc '#\[test\]' --exclude-dir=target src crates tests | awk -F: '{s+=$2} END {print s}'`.
- **`tests/sdk45_semantics.rs`** (runs under `cargo test --features web` on native host): Live `MockRelay` integration tests covering quorum-EOSE, targeted routing, NIP-42 AUTH policy, and gift-wrap delivery.
- **Protocol Spec Registry & Archive Verification**:
  - Refresh local upstream snapshots with `./scripts/sync-specs.sh` (supports `--local-root <dir>` for offline/local-clone sync).
  - `cargo test -p nostrblue-protocol -- nips_registry` verifies `canonical_upstream_url()` non-404 / uppercase hex URLs, `NKBIP_CATALOG` 8-entry big-endian `naddr` decoding, NBIP/Community routing, `find_spec_for_kind` resolution, and `spec_links` rewriting (`#fragment` preservation, `[[NIP-XX]]`/`[[NBIP-XX]]`/`[[NKBIP-XX]]`).
  - `test_all_notes_files_exist_and_are_synced_on_disk` enforces a strict 1:1 match between all 165 `SUPPORTED_SPECS` entries and `.md` files under `assets/docs/nips/`.
- **`tests/source_hygiene.rs`** (32 tests covering source-level invariants + fixture verification, including Rule 18 Dioxus 0.8-readiness: `no_direct_dioxus_core_references_or_deps`, `no_private_fields_in_pub_store_derives`, `no_removed_dioxus_08_apis`):
  1. `no_use_drop_call_spawns_a_scope_bound_task`
  2. `the_platform_layer_does_not_import_upward`
  3. `zap_receipts_are_matched_only_by_the_verifier`
  4. `dangerous_inner_html_is_confined_to_reviewed_files` (includes reviewed ammonia-sanitized markup renderers `asciidoc_content.rs` and `rendered_article`)
  5. `object_urls_are_owned_by_the_platform_layer`
  6. `a_constructed_eval_script_routes_values_through_an_escaper`
  7. `a_stale_guard_is_use_stale_guard`
  8. `no_std_clock_outside_the_sanctioned_sites`
  9. `no_raw_fixed_inset_overlay`
  10. `no_same_statement_signal_self_borrow`
  11. `no_direct_mobile_feature_cfg`
  12. `android_variant_feature_boundaries`
- **Playwright E2E (`e2e/01`–`22` + `map-engine.spec.ts`)**: Local `MockRelay` browser tests with zero external network traffic, covering boot/home, `/nips` 8-family directory + lazy assets + NBIP/NKBIP/Legacy views (`02-nips-and-lazy-assets.spec.ts`), polls, viewers, feed windowing, relay controls, 3-tier responsive shell, DMs/Marmot, 6-step welcome onboarding, NIP-42 AUTH, maps/places, global `+` create launcher + `Fast Pass`, NIP-78 `UserPrefsBlob` sync, Code vertical (`16-code-vertical.spec.ts`), Knowledge Base Wiki/Publications/Citations/single-header checks (`17-knowledge-base-wiki-publications.spec.ts`), Mostro/Wallets/Settings/Notifications coverage, and progressive `wasm-split` vertical chunk loading + offline Retry recovery + SW retention (`22-wasm-split.spec.ts`).

---

## 4. Operational Notes & Troubleshooting

- **Cargo lock contention**: Never run `npm run build` / `dx build` while a background `cargo check` / `clippy` / `test` command is running — `dx` suppresses Cargo's `Blocking waiting for file lock on build directory` message so it appears stuck.
- **Benign `dx 0.7.12` vs `dioxus 0.7.10` banner**: `dioxus-cli 0.7.12` is newer than the latest published `0.7.10` library crates on crates.io. The error banner exits `0` and is harmless; always pass `--debug-symbols=false` to `dx build --release` (or use `npm run build`).
- **Low-RAM test builds**: Compiling `nostrblue`'s test profile can peak around 15–18 GB resident. On constrained machines, run `CARGO_PROFILE_TEST_DEBUG=0 CARGO_BUILD_JOBS=1 cargo test ...`.
- **Desktop build deps (Debian/Ubuntu)**:
  ```bash
  sudo apt-get install -y pkg-config cmake libopus-dev libasound2-dev libglib2.0-dev libgtk-3-dev libwebkit2gtk-4.1-dev
  ```
