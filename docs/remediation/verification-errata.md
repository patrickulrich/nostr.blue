# Remediation plan — verification errata

Verified against the working tree at `88808d17` (2026-12-01) and the pinned
dependency sources in the cargo registry. Every file:line anchor in
`design.md` and `findings-registry.md` was checked; the large majority match.
This file records only what differs from the plan text. Fix designs are
unchanged unless stated.

## Defect mechanisms the plan misdescribes (fixes stand; commit messages and
tests should describe the real mechanism)

* **F5 — worse than stated.** `send_signed_builder` fabricates
  `Output::new(event.id)`, which carries an *empty* success map (nostr-sdk
  `client/api/output.rs`). The callers' `!event_output.success.is_empty()`
  guards at `stores/cashu/lightning.rs:195/:760/:928` are therefore never
  satisfied: every send takes the "no relays accepted" arm, re-signs the
  builder (new `created_at` → new `EventId`) and double-enqueues. The
  double-publish is unconditional today.
* **F2 — mechanism.** The wallet *privkey* is generated once and persisted in
  the NIP-44-encrypted kind-17375 event; that part is fine. The unstable value
  is the CDK localstore *seed* from `derive_wallet_seed`
  (`stores/cashu/internal.rs:330-387`, used at `:797`): for external signers it
  is the signature of a fixed challenge event, which is only stable if the
  signer's Schnorr nonces are deterministic (not guaranteed for NIP-07/46/55),
  and it is never persisted.
* **N10** — `effective_max_age_secs()` returns `u64::MAX` for "never expire"
  and the comparison casts it with `as i64`, producing `-1`, so
  `age >= -1` expires every terminal trade. The `Option<u64>` fix and both
  planned tests are correct.
* **N1** — latest-`created_at` ordering is already enforced
  (`stores/edit_cache.rs:98-101`). Only the author check is missing.
* **P10** — the NDB `FollowingFeed` subscribe sits *after* the infinite
  notifications loop inside the same spawned task
  (`routes/home/mod.rs:2839-2950`): unreachable during the feed's lifetime.
* **N2 framing** — `mute_post`/`block_user`/`mute_word` already fetch a fresh
  base and already abort on fetch *error* (`fetch_mute_list(true).await?`).
  The remaining gap is the `Ok(None)` (empty) result publishing from an empty
  base, plus no DB-first reconcile, signature check, or per-key mutex.
* **N4 approve/decline** — the `unwrap_or_default()` is on the in-memory
  `APPROVED_MEMBERS_CACHE`/`DECLINED_MEMBERS_CACHE` read; the publish path
  never fetches the newest kind-34551 at all.

## Claims already implemented in code (reduce the item)

* **S8 `platform/storage.rs:144-155` `save_store`** — already atomic
  (temp file + rename). Only `0o600` mode-on-create remains.
* **S8 `stores/nwc_store.rs:31-44`** — already `0o600` with rollback. Residual:
  the window between `fs::write` and the post-write chmod.
* **F6 `validate_proof_format` (`internal.rs:408-431`)** — already requires a
  16-char keyset id and 66-char `C`. Only
  `mint_mgmt.rs:191-200 extract_keyset_id_from_proof` accepts 14/64.
* **R9 per-relay EOSE dedup** — already present in
  `fetch_events_quorum_multi` (`fetching.rs:120/:226`). Keep the Drop guard,
  `RelayMessage::Closed` handling and `target == 0` early exit.
* **M1** — `PROFILE_QUEUE_VERSION` does not exist yet; the "split" creates it.

## Line and path drifts (mechanism verified)

