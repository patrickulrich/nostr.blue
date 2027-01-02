# Testing, Pre-Commit, Build & CI Engineering Guide

Complete validation ladder, GitHub Actions (`ci.yml` + `deploy.yml`) architecture, physical runner budgets, `wasm-split` memory engineering, and future-agent CI maintenance rules for `nostr.blue`.

---

## 1. Branch Promotion & GitHub Actions Architecture

Standard maintainer promotion ladder:
`feature / experiment branch` → PR into **`up/<version>`** → PR into **`release/<version>`** → PR into **`main`** (auto-deploys GitHub Pages, Linux AppImage, signed FOSS APK, signed Play Store AAB, GitHub Release, and optional Zapstore publish).

### 1.1 Pull Request CI (`.github/workflows/ci.yml`)

- **Trigger:** `pull_request` targeting `main`, `up/*`, and `release/*`.
- **Top-level security & concurrency:** `permissions: { contents: read }` (safe for public fork PRs) and `concurrency: { group: ci-${{ github.workflow }}-${{ github.ref }}, cancel-in-progress: true }`.
- **Pinned versions (workflow `env:`):** `RUST_VERSION` (keep synced with `dtolnay/rust-toolchain@<ver>`), `DX_VERSION`, `WASM_BINDGEN_VERSION`, `BINARYEN_VERSION`, `NODE_VERSION`.

| Job | Needs | Timeout | Purpose & Key Gates | Cache / Artifacts |
|---|---|---:|---|---|
| `check` | — | `45m` | `dx check --platform web`, `./scripts/precommit.sh --naming-only`, WASM workspace check + release check (`-D warnings`), clippy across all **7** lazy WASM sidecars on scratch disk (`CC_wasm32_unknown_unknown=clang`), workspace + `wasm_split` + lean-core (`--no-default-features --features web`) clippy, `./scripts/verify-android-variants.sh --source-only`, `./scripts/verify-assetlinks.sh`, and release changelog + strict `assetlinks.json` gate on `release/*`/`main` PRs. Uses `ALLOW_MISSING_WASM_SIDECARS=1`. | `Swatinem/rust-cache@v2` (`rm -rf target/dx` pre-save) |
| `wasm-sidecars` | — | `40m` | Builds & `wasm-opt -Oz`-optimizes all **7** lazy WASM worker sidecars (`bch`, `btc`, `cashu`, `marmot`, `qr`, `scruple`, `spark`) **once per PR** on writable `/mnt` scratch (`scripts/ci/scratch-dir.sh`), verifying every `public/*-sdk/version.json`. | Exact-key `actions/cache@v5` on `public/*-sdk/` (`64 MiB` raw / `12.1 MiB` gz) + registry-only fallback cache; uploads `wasm-sidecars` artifact (`retention-days: 1`) |
| `wasm-conformance` | — | `45m` | Headless Chrome (`wasm-bindgen-test`) IndexedDB `WalletDatabase` conformance suite targeted at `crates/cashu-engine` (`--no-default-features --features web --target wasm32-unknown-unknown`). | `Swatinem/rust-cache@v2` |
| `native-checks` | — | `120m` | `dx check --platform linux`, host `desktop --all-targets` clippy & tests across all 29 workspace library crates (including `nostrblue-btc`, `nostrblue-icons`, `nostrblue-cashu-engine --features native`) + root desktop/host-web (`tests/sdk45_semantics.rs` + `tests/source_hygiene.rs`)/`playstore` test suites + `wasm32`/`mobile`/`playstore` clippy. Uses `ALLOW_MISSING_WASM_SIDECARS=1`. | `Swatinem/rust-cache@v2` (`rm -rf target/dx` pre-save) |
| `android-build` | — | `75m` | Builds **both** FOSS `mobile` debug APK (`com.nostr.blue.foss`, passing `ANDROID_GOOGLE_OAUTH_CLIENT_ID`) and Play Store dry-run debug AAB (`com.nostr.blue`), auditing both via `./scripts/verify-android-variants.sh`. Cleans `target/dx/nostrblue/release/android` between APK & AAB. Uses `ALLOW_MISSING_WASM_SIDECARS=1`. | `Swatinem/rust-cache@v2` + `gradle/actions/setup-gradle@v6` (`rm -rf target/dx` pre-save); uploads `nostrblue-debug-apk` (`retention-days: 7`) |
| `web-e2e` | `wasm-sidecars` | `45m` | Downloads `wasm-sidecars` into `path: public`, builds `examples/e2e_relay.rs` (`CARGO_PROFILE_DEV_DEBUG=0`) + debug `web,e2e` bundle, runs full Playwright E2E suite (`e2e/`). | `Swatinem/rust-cache@v2` (`rm -rf target/dx` pre-save); failure report artifact (`retention-days: 7`) |
| `web-e2e-split` | `wasm-sidecars` | `60m` | Downloads `wasm-sidecars` into `path: public`, builds `e2e_relay` + release split `e2e wasm_split` bundle via `./scripts/build-web-split.sh --e2e`, runs `e2e/22-wasm-split.spec.ts` + `e2e/23-deep-links-and-share-target.spec.ts` with `E2E_REQUIRE_SPLIT=1`. | `Swatinem/rust-cache@v2` (`rm -rf target/dx` pre-save); failure report artifact (`retention-days: 7`) |
| `wasm-size` | `wasm-sidecars` | `60m` | Downloads `wasm-sidecars` into `path: public`, verifies `e2e` is never in default features, builds production split WASM via `./scripts/build-web-split.sh`, and enforces BOTH `scripts/wasm-budget.env` gzip ceiling AND the 18-chunk vertical isolation/leakage gate (`WASM_REQUIRE_SPLIT=1 ./scripts/check-wasm-size.sh`). | `Swatinem/rust-cache@v2` (`rm -rf target/dx` pre-save) |

### 1.2 Production Release & Deploy (`.github/workflows/deploy.yml`)

- **Trigger:** `push` to `main` or manual `workflow_dispatch`.
- **Concurrency:** `group: "release-main"`, `cancel-in-progress: false` (never interrupt an in-flight release).
- **Permissions:** Top-level `contents: read`, `pages: write`, `id-token: write`; `publish-release` elevates to `contents: write`. Release/Android/Pages/Zapstore jobs gate on `if: github.ref == 'refs/heads/main'`.
- **Cache strategy:** Lightweight **Cargo registry-only** `actions/cache@v5` (no multi-GiB `target/` caches) so release jobs don't evict PR `Swatinem/rust-cache` entries from the repository's 10 GiB cache pool.

| Job | Runner | Needs | Timeout | Purpose & Key Invariants |
|---|---|---|---:|---|
| `metadata` | `ubuntu-latest` | — | `10m` | Extracts `version` & `tag=v<version>` from `Cargo.toml`. |
| `web-build` | `ubuntu-latest` | `metadata` | `75m` | Builds all 7 sidecars on `/mnt` scratch (then deletes scratch **before** creating `/mnt/swapfile`), runs `./scripts/build-web-split.sh` (with `BREEZ_API_KEY`), enforces identical `WASM_REQUIRE_SPLIT=1 ./scripts/check-wasm-size.sh` gate, mirrors `index.html → 404.html`, verifies `.well-known/assetlinks.json --strict`, uploads GitHub Pages artifact (`configure-pages@v6` + `upload-pages-artifact@v5`). |
| `linux-build` | **`ubuntu-24.04`** (pinned!) | `metadata` | `75m` | **Pinned to `ubuntu-24.04` (glibc 2.39)** so the shipped AppImage stays compatible across Linux distros when `ubuntu-latest` advances to `ubuntu-26.04`. Builds AppImage with `BREEZ_API_KEY` and `ALLOW_MISSING_WASM_SIDECARS=1`, uploads `linux-release` (`retention-days: 7`). |
| `android-build` | `ubuntu-latest` | `metadata` | `90m` | Builds signed release FOSS APK (`com.nostr.blue.foss`, with `ANDROID_GOOGLE_OAUTH_CLIENT_ID` & `BREEZ_API_KEY`), cleans `target/dx/nostrblue/release/android`, builds signed Play Store AAB (`com.nostr.blue`), audits both with `verify-android-variants.sh` + optional `bundletool validate`, uploads `android-release` (`retention-days: 7`). |
| `publish-release` | `ubuntu-latest` | `metadata`, `web-build`, `linux-build`, `android-build` | `20m` | Validates/pushes git tag `v<version>`, resolves release notes from `public/docs/changelogs/<version>.md`, creates GitHub Release and attaches AppImage + FOSS APK + Play Store AAB. |
| `deploy` | `ubuntu-latest` | `publish-release` | `15m` | Deploys Pages artifact via `actions/deploy-pages@v5`. |
| `publish-zapstore` | `ubuntu-latest` | `metadata`, `android-build`, `publish-release` | `20m` | Opt-in (`vars.ENABLE_ZAPSTORE_PUBLISH == 'true'`); installs `zsp` via `actions/setup-go@v6` and publishes signed FOSS APK with `secrets.ZAPSTORE_SIGN_WITH`. |