| Plan says | Actually |
|---|---|
| `admit_auth` invoked at nostr-sdk `relay/inner.rs:1838` | `inner.rs:1423` (inside `async fn auth`) |
| mostro checkout anchors `admin_cancel.rs:29-30`, `admin_settle.rs:312` | checkout is now v0.20.3+; the seal-signing proof is `src/util.rs:783-789` (daemon passes its single keypair as identity keys) + mostro-core `nip59.rs:123-129` ("seal is encrypted and signed with identity_keys") |
| `src/stores/cashu/indexeddb_database.rs` | `src/stores/indexeddb_database.rs` (re-exported by `stores/cashu/persistence.rs`) |
| `counting.rs:1521-1547` zap fallback | `:1494-1518`, delegating to `parse_amount_from_description` `:1521-1547` |
| `community_store/fetch.rs:165-205` (34551 check) | `:240-312` |
| `sidecar.rs:55` (ai_credentials placeholder) | `:69` |
| `recovery.rs:269` raw slice | `:271` (further slices at `:279`, `:285`, `:295`) |
| `nests_audio/native.rs:448-450` (`do_start_publishing`) | `:546` (`:448-450` is the dispatch arm) |
| `routes/mod.rs:1070-1104` watchers on "USER_PREFS/MOSTRO_PREFS" versions | they watch `CREATION_LEDGER_VERSION` / `MOSTRO_KEYS_VERSION`; gate on the prefs load-state signals regardless |

## Scope the plan under-states (fold into the named batch item)

* **S9a — additional unprotected remote `href` sites** beyond the eight
  listed: `components/nests/nest_header.rs:140`, `routes/ai_chat/mod.rs:1520/:1525`,
  `components/viewers/p2p_order_viewer.rs:171`, `routes/code/code_pages.rs:136`,
  `components/code/repo_pages_panel.rs:153`, `routes/shop/shop_orders.rs:332`,
  `components/external_content_card.rs:1345/:1359`,
  `components/viewers/code_snippet_viewer.rs:270`,
  `routes/code/code_repo_blame.rs:231/:291/:315`,
  `routes/code/code_repo_commits.rs:263/:305`. Confirm each as touched.
* **S3 — extra secret-leak channels:** the panic hook (`main.rs:150-157`) and
  `log_caught_panic` (`platform/spawn.rs:33-48`) persist panic payloads —
  including derived `Debug` of secret-bearing structs — to localStorage
  (`__rust_panic__`); `GoogleBackupState` and `ProviderAuth` derive `Debug`
  over tokens/mnemonics; raw secret rendering at `routes/settings/home.rs:1137`,
  `components/ai_settings_panel.rs:341`, `components/routstr_settings_panel.rs:454`,
  `components/nwc_setup_modal.rs:82`; proof-secret fragments logged at
  `stores/cashu/recovery.rs:262` and `stores/cashu/send.rs:767`.
* **P3 clippy ratchet** — eight cfg-gated native-only `SystemTime::now()`
  sites will fire on the desktop/mobile/playstore clippy runs once the
  `disallowed-methods` entry activates: `stores/ui/ai_chat_store.rs:115`,
  `components/virtual_list.rs:271`, `stores/audio/radio_cache.rs:29`,
  `stores/mostro/chat.rs:40`, `stores/nostr_client/fetching.rs:268`,
  `routes/music/radio.rs:66` (plus `platform/timestamp.rs` itself).
* **B7 audio ring** — the input callback already only does a channel send;
  the real-time hazard is the cpal *output* callback locking the shared
  `std::Mutex` ring buffer (`nests_audio/native.rs:765-770`) that the decode
  task also locks (`:819`). Aim the lock-free ring at the output path.
* **M5 naming rule** — the third-party client name also appears in
  `stores/mostro/node_config.rs:351/:362/:665` in addition to `client.rs:679`.

## Couplings to keep visible while implementing

* **D2 ↔ R6.** On web the publish queue persists into the shared
  `cashu_wallet_db` (object store `publish_queue`), so the per-account
  database rename *delivers* per-account web queue persistence — and the
  legacy import must carry the `publish_queue` store. Native
  (`publish_queue.json`) needs its own per-pubkey scheme. Web queue
  persistence no-ops while `SHARED_LOCALSTORE` is uninitialized.