---

## 2. GitHub Actions Runner Ceilings & Platform Rules

Every CI and build change must respect the real physical limits of GitHub-hosted `ubuntu-latest` runners:

1. **CPU & RAM (`4 vCPU`, `16 GiB RAM`, `systemd-oomd`):**
   - `systemd-oomd` kills the runner agent (`exit 143`, *"runner has received a shutdown signal"*) or page-thrashes into *"lost communication with the server"* once resident memory climbs near 16 GiB without swap headroom.
   - Any job that runs Fat LTO (`wasm-release`, Android `ANDROID_RUST_PROFILE=release`, Linux AppImage `--release`), `dx --wasm-split`, or heavy `rustc --test` compilations MUST call **`./scripts/ci/setup-swap.sh`** (swaps off the stock `/swapfile` first to avoid `ETXTBSY`, then allocates a `16 GiB` `/mnt/swapfile` when `/mnt` has `>= 20 GiB` free, or an `8 GiB` `/` fallback).
2. **Root Disk (`/` ≈ `14 GiB` free) vs Scratch Disk (`/mnt`):**
   - Always call **`./scripts/ci/free-disk-space.sh`** (pass `--keep-android` on Android jobs!) at job start to reclaim `~10–20 GiB` from unused `.NET`, `GHC`, `CodeQL`, `Swift`, `Julia`, `PowerShell`, and (when non-Android) `/usr/local/lib/android`. Never delete Node.js, JDK, Google Chrome, or `$CHROMEWEBDRIVER`.
   - On Azure Ubuntu VMs, `/mnt` is owned by `root:root` (`drwxr-xr-x`) and is not guaranteed large on every VM SKU. Never hardcode `mkdir /mnt/...` directly; always allocate scratch directories via **`SCRATCH_DIR="$(./scripts/ci/scratch-dir.sh <name>)"`** (checks `df /mnt >= 15 GiB`, runs `sudo mkdir -p && sudo chown`, falls back to `${RUNNER_TEMP:-/tmp}/<name>`).
   - When a job uses BOTH scratch builds AND `/mnt/swapfile` (like `deploy.yml:web-build`), build and `rm -rf "$SCRATCH_DIR"` **before** running `setup-swap.sh`.
3. **10 GiB Per-Repo `actions/cache` Cap (Applies to Public Repos Too):**
   - Even on public repos (which have unlimited standard runner minutes and free artifact storage), `actions/cache` is hard-capped at **10 GiB total per repository** — exceeding it causes silent LRU eviction thrashing across parallel PR jobs.
   - Therefore:
     - Use **`Swatinem/rust-cache@v2`** in `ci.yml` (auto-prunes workspace crates and stale deps; supports Cargo 1.100's `build/<crate>/<hash>/` layout).
     - **Always `rm -rf target/dx` (`if: always()`) before job exit** on every `dx` job: `Swatinem/rust-cache` identifies any directory containing a `build/` subdirectory as a Cargo profile, which falsely matches Gradle's `target/dx/.../android/app/build/` tree and bloats caches!
     - **Install `dx` into `/usr/local/bin/dx`, NOT `~/.cargo/bin/dx`** (`Swatinem/rust-cache` manages `~/.cargo/bin`).
     - Keep `deploy.yml` on lightweight registry-only caches.
     - Keep `wasm-sidecars` cache limited to the 7 compiled `public/*-sdk/` output dirs (`~12.1 MiB` compressed), never `crates/*-wasm/target/` (`~8.9–13 GiB`).
4. **Prebuilt Tool Installers (`scripts/ci/install-dx.sh` & `scripts/ci/install-wasm-tools.sh`):**
   - Never run `cargo install dioxus-cli --force` in CI (~6 min × 8 jobs = ~48 min wasted per PR + deploy).
   - `scripts/ci/install-dx.sh` downloads official `DioxusLabs/dioxus` `dx-x86_64-unknown-linux-gnu.tar.gz` (~2s), matches the `.tar.gz` line in its 2-line `.sha256` file, and installs to `/usr/local/bin/dx`. The GNU build (`GLIBC_2.35 <= ubuntu-24.04 glibc 2.39`) is required so `MALLOC_ARENA_MAX` and `MALLOC_MMAP_THRESHOLD_` take effect.
   - `scripts/ci/install-wasm-tools.sh` downloads pinned `wasm-bindgen` (handling the `gh-release/` prefix in `.sha256sum`; `--with-test-runner` for `wasm-conformance`) and Binaryen `wasm-opt` (extracting to `/opt/binaryen` to preserve `bin/` + `lib/` layout and symlinking `/usr/local/bin/wasm-opt`). Direct `github.com/.../releases/download/...` URLs hit GitHub CDN and avoid `api.github.com` rate limits.
5. **Node 24 Action Runtime Requirement:**
   - GitHub Actions deprecated `node20` action runtimes. Every action used in `.github/workflows/{ci,deploy}.yml` MUST run on `node24` or `composite` (`checkout@v6`, `cache@v5`, `setup-node@v6`, `setup-java@v5`, `setup-go@v6`, `upload-artifact@v7`, `download-artifact@v8`, `configure-pages@v6`, `upload-pages-artifact@v5`, `deploy-pages@v5`, `gradle/actions/setup-gradle@v6`, `android-actions/setup-android@v4`, `Swatinem/rust-cache@v2`, `dtolnay/rust-toolchain`).
6. **`upload-artifact@v7` / `download-artifact@v8` LCA Path Rule:**
   - Uploading multiple directories under `public/*-sdk/` strips their shared Least Common Ancestor (`public/`), storing `bch-sdk/`, `btc-sdk/`, etc. at the archive root. Every downstream consumer MUST download with **`path: public`** (not `path: .`) and verify all 7 `public/*-sdk/version.json` files exist.

---

## 3. Empirical Memory, Disk & Bundle Budgets

### 3.1 `wasm-split` Memory Scaling (`dx 0.7.12` / `wasm-split-cli 0.7.12` / `walrus 0.26.5`)

`dx build --release --wasm-split` emits a single pre-split `nostrblue.wasm` (`~149 MiB`, `123k+` local functions, `393k+` linking symbols, `2.40M+` relocations) and splits it into `main.wasm` + **18** coarse vertical chunks. In stock `wasm-split-cli 0.7.12`, each Rayon worker parses/clones the full `walrus` module graph independently, scaling peak RSS linearly as **`~3.66 GiB + ~3.65 GiB × N_workers`**:

| Stage / Stock `dx 0.7.12` Config | 4-vCPU GHA (`16 GiB`) Peak RSS | 4-vCPU Time | 32-core PC (`60 GiB`) Peak RSS | Verdict |
|---|---:|---:|---:|---|
| `wasm-bindgen 0.2.128` | `4.29 GiB` | `13.6s` | `4.29 GiB` | Safe |
| Uncapped default OR `RAYON_NUM_THREADS=4` | **`18.26 GiB`** | `32.0s` | **`~67–70 GiB`** | **OOMs 16 GiB GHA & freezes 60 GiB PC — NEVER use `RAYON_NUM_THREADS=4` on 16 GiB hosts!** |
| `RAYON_NUM_THREADS=2` | `11.29 GiB` | `55.4s` | `11.29 GiB` | Optional local speed override on 32–64 GiB workstations |
| `RAYON_NUM_THREADS=1` (default glibc) | `7.84 GiB` | `79.5s` | `7.84 GiB` | Safe (`<50%` of GHA 16 GiB) |
| **`scripts/build-web-split.sh` default (`RAYON_NUM_THREADS=1 MALLOC_ARENA_MAX=2 MALLOC_MMAP_THRESHOLD_=131072`)** | **`7.66 GiB`** | `80.8s` | **`7.66 GiB`** | **Default for local, CI & Release: 2.4× less RAM on GHA, ~9× less on 32-core PC, and `munmap()`s freed `>=128 KiB` `walrus` slabs before `wasm-opt` spawns** |
| `wasm-opt -Oz --memory-packing` (`main.wasm`) | `0.83 GiB` | `15.8s` | `0.95 GiB` (`6.6s`) | Safe — no throttling needed |

> **Rule:** Always invoke split Web builds via `npm run build` / `npm run e2e:build:split` / `./scripts/build-web-split.sh`. On 32–64 GiB workstations you may optionally override with `RAYON_NUM_THREADS=2 npm run build` (`~11.3 GiB` RSS, ~25s faster).

### 3.2 Other Measured CI Resource Budgets

| Subsystem / Step | Measured Peak / Size | Budget / Constraint & Safeguard |
|---|---|---|
| First-visit `main.wasm` gzip (-9) | **`8.14 MiB` (`8,534,464 B`)** (`64 KiB` / `0.76%` headroom) | Ceiling **`8.20 MiB` (`8,600,000 B`)** in `scripts/wasm-budget.env`. Keep **`lto = true`** in `[profile.wasm-release]` — do NOT switch to `lto = "thin"` (will breach budget). |
| Fat LTO `rustc` linking root `nostrblue` (`wasm-release`) | **`17.47 GiB`** (`18,323,828 KiB` measured via `/usr/bin/time -v`) | Exceeds 16 GiB GHA RAM even when `wasm-split` is capped at `7.66 GiB`! Every Fat-LTO job (`wasm-size`, `web-e2e-split`, `android-build`, `deploy:{web,linux,android}-build`) MUST run `./scripts/ci/setup-swap.sh`. |
| 7 lazy WASM sidecars (`crates/*-wasm/target`) | **`~8.92 GiB`** release-only (`~13 GiB` w/ debug+clippy) | Would fill `~14 GiB` `/` disk on GHA! All 7 `scripts/build-*-wasm.sh` honor `${CARGO_TARGET_DIR:-...}`, routed to `/mnt` via `scripts/ci/scratch-dir.sh`. |
| 7 built sidecars (`public/*-sdk/`) | **`64 MiB` raw / `12.13 MiB` gzipped** | Secret-free; cached & shared via `wasm-sidecars` artifact (`retention-days: 1`). All 7 `build-*-wasm.sh` emit relative-path deterministic `version.json` hashes and run `wasm-opt -Oz` when `wasm-opt` is on `PATH`. |
| `e2e_relay` + `cargo test` DWARF debuginfo | `~1.9–5 GiB` per binary with default debuginfo | CI sets `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0`, `CARGO_INCREMENTAL=0`. |
| Host `rustc --test` (root desktop) | `7.35 GiB` post-Phase-1B (was `15.11 GiB`; worst-case test profiles up to `18.5 GiB`) | `setup-swap.sh` + parallel `cargo build` then `CARGO_BUILD_JOBS=2 cargo test --no-run`. |
| Android FOSS APK + Play Store AAB | Both default `ANDROID_RUST_PROFILE=release` (**Fat LTO even in CI debug mode!**) | `free-disk-space.sh --keep-android` + `setup-swap.sh` + `rm -rf target/dx/nostrblue/release/android` between APK & AAB. |
| GitHub Pages deploy artifact | `~132 MiB` | Well under GitHub Pages' `1 GiB` artifact limit. |

---

## 4. Engineering Rules for Future Agents

### 4.1 Adding a New Lazy WASM Worker Sidecar
Whenever adding a new `crates/<name>-wasm` sidecar:
1. Exclude it in root `Cargo.toml` (`[workspace] exclude`) and pin `wasm-bindgen` to the **exact** version in root `Cargo.lock` (`WASM_BINDGEN_VERSION` in `ci.yml`/`deploy.yml`).
2. Keep sidecars **100% secret-free** (never read `option_env!("BREEZ_API_KEY")` or other secrets inside `crates/*-wasm` so `wasm-sidecars` remains safely cacheable across PRs).
3. In `scripts/build-<name>-wasm.sh`:
   - Honor `WASM_IN="${CARGO_TARGET_DIR:-$<DIR>/target}/wasm32-unknown-unknown/release/..."`.
   - Export `CC_wasm32_unknown_unknown="${CC_wasm32_unknown_unknown:-clang}"` if any dependency uses `cc` (e.g., `secp256k1-sys`, `ring`, SQLite/C stubs).
   - Run `wasm-opt -Oz --strip-debug` when `wasm-opt` is on `PATH`, and compute `version.json` with relative paths `(cd "$OUT_DIR" && sha256sum ...)`.
4. Add `scripts/ensure-<name>-wasm.sh` honoring `CI`, `REQUIRE_WASM_SIDECARS`, and `ALLOW_MISSING_WASM_SIDECARS=1`, and wire worker + ensure scripts into `package.json` (`build:assets`).
5. Update **all** CI/release wiring:
   - `.github/workflows/ci.yml`: add `<name>` to `check` sidecar clippy loop, `wasm-sidecars` cache `path:` + `key:` (including every transitive `path =` dependency crate!) + build list + verify loop + upload `path:`, and the verify loops in `web-e2e`, `web-e2e-split`, and `wasm-size`.
   - `.github/workflows/deploy.yml`: add `./scripts/build-<name>-wasm.sh` in `web-build`.
   - `scripts/gen-sw-manifest.mjs`, `scripts/check-wasm-size.sh`, and `AGENTS.md`.

### 4.2 Adding or Changing a `wasm-split` Vertical Chunk
1. Register the loader via `define_vertical_loader!` + `LazyVerticalBoundary` in `src/routes/*_split.rs` and isolate all cross-vertical wiring behind `crates/core/src/lifecycle.rs` ports (`VerticalPrefsAdapter` / `register_vertical_*_hook`).
2. Add the chunk's minimum raw byte floor and vertical-unique forbidden literals to `scripts/check-wasm-size.sh` (currently **18** chunks).
3. Cover route loading / offline Retry / SW retention in `e2e/22-wasm-split.spec.ts`.
4. Validate locally with `npm run build && WASM_REQUIRE_SPLIT=1 WASM_VERBOSE_AUDIT=1 ./scripts/check-wasm-size.sh ./target/dx/nostrblue/release/web/public` and `npm run e2e:build:split && E2E_WEB_ROOT=target/dx/nostrblue/release/web/public E2E_REQUIRE_SPLIT=1 npx playwright test e2e/22-wasm-split.spec.ts`.

### 4.3 Adding a Workspace Library Crate
1. Add explicit `cargo clippy -p <crate> --all-targets -- -D warnings` and `cargo test -p <crate>` commands to `.github/workflows/ci.yml` (`native-checks`) and Tier 0 shortcuts below.
2. Verify Android variant isolation (`./scripts/verify-android-variants.sh --source-only`) if the crate touches payments, wallets, Play Services, or external URIs.

### 4.4 Compile-Time Secrets & Repository Variables

| Name | Kind | Where Used | Notes |
|---|---|---|---|
| `BREEZ_API_KEY` | Secret | `deploy.yml` (`web-build`, `linux-build`, `android-build` FOSS APK) | Read via `option_env!` in `crates/wallets-ui/src/stores/spark/init.rs` ONLY (never in `crates/spark-wasm`). |
| `ANDROID_GOOGLE_OAUTH_CLIENT_ID` | Repo Variable (`vars.*`) | `ci.yml:android-build` & `deploy.yml:android-build` (FOSS `mobile` APK) | Injected into `oauth.xml` & manifest redirect filter by `scripts/android-build-common.sh` (rejects Web Client IDs or placeholders). |
| `ANDROID_KEYSTORE_{BASE64,PASSWORD}`, `ANDROID_KEY_{ALIAS,PASSWORD}` | Secrets | `deploy.yml:android-build` | Signs release FOSS APK & Play Store AAB (`main` only). |
| `ENABLE_ZAPSTORE_PUBLISH` / `ZAPSTORE_SIGN_WITH` | Repo Variable / Secret | `deploy.yml:publish-zapstore` | Opt-in Zapstore publishing (`main` only). |
| `ALLOW_MISSING_WASM_SIDECARS` | Job Env (`'1'`) | `check`, `native-checks`, `android-build`, `deploy:{linux,android}-build` | Lets non-web jobs run `npm run build:all` without building the 7 Web WASM sidecars; unset on `web-e2e`, `web-e2e-split`, `wasm-size`, and `deploy:web-build` so missing sidecars fail closed in CI. |
| `NOSTR_BLUE_E2E_RELAY` | Build/Test Env | E2E harness (`--features e2e`) | NEVER enabled in default features (guarded by `ci.yml:wasm-size` and `deploy.yml:web-build`). |

### 4.5 Bumping Pinned Toolchains
- **Rust (`RUST_VERSION`):** Update BOTH `env.RUST_VERSION` AND every `uses: dtolnay/rust-toolchain@<ver>` in `.github/workflows/ci.yml` and `.github/workflows/deploy.yml`.
- **Dioxus CLI (`DX_VERSION`):** Update `env.DX_VERSION` in `ci.yml` & `deploy.yml` and default in `scripts/ci/install-dx.sh`; verify glibc compatibility (`GLIBC <= 2.39`) and `dx --wasm-split` memory behavior before merging.
- **`wasm-bindgen` (`WASM_BINDGEN_VERSION`):** Must match root `Cargo.lock` AND all **7** `crates/*-wasm/Cargo.lock` files simultaneously, plus `env.WASM_BINDGEN_VERSION` in `ci.yml`/`deploy.yml` and default in `scripts/ci/install-wasm-tools.sh`.
- **Binaryen (`BINARYEN_VERSION`):** Update `env.BINARYEN_VERSION` in `ci.yml`/`deploy.yml` and default in `scripts/ci/install-wasm-tools.sh`.

---

## 5. Four-Tier Validation Ladder

**Validation priority order**: `dx check` / `cargo check` (compile) → `cargo clippy -D warnings` (lint) → `cargo test` (correctness). A failure at any level blocks the next.

### Tier 0 — Fast Iteration Loop (seconds)
```bash
./scripts/precommit.sh --fast
# Or per-crate shortcuts while iterating on lower layers:
cargo test -p nostrblue-protocol --all-features
cargo test -p nostrblue-platform --no-default-features --features desktop
cargo test -p nostrblue-services-api --no-default-features --features desktop,code_hosting,places
cargo test -p nostrblue-core --no-default-features --features "desktop,full,cashu,scruple,bch,btc,spark"
cargo test -p nostrblue-shared-ui --no-default-features --features "desktop,full,cashu,scruple,bch,btc,spark"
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
cargo test -p nostrblue-icons
cargo test -p nostrblue-ui
```

### Tier 1 — Standard Pre-Commit Gate (mandatory before handoff / commit)
Run `./scripts/precommit.sh --full` (or the individual steps below):
```bash
npm run build:assets
dx check --platform web
dx check --platform linux --no-default-features --features desktop
./scripts/precommit.sh --naming-only
./scripts/verify-android-variants.sh --source-only
./scripts/verify-assetlinks.sh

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
- **UI / routes / onboarding / navigation / maps / split boundaries:**
  ```bash
  npm run e2e:relay && npm run e2e:build && npm run e2e
  # Full Playwright suite against the release wasm-split bundle (with strict chunk assertions):
  npm run e2e:build:split && E2E_WEB_ROOT=target/dx/nostrblue/release/web/public E2E_REQUIRE_SPLIT=1 npm run e2e
  # Or matching CI's `web-e2e-split` fast specs:
  E2E_WEB_ROOT=target/dx/nostrblue/release/web/public E2E_REQUIRE_SPLIT=1 npx playwright test e2e/22-wasm-split.spec.ts e2e/23-deep-links-and-share-target.spec.ts
  ```
- **Adding crates, large UI assets, or touching vertical split boundaries** (WASM bundle budget + 18-chunk leakage gate — shared ceiling in `scripts/wasm-budget.env`; `npm run build` automatically runs `./scripts/build-web-split.sh` at `~7.7 GiB` peak RSS; optionally use `RAYON_NUM_THREADS=2 npm run build` on 32–64 GiB workstations):
  ```bash
  npm run build
  WASM_REQUIRE_SPLIT=1 WASM_VERBOSE_AUDIT=1 ./scripts/check-wasm-size.sh ./target/dx/nostrblue/release/web/public
  # Standalone WASM section/crate/vertical/monomorphization audit:
  python3 ./scripts/audit-wasm-symbols.py <optimized.wasm> --named target/wasm32-unknown-unknown/wasm-release/nostrblue.wasm
  ```
- **Android / Gradle / Kotlin / capability flags:**
  ```bash
  ./scripts/build-android.sh && ./scripts/verify-android-variants.sh --source-only --apk nostrblue-debug.apk
  ANDROID_BUILD_MODE=debug ./scripts/google-play.sh && ./scripts/verify-android-variants.sh --no-cargo-tree --aab nostrblue-android-play-store-debug.aab
  ```

---

## 6. Automated Test Suites Overview

- **Inline unit tests (~4,040+ `#[test]` fns)** across root + workspace crates (`protocol`, `btc`, `bch`, `services-api`, `mostro`, `marmot`, `platform`, `ui`, `chess`, etc.). Count with: `grep -rc '#\[test\]' --exclude-dir=target src crates tests | awk -F: '{s+=$2} END {print s}'`.
- **`tests/sdk45_semantics.rs`** (runs under `cargo test --features web` on native host): Live `MockRelay` integration tests covering quorum-EOSE, targeted routing, NIP-42 AUTH policy, and gift-wrap delivery.
- **Protocol Spec Registry & Archive Verification:**
  - Refresh local upstream snapshots with `./scripts/sync-specs.sh` (supports `--local-root <dir>` for offline/local-clone sync).
  - `cargo test -p nostrblue-protocol -- nips_registry` verifies `canonical_upstream_url()` non-404 / uppercase hex URLs, `NKBIP_CATALOG` 8-entry big-endian `naddr` decoding, NBIP/Community routing, `find_spec_for_kind` resolution, and `spec_links` rewriting (`#fragment` preservation, `[[NIP-XX]]`/`[[NBIP-XX]]`/`[[NKBIP-XX]]`).
  - `test_all_notes_files_exist_and_are_synced_on_disk` enforces a strict 1:1 match between all 165 `SUPPORTED_SPECS` entries and `.md` files under `assets/docs/nips/`.
- **`tests/source_hygiene.rs`** (32 tests covering source-level invariants + fixture verification, including Dioxus 0.8-readiness: `no_direct_dioxus_core_references_or_deps`, `no_private_fields_in_pub_store_derives`, `no_removed_dioxus_08_apis`):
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
- **Playwright E2E (`e2e/01`–`25` + `map-engine.spec.ts`):** Local `MockRelay` browser tests with zero external network traffic, covering boot/home, `/nips` 8-family directory + lazy assets + NBIP/NKBIP/Legacy views (`02`), polls, viewers, feed windowing, relay controls, 3-tier responsive shell, DMs/Marmot, 6-step welcome onboarding, NIP-42 AUTH, maps/places, global `+` create launcher + `Fast Pass`, NIP-78 `UserPrefsBlob` sync, marketplace/payments (`15`), Code vertical (`16`), Knowledge Base Wiki/Publications/Citations/single-header checks (`17`), Nests (`18`), Communities (`19`), Blossom Sites/Games (`20`), Mostro P2P (`21`), progressive `wasm-split` vertical chunk loading + offline Retry recovery + SW retention (`22`), deep links & share target (`23`), axe-core accessibility (`24`), and verticals/wallets/media apps (`25`).

---

## 7. Operational Notes, Local CI Reproduction & Troubleshooting

- **Cargo lock contention:** Never run `npm run build` / `dx build` while a background `cargo check` / `clippy` / `test` command is running — `dx` suppresses Cargo's `Blocking waiting for file lock on build directory` message so it appears stuck.
- **Benign `dx 0.7.12` vs `dioxus 0.7.10` banner:** `dioxus-cli 0.7.12` is newer than the latest published `0.7.10` library crates on crates.io. The notice exits `0` and is harmless; always keep `--debug-symbols=false` on release WASM builds (handled automatically by `./scripts/build-web-split.sh`).
- **Low-RAM test builds:** Compiling `nostrblue`'s test profile can peak around 15–18.5 GiB resident on cold builds. On constrained machines, run `CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=1 cargo test ...`.
- **Reproducing CI locally:**
  ```bash
  # Measure peak RSS & wall time of the exact CI/Release split build:
  /usr/bin/time -v ./scripts/build-web-split.sh
  WASM_REQUIRE_SPLIT=1 ./scripts/check-wasm-size.sh ./target/dx/nostrblue/release/web/public

  # Build a sidecar into an isolated scratch target dir (confirming zero writes into crates/*-wasm/target/):
  CARGO_TARGET_DIR=/tmp/sidecar-check ./scripts/build-qr-wasm.sh

  # Test CI prebuilt installers cleanly without touching /usr/local:
  ./scripts/ci/install-dx.sh --prefix /tmp/ci-tools-test
  ./scripts/ci/install-wasm-tools.sh --with-test-runner --prefix /tmp/ci-tools-test
  ```
- **Desktop build deps (Debian/Ubuntu):**
  ```bash
  sudo apt-get install -y pkg-config cmake protobuf-compiler clang libopus-dev libasound2-dev libglib2.0-dev libgtk-3-dev libwebkit2gtk-4.1-dev libjavascriptcoregtk-4.1-dev libsoup-3.0-dev libayatana-appindicator3-dev libxdo-dev libudev-dev libatk1.0-dev libcairo2-dev libpango1.0-dev libgdk-pixbuf-2.0-dev
  ```