* **B5 ordering.** The `profile_viewer.rs:219-233` predicate change to
  `has_gossip() && !has_discovery()` only matches reality after the
  GOSSIP-capability changes land (`use_group_subscription.rs:137`, home feed
  `routes/home/mod.rs:2586` — currently READ).
* `utils/validation.rs::is_public_host` is private; the F1 LNURL delegation
  needs `pub(crate)` first.
* The player engine exposes `toggle_play`/`play_track` but no idempotent
  `play`/`pause`; the P11h MPRIS mapping adds them.
* `hooks/use_group_subscription.rs` carries a stale `#[allow(dead_code)]` — it
  is live (`routes/groups/group_detail.rs:66`).
* Dead until their batch wires them: `user_prefs::sidecar::{start,stop}_subscriptions`
  (AGENTS.md:467 is wrong today), `relay::coverage::clear_coverage`,
  `cashu::signals::reset_wallet_state`/`clear_shared_localstore`,
  `mostro::admin_keys::clear`.

## B4 — the CSP meta tag is deferred, not shipped (S1)

The plan's S1 entry lands a `<meta http-equiv="Content-Security-Policy">`
with a baseline directive set, marked as the batch's "deferred question" to
verify against the app's surfaces. That verification cannot be done without
a browser, and the surfaces it has to admit are known to break the plan's
baseline:

* `index.html` carries a **required inline boot script** (the
  `console.createTask` removal that must run before the wasm module loads),
  and Dioxus injects its own inline module loader at build time —
  `script-src 'self'` without `'unsafe-inline'` takes the app down on load.
* The page loads video.js/hls assets from `cdn.jsdelivr.net`, `unpkg.com`
  and `vjs.zencdn.net`; embedded players need `frame-src https:`.
* Web workers (git, SQLite OPFS) need `worker-src 'self' blob:`.

The injection chain S1 exists for is closed by the sanitize-last pipeline
regardless of the CSP. A wrong directive on a static host has no rollback
except a revert, so the tag is **not** in this batch. To land it:

1. Externalize the inline boot script (`public/boot.js`) so scripts can be
   `script-src 'self' 'wasm-unsafe-eval' <the three CDNs>`; Dioxus's
   injected loader still forces `'unsafe-inline'` for scripts until the
   loader is externalized too — a `dx serve` smoke decides.
2. Candidate set to smoke against every surface (relay websockets,
   Blossom/NIP-96 uploads, AI-chat streaming, remote media, embedded
   players, OPFS workers, the vendored MoQ bundle, Dioxus inline styles):
   `default-src 'self'; script-src 'self' 'wasm-unsafe-eval' 'unsafe-inline' https://cdn.jsdelivr.net https://unpkg.com https://vjs.zencdn.net; worker-src 'self' blob:; connect-src 'self' https: wss:; img-src 'self' https: data: blob:; media-src 'self' https: blob:; frame-src https:; style-src 'self' 'unsafe-inline' https://cdn.jsdelivr.net; font-src 'self' data:; object-src 'none'; base-uri 'self'; form-action 'self'`.
3. Ship it first as a response header on the preview deployment
   (`Content-Security-Policy-Report-Only`) to collect violations, then as
   the meta tag once a release has passed without reports.

## B6 — how far the crash class was verified

* The plan asks for a release-mode desktop smoke. The release build of the
  batch tip (`cargo build --release --no-default-features --features
  desktop`: LTO, `panic = "abort"`) completes; the GUI binary was **not
  launched** — a window opening from an unattended agent is not a
  reasonable smoke test to run unasked. `cargo run --release
  --no-default-features --features desktop` is the remaining step.
* `InteractionStreamHandle`: the plan says "remove `Clone` and fix the
  five call sites"; there were eight (three more in `routes/home/mod.rs`).
  The struct no longer derives `Clone`; the task lives in a shared slot
  and every call site `take()`s the handle.
* `use_drop` audit: the plan names two hooks; the audit found 33 sites, of
  which nine spawned scope-bound (never polled). All nine now use
  `spawn_forever_catch_unwind`.
* P5: `WsSubscription::drop` unsubscribes *its* subscription and closes the
  mint's socket only when its last subscription goes — a mint-wide
  `close_connection` from `Drop` would have killed concurrent same-mint
  subscriptions (proof-state watch + melt quote). `#![allow(dead_code)]`
  stays in `ws.rs`: `cashu/mod.rs` re-exports the zero-caller
  `mint_supports_websocket`, and the native stubs never construct a handle.
* P1 uses an async mutex, not a `OnceCell`: the store is per-account and
  must be re-creatable after logout, which a `OnceCell` forbids.
* P10(b): the drain loop in `nostr_client/mod.rs` still does
  `mem::take`/`mem::swap`; `UnknownIds` is now a handle onto a shared
  `Arc<Mutex<Core>>`, which makes that code inert by construction instead
  of editing the caller. Its `client` parameter is now unused.
* Landed by the integrator after the sub-agent's report:
  `publish_queue/persistence.rs` held `SHARED_LOCALSTORE.read()` across its
  awaits — the same "already borrowed" class as P1.

## B7 — the Android bridge cannot be exercised in this environment

* No device or emulator here. The JNI changes compile and lint on the
  `mobile` and `playstore` targets, and their pure parts are unit-tested on
  the host (12 tests under `--features mobile`); nothing ran against a JVM,
  and the Kotlin side (`android/MainActivity.kt`) is untouched.
* **JNI-nonce is staged, not closed.** `RESPONSE_NONCE_SUPPORTED = false`
  in `platform/android_signer.rs`: the nonce is generated and validated in
  Rust but not sent, and a response without one is accepted — the
  stale-response misdelivery remains possible until `MainActivity.kt` gets
  nonce-aware `launch*Intent` overloads (`putExtra("nb_nonce", nonce)`), a
  `pollOperationNonce(context): String?`, and stores the nonce of the
  request each result answers (robustly: `startActivityForResult` keyed to
  the nonce, echoed from `onActivityResult`). Flip the constant in the same
  change.
* `Nip55Signer::request_public_key` (called from `auth_store.rs` on the UI
  task) is still a synchronous IPC call; making it async needs an `.await`
  at that call site.
* Other JNI modules (`platform/pip.rs`, `android_health.rs`,
  `android_media.rs`, `cloud_backup/android.rs`,
  `nests_audio/android.rs`) still swallow JNI errors without clearing a
  pending exception; they can call `platform::mobile::clear_pending_exception`.
* Audio: the SPSC ring, the publish-start ordering and task replacement
  are unit-tested on the host (including a two-thread, two-million-sample
  in-order run); the cpal/moq/opus glue was reviewed, not run on a desktop
  audio device.

## B8 — deviations

* **M4 placement.** The registry runs after `clear_auth()` and after the
  publish-queue drain, not before `set_read_only` as the plan draws it: the
  relay admission policy (`services/admission_policy.rs`) reads
  `USER_RELAY_METADATA`/`INDEXER_RELAYS`/`BLOCKED_RELAYS` while a signer is
  attached, and clearing them mid-drain would refuse NIP-42 AUTH on the
  user's own write relays. The wallet signals and the per-pubkey cache
  deletes therefore clear after the drain instead of before (safe: nothing
  in between reads them, and the drain's web queue persistence now sees the
  localstore).
* **M4 scope, deliberately out of the registry.** The publish queue's
  in-memory state — `PUBLISH_QUEUE` keeps the previous account's pending
  signed events across logout (`load_from_storage` merges and
  `process_once` has no account filter), so the next session can deliver
  them. Not reset because pending events may be the only copy (web
  persistence no-ops without the wallet localstore) and the `Undelivered`
  notice is pushed after the drain; an owner decision. The logout-only
  steps (`mostro::reset_all`, stories, radio favorites, shop/dms/search
  caches, the NIP-78 settings/sidebar signals, `GOOGLE_BACKUP_STATE`,
  `PASSWORD_PROMPT`, the `user_prefs` load-state signals) stay in
  `logout`.
* **M4 found a cross-account bug the plan does not list.**
  `nip65::OWN_LIST_APPLIED_AT` was never reset, so after an account switch
  the next account's NIP-51 lists were skipped as stale whenever they were
  older than the previous account's. The registry resets it.
* **M1 `PROFILE_QUEUE_VERSION`** only pays off once the app-shell drain
  keys on it (`routes/mod.rs`), which also means `queue_profile_request`
  must stop bumping the cache-content version — done; the plan leaves that
  bump in place.
* **M1 home engagement.** "Skip when `ENGAGED_IDS` is empty" would deadlock:
  that loop is the set's only producer and it is empty at boot. The eval is
  skipped when nothing rendered can yield work (nothing rendered, or every
  loaded item already engaged).
* **M2 `ndb/worker.rs`**: there is no `NdbRequest` wake variant to extend
  (`commands.rs`), so a bridge thread forwards ingestion wakes; the 50 ms
  heartbeat stays (idle wake-ups still occur at 20 Hz but do no work).
* **M2 MPRIS**: `player/mod.rs`'s command handling was already gated on
  `is_playing`; only the position publish was not.
* **M3**: eviction is per-item *deletes*, not `put_lru_entry` loops — the
  batch added is a batched delete over both stores.
* **M5 clippy ratchet: no entry activated** — every remaining entry still
  has raw sites outside the allowlisted modules; `clippy.toml` lists them
  (file:line) for the owners. `publish_queue` and
  `hooks/use_relay_subscription` are named in the old header but carry no
  allow attribute.

## Post-batch — the first web run

* **Regression (fixed: `75f88874`).** F1's LNURL provider-key cache
  stamped entries with `std::time::Instant::now()` and checked freshness
  with `elapsed()`; on wasm32-unknown-unknown both panic ("time not
  implemented on this platform", `std/src/sys/time/unsupported.rs`), so
  the home feed's first zap-interaction batch
  (`services/aggregation/counting.rs`, `utils/nips/nip57_verify.rs`)
  aborted the signed-in web app. The validation ladder never saw it: it
  compiles and lints on every target, and the native tests run on a host
  where std has a clock. Fixed with `instant::Instant`. Every other clock
  added by the batches was re-swept: all are `instant::`/
  `platform::timestamp`-based or test/native/mobile-gated.
* **P3 ratchet, activated in two halves (`2e7315c3`).** The plan asks for
  a `clippy.toml` `disallowed-methods` entry. That works for
  `std::time::SystemTime::now` (five non-test sites allowlisted with
  reasons, three test modules). It cannot work for
  `std::time::Instant::now`: on native targets `instant::Instant` is a
  type alias for it, so the lint fires on every sanctioned
  `instant::Instant::now()` — measured at 52 + 71 hits on the desktop
  target before any allow. That class is guarded by a source-hygiene test
  in `platform/timestamp.rs` (type, method and `use` spellings, outside
  five sanctioned files and `#[cfg(test)]` modules), verified by
  reintroducing the bug. Two ad-hoc clock reads
  (`routes/music/radio.rs`, `components/virtual_list.rs`) now go through
  `platform::timestamp` instead of being allowlisted.
* **Not verified in a browser by the agent.** The fix is proven by
  compile/lint/tests and the mechanism by the std source at the exact
  rustc commit; the confirming run is a reload of the dev server. The
  isomorphic-git bump (1.36.1 → 1.45.0, `be37c583`) rebuilt the NIP-34
  git worker bundle; smoke the code-hosting feature once.
