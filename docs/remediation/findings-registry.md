# nostr.blue — Validated-Issues Remediation Plan

**Date:** 2026-12-01
**Inputs:** the full validation audit of the external review (10 section audits; ~32 findings validated, ~18 partially valid, 1 refuted). Finding IDs below refer to that review. All file:line references were verified during the audit.
**Scope:** every validated finding. Partially-valid findings are fixed for their validated sub-claims only. Refuted claims are listed in §6 and are NOT to be "fixed".
**Dep sources reviewed for this plan:** exact compiled versions in the cargo registry (dioxus-core/hooks/signals 0.7.10, nostr 0.45.5, nostr-sdk 0.45.4, cdk/cdk-common 0.18.3, lightning-invoice 0.34.1, ammonia 4.2.0 → html5ever 0.40.1, wasm-bindgen 0.2.128, universal-time 0.3.1, scrypt 0.12.0), plus reference checkouts `/home/patrick/nostr`, `/home/patrick/dioxus` (0.8-alpha — reference only, NOT compiled), `/home/patrick/mostro` (mostrod), `/home/patrick/cdk`, and a reference Android Nostr client checkout (local path omitted). Only `vendor/ndk-context` and `vendor/nostr-blossom` are `[patch.crates-io]` overrides in the build.

---

## 1. Fix-enabling APIs confirmed against pinned sources

| Need | API (authoritative location) | Status |
|---|---|---|
| Async cleanup that survives scope death (R1/P11 class) | `crate::platform::spawn::spawn_forever_catch_unwind` (src/platform/spawn.rs:82) → `dioxus::core::spawn_forever` (dioxus-core 0.7.10 global_context.rs:199). The dioxus facade does **not** re-export `spawn_forever` — always go through `platform::spawn`. Confirmed: tasks spawned in `use_drop` via `dioxus::prelude::spawn` are silently never polled (registry runtime.rs:184-203 + virtual_dom.rs:407-413; Context7 docs corroborate). | ✅ exists |
| Read-without-subscribe (P6) | `Readable::peek` — dioxus-signals 0.7.10 read.rs:142 | ✅ |
| BOLT11 validation (F1/N5) | lightning-invoice 0.34.1 lib.rs:1167-1639: `description()`, `payee_pub_key()`, `description_hash()`, `currency()`, `expires_at()`, `is_expired()`, `amount_milli_satoshis()` | ✅ |
| NIP-57 receipt verification | nostr 0.45.5 nip57.rs has **builders only** (ZapRequestData, ZapReceipt) — no verifier. Build in-repo (`utils/nips/nip57_verify.rs`, new). | build |
| NIP-42 auth gating (S10) | nostr-sdk 0.45.4 policy.rs:74 `fn admit_auth` on the policy trait — nostr.blue currently does not override it. | ✅ |
| Quote-state-aware cleanup (F3/F4) | cdk-common 0.18.3 state.rs / mint_quote.rs: `MintQuoteState::{Unpaid, Paid, Issued}`, `MeltQuoteState::{Unpaid, Pending, Paid, Failed}` (Paid is terminal). | ✅ |
| Passphrase KDF (S3) | `scrypt` 0.12.0 already compiled in the graph (nostr nip49 chain; Cargo.lock:7978) — adding it as a direct dep compiles zero new code. License: RustCrypto (MIT OR Apache-2.0) — verify the registry LICENSE file at implementation time per repo policy. | ✅ (zero-code add) |
| Seed persistence (F2) | nostr.blue's own NIP-60 wallet event: src/stores/cashu/init.rs:24-32 `WalletEvent { privkey, mints }`; content is `Vec<Vec<&str>>` JSON (`["privkey", hex]`, `["mint", url]`), NIP-44-encrypted, `Kind::CashuWallet` (init.rs:437-457). Extend with `["seed", hex]`. | ✅ |
| URL validation reuse (S9/F1/N5) | utils/validation.rs: `is_valid_http_url` (28), `parse_http_url` (42), `is_public_media_url` (286), `sanitize_lightning_invoice` (104), `validate_blossom_server_url` (243) | ✅ |
| Safe slicing (P4/F6) | `utils/format.rs:40-49 safe_slice` (60+ call sites; nutzap.rs already imports it) | ✅ |
| WASM clock (P3) | `platform::timestamp::now_millis` | ✅ |
| LNURL metadata | `services/payments/lnurl.rs` `LnUrlPayResponse.nostr_pubkey` (parsed already) — feeds the N5 verifier | ✅ |
| Recipient DM relays (S5) | dms.rs:36 `recipient_has_inbox_relays` — refactor to return `Vec<RelayUrl>`; `relay::coverage::connect_ephemeral_relays` exists for strict targeting | ✅ |
| Bundle CDN module (S9) | esbuild pipeline in package.json (`git-worker:build` pattern) — add `@moq/net@0.1.2` dep + `moq:build` script → `public/vendor/moq-net.esm.js`; change moq-nest.js dynamic import to the local path | ✅ |
| HTML sanitizer (S1) | ammonia 4.2.0 Builder (current config at markdown.rs:129-177); html5ever 0.40.1 escapes `"`,`<`,`>` in attribute values — a **final sanitize pass** after post-processing is sound | ✅ |
| Mostro daemon identity (S2) | mostrod signs all seals with its single master keypair (`/home/patrick/mostro` src/util.rs:780-788) — client-side `sender == daemon_pubkey` check on the v1 path is the correct fix | ✅ |
| Reference practice | reference-client practice: start publishing muted by default (`startBroadcast(initialMuted = true)`) (S7); kind-3/10000 publish merges local cache + persisted backup (N2); NIP-57 receipts validated against LNURL `nostrPubkey` (N5, Appendix F) | ✅ |

---

## 2. Working rules (every batch/PR)

1. `git add -A` before committing; small commits per finding.
2. Validation ladder per AGENTS.md before every commit: `dx check --platform web` → `cargo check` + `cargo clippy -D warnings` on **all four** targets (wasm, desktop, mobile, playstore) → `cargo test`.
3. Crash-class fixes (P-series) additionally need a **release-mode** smoke (`cargo build --release` + desktop run) because `panic = "abort"` (Cargo.toml:351) changes behavior vs dev.
4. New dependency policy: only `scrypt` is planned (§1). Record the license-classification in the PR description after reading the registry LICENSE.
5. Naming rule: no third-party client names in any comment/commit/doc. When removing the third-party-client-name reference (M5), describe the pattern by idea, not by client.
6. Each fix lands with a unit test where feasible (inline `#[cfg(test)]` per repo convention).

---

## 3. Batches

### Batch 0 — one-line criticals (½ day, one PR)

| ID | Site | Change | Test |
|---|---|---|---|
| N10 | stores/mostro/cleanup.rs:49-57,186 | `effective_max_age_secs() -> Option<u64>` (None = never); comparison `if let Some(max) = … age >= max as i64` | `days == 0` keeps all trades; `days == 30` expires old ones |
| P9 | platform/editor_dom.rs:56-59 | drop the extra `'{}'` quotes: `document.getElementById({})` with `js_string_literal` output; same fix components/mention_autocomplete.rs:428-432 | js_string_literal round-trip test (exists at :112) + script contains `getElementById("id")` |
| P3 | stores/cashu/offline_receive.rs:19-24; stores/cashu/mint_backup.rs:58-66 | `std::time::SystemTime::now()` → `crate::platform::timestamp::now_millis()` | grep-test: no ungated `SystemTime::now` outside cfg(test)/gated sites |
| P4 | utils/parsing/content_parser.rs:608-674 | `extract_youtube_id`: use `to_ascii_lowercase()` and slice `lower` (not `url`) — or find on both; stores/cashu/nutzap.rs:262 → `safe_slice`; utils/format.rs:132-137 `truncate_commit` → `safe_slice` | crafted `İ`/`é` URL, multibyte 10019 tag, multibyte commit hash — no panic |
| R9a | stores/relay/nip65.rs:1219-1231 | kind-10050 tag name `"r"` → `"relay"` (NIP-17 wire format; repo's own parse_dm_relay_list uses "relay") | parse a 10050 event with relay tags → non-empty |
| N9a | stores/social/dms.rs:246-261 | `pubkey: String::new()` → `partner_pubkey.clone()` | live upsert conversation has partner pubkey |
| N7d | stores/social/group_store/mod.rs:444-468 | `parse_group_admins`: role from `slice.get(2)`, permissions from `skip(3)` (current NIP-29: `["p", pk, role, …]`; own writer at publish.rs:156-163 already emits this) | tag `["p", pk, "ceo"]` → role "ceo" |
| F1-p | services/payments/lnurl.rs:240-243,303 | build callback URL via `url::Url::query_pairs_mut` (pattern at v4v_payment.rs:126-128) instead of blind `?`; sats→msat via `checked_mul(1000)` | callback with existing `?k1=` keeps both params |
| P11h | components/music/player/mod.rs:133-141 | map MPRIS `Play`→`play`, `Pause`→`pause`, `Toggle`→`toggle_play` | unit test on the mapping |
| P11h | components/media_uploader.rs:43 | remove `#[props(default = Uuid::new_v4…)]`; generate id via `use_signal` inside the component | prop no longer changes per render |

### Batch 1 — remote-triggerable spoofing/DoS (1-2 days)

**N1 (edit spoofing)** — services/aggregation/streaming.rs:445-453: resolve the original event's author from the local SDK database (`client.database().event_by_id(original_id)`) before `process_edit_event`; make `original_author: PublicKey` a **mandatory** parameter (edit_cache.rs:89-93, 130-136); drop or fix the dead batch path (counting.rs:1192 is dead code — delete `sync_interaction_counts` if unused); require `edit_event.created_at >= original.created_at`. Test: kind-1010 from non-author → ignored.

**N4 (community moderation)** — community_store/mod.rs + fetch.rs:
- 4551 removals: verify `event.pubkey ∈ {community.pubkey} ∪ community.moderators` before caching (mirror the approval arm at mod.rs:497-504).
- fetch_user_communities (fetch.rs:165-205): require `event.pubkey == community.pubkey` for 34551 lists.
- Key `REMOVALS_CACHE`/`APPROVALS_CACHE` by `(a_tag, post_id)`; validate the removal's `a` tag matches the viewed community.
- approve/decline (publish.rs:273-336): fail-closed — fetch the newest list event first; never `.unwrap_or_default()`; and stop `fetch_approved_members` from inserting an empty set on relay miss (fetch.rs:533-545).
Tests: forged 4551/34551 rejected; cross-community removal ignored.

**N5 (zap receipt spoofing)** — new `utils/nips/nip57_verify.rs`:
- `validate_zap_receipt(receipt: &Event, expected: &ZapExpectation) -> Result<u64, ZapError>` where ZapExpectation = { target p/e tags, optional lnurl nostr_pubkey, optional expected amount }.
- Checks: parse `description` tag as kind-9734 `Event` ( nostr `Event::from_json`) → `zap_request.verify()`; `bolt11` via lightning-invoice: `currency() == Bitcoin`, `!is_expired()`, `description_hash() == sha256(zap_request_json)` (both `Sha256` types via existing deps), `amount_milli_satoshis()` source-of-truth; `receipt.pubkey == lnurl nostr_pubkey` when the recipient's LNURL metadata is cached (extend the existing nip05/lnurl cache; the reference client's receipt-validation model).
- Wire into: aggregation/counting.rs `extract_zap_amount` (drop the description-JSON fallback at 1521-1547), aggregation/streaming.rs, zap_goals_store.rs `extract_zap_amount_sats`, routes/notifications.rs `extract_zap_amount`/`extract_zapper_pubkey`.
Tests: forged 9735 (wrong pubkey, testnet invoice, mismatched hash, fake amount) all rejected.

**S10** — services/admission_policy.rs:42-79:
- Remove the `is_protected()` read-side rejection (NIP-70 governs publishing, not reading).
- Cap event size holistically: keep `content.len() ≤ 100_000`, add `tags.len() ≤ 1_000` and total serialized size cap.
- Drop the redundant `event.verify()` (SDK verifies before admission — nostr-sdk relay/inner.rs:1646→1649) and the duplicate `is_expired` check.
- Override `admit_auth` (nostr-sdk policy.rs:74) to return refuse for relays not in the pool's user-approved set (cross-check `RELAY_POOL`/NIP-65 membership + capability), preventing pubkey disclosure to untrusted hint/gossip relays.
- relay_publishing: skip re-broadcasting events where `is_protected() && pubkey != user`.
- utils/nkbips/nkbip08.rs:208-228: cap expanded range (e.g. `end - start ≤ 1_000` else error).
- services/ai_chat.rs:837-842: `data:image/` allowlist png/jpeg/webp/gif.
- components/external_identities.rs:81,94: "Verified on" → "Linked on" (no proof verification exists).
Tests: protected event ingested; oversized tags rejected; range cap; mime allowlist.

**S9a (hrefs)** — add `safe_external_anchor(url)` helper (is_valid_http_url + `rel="noopener noreferrer"` + `target="_blank"`, hide otherwise) and apply at: profile_viewer.rs:1496, podcast_nostr_viewer.rs:371-377, podcast_rss_detail.rs:343-356, podcast/chapters.rs:161-168, podcast/persons.rs:161-184, calendar_event_viewer.rs:749-756, mostro/trade_chat.rs:263-268, mostro/dispute_chat.rs:197. Test: `javascript:` hidden; http(s) passes.

### Batch 2 — funds safety (3-4 days)

**F1 (BOLT11 validation)** — extend utils/bolt11.rs (parser already there, currently only amount):
- `validate_invoice(pr: &str, expected_msats: u64, zap_request: Option<&str>) -> Result<Bolt11Invoice, String>`: `currency() == Currency::Bitcoin`, `!is_expired()`, `amount_milli_satoshis() == Some(expected_msats)`, and when zap_request present: `description_hash() == sha256(zap_request_json)`.
- lnurl.rs `request_zap_invoice`/`request_simple_invoice` validate before returning (needs the msats they sent).
- Consumers: zap_modal.rs:485,508,541,593; code/zap_distribution.rs:519; git_hosting/bounties.rs:269-277; shop/shop_checkout.rs:568-604,775; mostro/hold_invoice_panel.rs:131 — validate against the user-approved amount before `nwc_store::pay_invoice`.
- SSRF: lnurl.rs `validate_url` — add IPv4-mapped IPv6 (`::ffff:0:0/96` → apply the v4 checks to the mapped addr), `0.0.0.0`, CGNAT `100.64/10`; v4v_payment.rs:123 add `validate_url(info.callback)`.
- (v4v already validates amount — leave; music dialog QR path already safe — leave.)
Tests: inflated-amount invoice rejected; testnet rejected; expired rejected; wrong description_hash rejected.

**F5 (double-publish/orphans)** — stores/cashu/lightning.rs:36-47:
- `send_signed_builder` returns the queued event's `EventId` (new `publish_queue::enqueue_and_return_id` — enqueue, then read the queued event's id from the queue; the queue already keys by id). Do not fabricate `Output::new`.
- Callers at lightning.rs:194 (mint), 759 (melt change), 927 (history): remove the `!event_output.success.is_empty()` dead branches; use the returned id as `published_event_id`/`new_event_id`; drop the re-sign retry path for these sites (the publish queue already retries).
- After fix: history events fire (lightning.rs:261 guard); `pending_…` placeholder ids disappear; `update_token_event_id` no longer a no-op.
Tests: mint produces exactly one 7375 event + history event; melt change updates the token event id.

**F3 (pending-proof deletion)** — stores/cashu/internal.rs:519-555:
- Purge only `State::Spent`. `State::Pending` → keep, mark reserved, register in `PENDING_BY_MINT_SECRETS` (pattern exists in recovery.rs:258-264).
- Republished kind-7375 includes Pending proofs; NIP-09 deletion events (internal.rs:627-676) cover only confirmed-Spent originals.
- Store per-token `unit` instead of hardcoded "sat" (add unit to the republish path).
Tests: mint-report Pending proofs survive cleanup; only Spent NIP-09-deleted.

**F4 (quote deletion)** — stores/cashu/lightning.rs:
- :113-132: check `MintQuoteState::Paid/Issued` (CDK quote state) BEFORE the expiry gate; a Paid quote must be mintable regardless of expiry margin.
- :142-152: on `wallet.mint()` error, first re-check quote state at the mint (`mint_quote_state`/check_quote); delete the local record only if the mint says Unpaid/unknown-terminal. Transient transport errors keep the record (boot recovery at recovery.rs:1872-1887 then handles it).
- Melt (:473-479, :709-716): keep `InFlightMeltRequest` + melt quote until `sync_proofs_with_mint_after_failure` (internal.rs:987-1032) reconciles; only then remove.
Tests: paid-quote-near-expiry mints; transport error keeps records; melt reconciliation path removes after settle.

**F2 (non-deterministic seed)** — stores/cashu/init.rs + internal.rs:
- `WalletEvent` (init.rs:24-32) gains optional `seed: Option<String>`; `create_wallet` (init.rs:407-466) generates `SecretKey::random()`-style 64-byte seed (rand 0.8 is a dep) and adds `["seed", hex]` to `content_array` (:438-441); `decrypt_wallet_event` (:475-529) parses it.
- Wallet init path: if a stored seed exists → use it for `init_multi_mint_wallet` (internal.rs:794-798 `WalletRepositoryBuilder…seed`); else fall back to current `derive_wallet_seed` (nsec path stays deterministic and correct); opportunistically write the seed into the wallet event on the next wallet-event publish so external-signer users converge.
- Keep the in-memory seed cache (internal.rs:42-46) as-is; it now re-hydrates from the event.
- The "reveal backup phrase" UI (mint_backup.rs `derive_backup_keys`) becomes stable across sessions.
Tests: wallet event round-trip with seed; external-signer flow yields identical seed after "reload" (simulate by re-deriving from stored event).

**F6 (validated subset)**:
- recovery.rs:185-243: keep 1:1 alignment — build `Vec<Option<CdkProof>>` and `Vec<Option<State>>` (propagate per-item errors as None), skip pairs where either is None; replace `&secret[..8]` (:212,254,262,269) with `safe_slice`; publish recovered proofs as a token event after `recover_unrecorded_proofs` (:887-928).
- DB scoping: internal.rs:166 — `data_dir().join(format!("wallet_{}.redb", pubkey_prefix))`; indexeddb_database.rs:668 `DB_NAME` per account (name suffix or per-pubkey stores; keep migration for the existing shared DB — one-time import at login).
- `reset_wallet_state()` + `clear_shared_localstore` (signals.rs:509,514) called from logout (auth_store.rs:1428-1438 extension).
- try_acquire_mint_lock (signals.rs:497-507): `normalize_mint_url` before compare.
- payment_request.rs:351-377 `validate_url(transport.target)`; :321-328 rumor `finalize_unsigned(sender_pubkey)` (sender's transport key, not recipient's).
- indexeddb_database.rs:1210-1217: include `STORE_MELT_QUOTES` in `update_mint_url`.
- internal.rs:408-415 `validate_proof_format`: accept 16 OR 66 keyset chars (cdk Id Display v1/v2); mint_mgmt.rs:191-200 `extract_keyset_id_from_proof`: accept 16/66 (drop 14/64).
- Delete `verify_sig_all_signatures` (spending_conditions.rs:179-196) — dead code that fakes crypto; remove the re-export at cashu/mod.rs:196.
Tests: recovery alignment with an erroring proof; v2 keyset proof accepted; lock normalizes http/https.

**R6 (publish queue hardening)** — publish_queue:
- processor.rs:343: `if success_count == 0 { … }` (drop `fail_count > 0 &&`) — hardens the 0/0 case even though unreachable on 0.45.4.
- nostr_client/mod.rs set_read_only (:1054-1067): flush (`process_once_guarded`) **before** `rebuild_client(None)`; skip `reset_pool_to_defaults` (Batch 5 R3 also touches this — coordinate).
- mod.rs:116-141 enqueue: hold the lock through remove+push (persist inside the critical section or a dedicated queue mutex); ignore (drop) older replaceable events when a newer queued one exists (`existing.created_at > created_at` → skip, not push).
- enqueue_and_await (mod.rs:315-343): if the queue id vanishes (superseded), return `Ok`/`Superseded` immediately instead of 20s timeout.
- logout: clear the persisted queue store (per-pubkey prefix or explicit wipe on account change).
- propagate_via_gossip (processor.rs:474): wrap in timeout (SDK send has 10s ack; bound the whole task, e.g. 30s) and subtract already-succeeded WRITE relays from the gossip URL set.
Tests: coalesce under concurrency; superseded await resolves fast; logout wipes queue.

### Batch 3 — user-data integrity (2-3 days)

**Shared helper (build first): `stores/replaceable_publish.rs`** — `publish_verified_replaceable(kind, d_tag, build_fn)`:
1. Acquire a per-(pubkey, kind) `tokio::sync::Mutex` (serializes mutations).
2. Fetch newest event **DB-first** (`fetch_events_aggregated` pattern), max by `created_at`.
3. If the fetch errors or returns empty while local state/DB had data → **abort with a user-visible error** (never publish from an unverified base).
4. Merge: preserve all unknown tags + `.content` verbatim; only add/remove the specific tags of the mutation.
5. Publish via the queue.
Used by N2, N3, N6 below (and later list_encryption paths).

**N2** — muting.rs: route all mutations (`mute_post`, `block_user`, `mute_word`) through the helper; read paths decrypt NIP-51 `.content` (list_encryption decrypt helpers) so private mutes are honored; un-mute paths keep current guards. contacts.rs `follow_user`: same helper + DB-first fetch (already DB-first in `fetch_events_aggregated_with_client`, fetching.rs:283-298 — pass `fresh=true` relay refresh as a follow-up task, not the base). Tests: relay-miss does not publish; mutation serialized; private mutes round-trip.

**N3** — bookmarks.rs / pinned_notes.rs / pinned_communities.rs: publish through the helper; read path keeps `a`-coordinate bookmarks (init_bookmarks currently drops them, :87-108); publish keeps `t`/`r` tags + `.content` (bookmarks.rs:438-442 rebuild); reset all three signals in the central logout registry (§5). group_store/publish.rs:534,548: propagate errors (no `unwrap_or_default`); fetch.rs:229-240: distinguish empty vs error. Select newest-by-`created_at` everywhere (muting.rs:27-34 `select_newest` is the pattern). list_encryption.rs:29-40: preserve full private tag JSON (round-trip the encrypted blob's original tags instead of reconstructing bare p-tags).

**N6** — utils/nips/nip58.rs: `parse_badge_award` verifies `event.pubkey == a-tag pubkey` (:119-146); profile_badges.rs: fetch + verify each kind-8 award (award.pubkey == definition pubkey, matching a tag, recipient in p tags) before display (:27-49); accept/reject propagate fetch errors (:428-430, :472-474); read+write kind-10008 alongside 30008 (NIP-58 current format).

**N8** — user_prefs:
- routes/mod.rs:1070-1104: gate both version-watcher effects on `USER_PREFS_STATE`/`MOSTRO_PREFS_LOAD_STATE` being `Loaded` (skip version 0).
- sidecar.rs:55,98,105-110: snapshot actual `ai_credentials`, actual `archive_cursor`; `sidebar.version` = 2 literal; implement the trades-archive spillover writer/reader (or explicitly cap + document — prefer implementing: write `nostr.blue/p2p/trades-archive` when `bound_trades()` overflows).
- settings_store.rs:292-293: write `SETTINGS` **before** `enqueue_main_from_signals()`.
- save.rs:53-96: reset `in_flight` via an RAII guard + on logout (`flush_all` currently leaves it true when a snapshot publishes — fix the `Some` branch too).
- auth_store.rs:1078-1147: sequence `load_user_prefs` → `load_mostro_prefs` → cashu auto-load (chain the awaits; legacy NIP-78 loaders can stay parallel).
- user_prefs/fetch.rs:32-65: create `client.notifications()` **before** `subscribe` (SDK doc warning, client/mod.rs:197); dedup EOSE per relay via the message's `relay_url`; replace the "3 fast empty relays" behavior with a min-collect floor (use `eose.rs` threshold + a small floor); add a Drop guard.
- Wire `start_subscriptions()`/`stop_subscriptions()` (sidecar.rs:247-266) into login/logout (they currently have zero callers — AGENTS.md documents them as live).
- main.rs: retry `USER_PREFS_STATE`/`MOSTRO_PREFS_LOAD_STATE` on Failed (one bounded retry, or watch signal + retry task).

**N9** — dms.rs:336-359 `since = LAST_DM_SYNC - 48h` (NIP-59 randomization; reference client does `minus(twoDays())`); `ConversationMessage::id` uses `rumor.id` when present (:139-144); decrypt_dm rejects/flags kind-4 without `?iv=` (:700-709). Blossom (blossom_store.rs): `get_auth_header` (:1237-1295) adds `["server", url]` BUD-11 tag; delete/mirror mint per-server tokens (:1488-1505, :1590-1601); `upload_pipeline` carries `media_proof` into the `/upload` fallback (:813) and preserves 402 headers after 404 preflight (vendor/nostr-blossom error.rs:41-51 — keep payment headers, skip re-preflight); mirror verifies returned sha256 (:1628-1660); `download_blob` (:1067-1082) verifies sha256 of bytes (skip when the caller decrypts with AES-GCM). nip96_store.rs: verify response hash when `no_transform` (:238, from_tags :97-98); scheme-validate the endpoint URL. nostr_client/types.rs:173-230 `convert_raw_tags`: read `tag_vec[4]` into `public_key`.

**R2** — auth_store.rs logout (:1411-1498) + login_with_npub (:756-768): call `signer::clear_signer()` (signer.rs:326 — also deletes the persisted `signer_info` key). Note in PR: full single-signal consolidation is a follow-up; this closes the stale-signer window.

### Batch 4 — privacy & secret handling (3-4 days)

**S1** — utils/parsing/markdown.rs:
- **Delete** `auto_link_bare_urls` (post-sanitize regex) and its placeholder machinery. Implement bare-URL autolinking at the pulldown-cmark event level: map `Event::Text` through the BARE_URL regex and emit `Start(Tag::Link{..})`/`Text`/`End` events before `html::push_html` (the `markdown_to_text` fn at :181-200 shows the event-iteration pattern in this file). Then ammonia sanitizes the result — no post-sanitize rewriting at all.
- `convert_mermaid_blocks` (:91-123): stop decoding `&quot;`/`&#34;`/`&#x27;`/`&#39;` (browser textContent decodes for mermaid.js; keep only `&amp;` → `&`); never decode `&lt;`/`&gt;` (already the case).
- Add a final `sanitize_html()` pass after `convert_mermaid_blocks` as defense-in-depth.
- index.html: add a CSP `<meta http-equiv="Content-Security-Policy" content="default-src 'self'; …">` tuned after the S9 moq bundling removes the esm.sh import (coordinate; land CSP last in the batch).
- Regression tests using the two exploit chains from the audit: placeholder-swallow payload (`https://evil.com/<a title="&quot; onmouseover=…">x</a>`) and mermaid `&amp;quot;` double-decode payload → assert no `onmouseover`/raw quote survives in output.
- Consumers of `dangerous_inner_html` need no changes once render_markdown is safe.

**S2** — stores/mostro/client.rs: `unwrap_mostro_response` (:148) gains `expected_daemon: &PublicKey` and rejects `sender != *expected_daemon` (v1 path; mostrod signs all seals with its master key — verified against the daemon source). `apply_mostro_action` (:682) stops ignoring `_sender` (defense-in-depth: callers pass the expected daemon key). restore.rs `handle_restore_event` (:421-443): apply the same check on the standard-unwrap path (currently only in `try_parse_rumor_direct` :500). Tests: forged PayInvoice from non-daemon → ignored; restore poisoning rejected.

**S3** — services/cloud_backup/:
- crypto.rs: `derive_backup_key(passphrase: &str, salt: &[u8; 16])` via scrypt 0.12 (N=2¹⁵, r=8, p=1, 32-byte out); random salt per backup, stored alongside the ciphertext; encrypt with the existing chacha20poly1305 dep (or NIP-44 — keep it simple: chacha20poly1305 + associated data = sub).
- types.rs: versioned `BackupBundleV2 { v: 2, salt, kdf_params, nonce, ciphertext }`; keep a v1 read path (migration banner: "re-encrypt with passphrase"); delete the v1 write path.
- manager.rs + routes: passphrase prompt on backup and restore (two-field confirm); refuse backup with empty passphrase.
- Zeroize/redact: `nwc_uri`, `access_token` (GoogleAuthResult), `nsec_input`, `words` → `ZeroizeString` (utils/zeroize_string.rs exists; `nsec_hex` already uses it); ai_provider_store API-key fields get manual redacted `Debug`.
Tests: round-trip with passphrase; wrong passphrase fails; v1 file decrypts via legacy path.

**S5** — publish_queue send_routed (processor.rs:48-76):
- Strict-target mode: `Some(urls)` → ephemeral-connect missing relays (`relay::coverage::connect_ephemeral_relays`) and `sender.to(urls)`; **no** WRITE-relay fallback, no broadcast.
- Explicit guard: never `broadcast()` an event whose kind is `Kind::GiftWrap` when relays are unspecified — instead resolve and target.
- dms.rs `send_dm`/`send_dm_with_temporary_keys` (:588-599, :674-679): refactor `recipient_has_inbox_relays` (:36) to return the relay URLs (kind 10050 via indexers, NIP-65 fallback) and pass `Some(urls)` for **both** wraps (receiver + self-copy).
- shop_store/orders.rs `send_gift_wrapped_rumor` (:383-395): same.
Tests: gift-wrap never broadcast to WRITE pool (inspect send targets); targeted send reaches non-pool relay.

**S6** — shop_store/orders.rs:
- `process_order_message` (:802-868): PaymentRequest/StatusUpdate/ShippingUpdate require `sender_pubkey == Some(order.merchant_pubkey.as_str())`, else skip + log.
- `listen_for_order_updates`: skip `rumor.pubkey == my pubkey` (self-addressed copies — also fixes phantom seller orders).
- `create_shop_order`: per-merchant `payment_proof` + per-merchant subtotal in the payment receipt (:627-673).
- Keep the `"cashu"` payment-method string path gated off until isolated proofs exist (checkout is Lightning-only today).
Tests: forged status update ignored; self-copy skipped; two-merchant cart sends distinct proofs.

**S7** — nests:
- nest_viewer.rs 30312 effect (:455-541): require explicit consent — show a speaker-invitation dialog (accept/decline; `declined_publish` state already exists at :482) before `promote()`.
- `promote()` (:1532-1545): call engine `mute()` before `start_publishing`.
- public/moq-nest.js:86: `micMuted: true` initial (publisher starts muted; UI unmute flows unchanged); native.rs:246 `AtomicBool::new(true)`; `do_start_publishing` (:448-450) respects `is_muted`.
- Enforce `is_joinable()` (nip53.rs:1048-1055 — https + public) on `service_url` at join (:868-893) and in the promote effect (:502); nip98.rs `create_auth_header*` (:31-61, 78-108): reject non-https URLs.
Tests: promote-from-host without consent → no publish task; http auth URL refused.

**S8** — logout & secrets:
- auth_store.rs logout additions: clear the AI-provider IndexedDB (`ai_chat_store` clear fn — the same one used at :1413 for ai_chat), `mostro::admin_keys::clear()` (mostro/mod.rs:85, never called), delete `PREFS_CACHE_PREFIX{pubkey}` keys (user_prefs/mod.rs:78,80).
- Google Backup restore: stop persisting `STORAGE_KEY_AUTO_PASSWORD` to storage (auth_store.rs:679-680 — keep in-memory only for the session); `cancel_password_prompt` (:1578-1593) also deletes it.
- platform/storage.rs `save_store` (:144-155): write via `OpenOptions::new().write(true).create(true).truncate(true).mode(0o600)` + atomic rename (keep temp+rename; set mode on create). nwc_store.rs (:31-44): create with `mode(0o600)` before writing content.
- (Cross-account prefs/`settings.json` contents are also addressed by the central logout registry in Batch 8.)

**S9** — remaining:
- moq-nest.js:58: npm `@moq/net@0.1.2` + esbuild `moq:build` → `public/vendor/moq-net.esm.js`; change the dynamic import to the local URL; remove the esm.sh dependency (then the S1 CSP can land).
- public/sw.js:74: `new URL(event.request.url).origin === self.location.origin`; :235-244 validate `openWindow` target (same-origin or known app route) and fix the `client.url.includes(origin)` substring check at :240.
- public/google-drive.js: `encodeURIComponent(fileId)` (:150,163); add `info.aud === CLIENT_ID` check in signIn (:64-73); validate the upload `Location` host (https + allowlist) before PUT (:122-128).
- utils/url_metadata.rs (:43-95): `is_public_media_url` + bounded body read (content-length cap + chunked counter); blossom_store.rs `download_blob` (:1067-1082): same URL validation + streaming byte cap; mostro/attachment_download.rs (:45-49): sanitize filename (strip path components, length cap).
Tests: sw prefix-bypass URL rejected; mapped-IPv6 SSRF rejected; oversized download aborted.

### Batch 5 — relay lifecycle & subscription hygiene (3-4 days)

**Do first: the use_drop spawn class.** Replace every `dioxus::prelude::spawn(...)` inside `use_drop` bodies with `crate::platform::spawn::spawn_forever_catch_unwind(...)`:
- hooks/use_relay_subscription.rs:246-248; hooks/use_group_subscription.rs:198-217; routes/home/mod.rs:3227-3234; grep `use_drop` repo-wide for any others (qr_scanner cleanup in Batch 6 uses the same primitive).
- Update the doc comment in platform/spawn.rs:6 ("prefer prelude::spawn in component context") to warn that prelude::spawn is **dead code inside use_drop**.

**R1** — notification_dispatcher.rs:
- `DispatcherHandle::create` (:407-419): stop caching `dispatcher.client`; resolve `nostr_client::get_client()` at `unregister` time (:422-427).
- use_relay_subscription.rs/use_group_subscription.rs use_drop (:241-260, :193-211): `sub_state.write().take()` the stored `Arc` before `Arc::try_unwrap` (strong_count → 1) so `handle.unregister()` actually runs.
- `use_relay_subscription_to`: add a generation counter (AtomicU64 per hook); stale subscribe tasks check-and-abort before `sub_state.set`.
- SpawnedSubscription::drop / mostro monitor handles: audit + ensure `shutdown()` is called on teardown (mostro/client.rs:1316 keep the handle in a static session slot; unregister in `mostro::reset_all`).

**R3** — relay/pool.rs `reset_pool_to_defaults` (:60-94): skip force-removal for relays with DISCOVERY capability or present in `DEFAULT_INDEXER_RELAYS`; stop nuking `USER_RELAY_METADATA` here (move to login-time init only). Alternative acceptable: `set_read_only` skips the call entirely (bootstrap already produces defaults+indexers) — pick with R6's flush-ordering change in the same PR. Test: logout → `fetch_events_from_indexers` succeeds.

**R4** — relay/health.rs `poll_relay_health` (:57-112): count failures only for `Disconnected | Terminated | Banned` (and sustained failed `Connecting`); treat `Sleeping | Initialized | Pending` as healthy. Update the stale module doc (:1-13). Test: Sleeping relay accrues no failures.

**R5** — relay/coverage.rs:
- `connect_ephemeral_relays` (:494-509): membership test via parsed `RelayUrl` equality (normalize trailing slash), **status-agnostic** (in-pool counts even if Sleeping); record for removal only URLs where `add_relay` returned `Ok(true)`; don't ignore `Ok(false)`.
- Remove the failed-connect reclaim force-removal of in-pool persistent relays (:577-583).
- routes/home/mod.rs:2583-2669: add feed relays with GOSSIP; track only newly-added URLs.
- use_group_subscription.rs:137 + group_store/fetch.rs:6: GOSSIP (not default READ|WRITE).
- `cleanup_gossip_relays` (:620-638): skip `EPHEMERAL_IN_USE` + active Nest room relays (nest room registry from services/nests_audio room_relays).
- profile_viewer.rs:219-233: predicate `has_gossip() && !has_discovery()` (matches the ephemeral shape actually created).
Tests: persistent NIP-65 relay survives a feed switch + ephemeral cycle; nest relay survives the 5-min sweep.

**R7** — readiness:
- nostr_client/connection.rs `wait_for_gate`: check `HAS_SIGNER` inside the poll loop (abort when it flips false); add an `AUTH_RESTORING` gate set during boot `restore_session_async` (main.rs:252-258) so the pre-signer window waits.
- Post-wait client acquisition: move `get_client()` after the await at the audited sites (facade.rs:210-215 + the 13 others from the audit; facade first — it covers most consumers).
- auth_store.rs `run_post_login_init` (:893-1194): capture a session-generation `AtomicU64` at start; check it after every `.await`; abort the pipeline on mismatch.
- hooks/use_nostr_resource.rs: read `USER_RELAYS_APPLIED` (re-run on flip) + lazy `fetcher()`.

**R8** — notification_dispatcher / subscriptions:
- On `Shutdown`: drain `inner.subscribers` (drop all senders → listeners' `rx.recv()` returns None → OnEnd hooks finally fire) and clear the map.
- Replace the 1000ms re-attach sleeps (notification_dispatcher.rs:311/393, eose_tracker.rs:90, coverage.rs:687) with a `tokio::sync::Notify` signaled by `rebuild_client`.
- subscription_manager.rs `spawn_subscription_opts` (:406-411) + use_relay_subscription_to: pre-generate the `SubscriptionId`, register the dispatcher entry, then `subscribe().with_id(...)` (order swap).
- notifications.rs: clear `SUBSCRIPTION_ID` synchronously in `stop_realtime_subscription` (:216-224); once OnEnd works, replace the one-shot `WaitDurationAfterEOSE(600s)` realtime sub with a re-arm loop (on_end → restart with since = last sync).
- `spawn_etag_qtag_subscriptions` (:432-490): consolidate to ≤5 tracked subscriptions (combined OR filters), keep the ids, unsubscribe on stop.
Tests: rebuild → OnEnd fires; no subscriber leak across rebuild; notifications re-arm after 600s (mock clock).

**R9** — fetching/quorum/targeting:
- nostr_client/fetching.rs `fetch_events_quorum_multi` (:92-255): Drop guard unsubscribing all pool REQs; per-relay EOSE dedup (message `relay_url`); handle `RelayMessage::Closed` (mark relay done; exit when all relays done or quorum reached); `target == 0` → immediate `Ok(vec![])`.
- use_relay_subscription_to (use_relay_subscription.rs:134-135, 181-182): empty `relay_urls` → keep the filter `None` (no subscription) instead of falling back to pool-wide Auto; same for use_mostro_session.rs:58-82 (no Auto broadcast of DM/Mostro filters).
- refusal.rs: don't stamp auth-required refusals while the SDK is authenticating (gate on `HAS_SIGNER` + in-flight auth state); clear `REFUSALS` on login/logout.
- pool.rs:41 `remove_blocked_relays_from_pool`: add `.force()`; admission_policy.rs `admit_connection` (:84-89): refuse blocked relays (check the blocklist).
- specialty.rs:625-627: marketplace relays GOSSIP instead of DISCOVERY (update the comment).

### Batch 6 — crash/abort class (2-3 days)

- **P1**: internal.rs `get_shared_localstore` (:116-128): guard creation with `tokio::sync::OnceCell` (or an async Mutex); write `SHARED_LOCALSTORE` synchronously after the await (never hold the RefCell write across `.await`). Test: concurrent init + publish-persistence access.
- **P2**: use_nest_audio.rs `publish_presence_goodbye` (:184-199): snapshot room data + presence inputs before `spawn_detached`, pass as values (no signal access inside); muting.rs `report_post` (:493-505): snapshot `blossom_store::get_servers()` before spawn. Grep audit for other `spawn_detached` closures touching GlobalSignals/GlobalStores.
- **P5**: cashu/ws.rs: return a `WsSubscription { sub_id, receiver, … }` handle whose `Drop` calls `close_connection` (ws.rs:114 — currently zero callers); move the `WS_CLOSURES` removal in `cleanup_subscription_state` (:103-105) behind a `spawn_local` microtask (clear JS handlers first — current order is already defensive; make the map removal async so the executing closure is invalidated, not dropped mid-flight); break paths in `watch_mint_quote`/`watch_melt_quote` (:823-891) drop via the handle.
- **P6**: components/animated_qr.rs:48-105 — read `generation` via `.peek()` before computing the next value; hooks/use_unsaved_changes.rs:87-98 — `closure_id` via `.peek()`. Tests: effect runs once per external dependency change (no spin).
- **P8**: routes/mod.rs — merge the two scroll-restore effects (:1010-1043); make the `previous_route_key` writer read the current route signal (so it re-runs on navigation); include `sidebar_total_pages` in the sidebar clamp's `use_reactive` tuple (:974-979).
- **P10**: routes/home/mod.rs — move the native NDB `subscribe(SubKey::FollowingFeed, …)` block (:2930-2950) **before** the notifications loop (:2841-2928); stores/ndb/unknown_ids.rs:38-40 `is_empty` includes `event_queue`; drain without discarding concurrent pushes (take the queue, loop until both ids and queue are empty, merge — don't `mem::swap` over a live queue); `send_and_clear` (:137-179): replace unclosed `client.subscribe` with one-shot `nostr_client::fetch` (kind 0 via the indexer path) or tracked+closed subscriptions.
- **P11 crash-adjacent**: geolocation.rs:9-39 — fix the JS (call `resolve`, set `settled`, `clearTimeout`) and decode via `serde_wasm_bindgen` (fix the double-encoding at :79-97); qr_scanner.rs — add `use_drop` → `stop_camera` via `spawn_forever_catch_unwind`; aggregation/streaming.rs:17-44 — remove `Clone` from `InteractionStreamHandle` (fix the 5 call sites to keep one handle); payto_targets_cache.rs:30-96 — RAII guard removes the in-flight entry on drop; singleton guards (OnceLock/AtomicBool) for profiles.rs:1496 `start_profile_sweep`, mostro/cleanup.rs:76, mostro/client.rs:1267, cashu/offline_receive.rs:98; platform/download.rs:96-102 + utils/download.rs:199-205 — defer `revoke_object_url` via `gloo_timers` timeout; voice/recorder.rs:107-121 — auto-stop transitions state + collects the blob (mirror the manual path :147-216); use_reaction.rs:75-81 — move signal reads out of `PartialEq` (compare plain snapshots).

### Batch 7 — Android/JNI + audio polish (1-2 days)

- android_signer.rs: run `call_content_resolver` IPC inside `tokio::task::spawn_blocking` on a dedicated JNI-attached thread (jni 0.21 `attach_current_thread` in the blocking task); bound local refs with `with_local_frame` in the pick loops; add `exception_clear` on error paths (repo-wide helper); `is_null()` checks before `get_string` (mobile.rs:90-126); `already_in_flight` → per-operation nonce in intent extras + response validation for nip04/44 (mirror the SignEvent payload validation at :336-352).
- Normalize pip.rs:23 + nests_audio/android.rs:17 class names to dot form (hygiene — both forms work on ART).
- nests_audio/native.rs: abort replaced decode tasks (SubState replacement aborts the previous handle — dropping an AbortHandle does not abort); `do_start_publishing` checks `self.track` **before** building the input stream; move the ring-buffer `extend`/`drain` work out of the cpal callback (or use a lock-free swap); `get_bridge` read-only pollers don't auto-create bridges (`get_bridge_or_none`).

### Batch 8 — performance & hygiene (2-3 days)

- **M1**: profiles.rs — split `PROFILE_QUEUE_VERSION` (queue length) from `PROFILE_CACHE_VERSION` (cache content); NoteCard/Layout subscribe only to what they render; the author `use_memo` (note_card.rs:113-128) stops calling `queue_profile_request`/`author_metadata.set` during render (move to an effect); NoteCountsSync (note_card.rs:699-768) — equality-guard each `set` (peek-compare); MentionRenderer (mentions.rs:71-98) — in-flight guard + negative cache; routes/dms.rs:273-274 — memoize `two_days_ago` once per mount; dms.rs `send_dm` appends optimistically instead of full `init_dms()` (:601).
- **M2**: services/sync.rs:74-81 — write only on change; music player — gate all evals on `is_playing` (components/music/player/mod.rs:129-156, 441-482; stores/audio/music_player.rs:1549-1616 add change guards); home/mod.rs:3287-3342 — skip the eval when `ENGAGED_IDS` is empty (peek); online_status.rs:34-46 — event listener where possible; ndb/worker.rs — channel-driven wake instead of fixed-interval polls; platform/storage.rs:82-92 — `OnceLock<PathBuf>` for the Android data_dir.
- **M3**: feed_cache_db.rs — batched `put_lru_entry` (single readwrite transaction, mirroring `put_feed_page` :374-436) used by `load_cached_feed` (feed_cache.rs:270-275) and eviction (:436-441); delete dead `touch_items` (:459-471).
- **M4**: cap caches — edit_cache LRU + a `clear_edit_cache()`; notification_event_cache bound; coverage per-pubkey map bound; scroll_restore bound. **Central logout registry**: new `reset_all_account_state()` (stores/account_reset.rs) that calls every account-scoped reset in one place, called from `logout()`; include all confirmed omissions: mostro::admin_keys, user_prefs (subs + cache + stop), bookmarks/pinned_notes/pinned_communities signals, contacts cache, edit_cache, relay/coverage (`clear_coverage` — currently dead code), nip65 OWN_LIST_APPLIED_AT + NIP-51 relay signals, blossom in-memory store, publish queue (per R6), plus the Batch 3/4 additions. Integration test: snapshot all listed signals before logout, assert all `None`/empty after.
- **M5**: README.md + AGENTS.md — CDK 0.18.3 / cdk-redb / rust 1.95 (also the AGENTS.md line claiming `stop_subscriptions()` is called from logout — now true after Batch 3); replace the third-party-client-name comment at mostro/client.rs:679 with an idea-level description; clippy.toml — migrate the remaining raw SDK call sites (home/mod.rs, aggregation/streaming.rs, search/*, mostro/client.rs, cashu/nutzap.rs, group_store) and activate the four commented-out `disallowed-methods` entries. God-file decomposition: **defer** to a follow-up plan (noted only).

---

## 4. Cross-cutting helper summary

| Helper | Built in | Used by |
|---|---|---|
| `publish_verified_replaceable` (verified base + per-kind mutex + tag preservation) | Batch 3 | N2, N3, N6, (list_encryption) |
| `spawn_forever_catch_unwind` for all use_drop cleanups | Batch 5 (primitive already exists) | R1, P11, qr_scanner |
| `validate_invoice` / NIP-57 Appendix-F verifier | Batch 2 / Batch 1 | F1, N5 |
| `reset_all_account_state()` registry | Batch 8 | S8, M4, R2, N3 |
| BUD-11 scoped auth tokens + strict-target send mode | Batch 3 / Batch 4 | N9, S5, S6 |

## 5. Sequencing & dependencies

```
B0 (trivial) ──► B1 (remote spoofing/DoS) ──► B2 (funds) ──► B3 (data integrity) ──► B4 (privacy/secrets) ──► B5 (relay lifecycle) ──► B6 (crashes) ──► B7 (JNI/audio) ──► B8 (perf/hygiene)
                     │                              │                                   │           │
                     │                              │                                   │           └─ S1 CSP lands after S9 moq bundling (in-batch order)
                     │                              └─ publish-queue return API needed by N-series event publishers (B3 assumes it)
                     └─ B5's use_drop/spawn primitive is a prerequisite for parts of B6 (qr camera) and should be pulled forward if B6 is done first
```
R3 + R6 both touch `set_read_only` — land them in one PR (B2's R6 piece coordinates with B5's R3 piece; do the ordering change once).
Total estimate: ~14-19 focused days; B0-B2 (the funds/crash criticals) inside week 1-2.

## 6. Explicitly NOT fixing (refuted by the audit)

- **S4** (NIP-59 unwrap checks): nostr.blue matches the pinned nostr 0.45.5/0.45.6 and reference-client practice. Mirror upstream's checks only when the nostr dependency is bumped (add a TODO comment in signer.rs:81-104 referencing upstream master's nip59 hardening).
- **F6** sub-claims: `02`-prefix prepend (CDK verifies x-only schnorr — prefix stripped), 66-char kind-10019 enforcement (NIP-61 mandates the prefix), `kv_write` UTF-8 panic (returns Err).
- **N9-f** NIP-96 "hashes raw bytes instead of multipart body" — spec mandates hashing the file.
- **P7a** cross-thread JNI UB (`AttachGuard` is `!Send`; Dioxus 0.7 tasks are single-threaded) and **P7b** slash-separated class names (ART resolves both) — normalize names as hygiene only.
- **P8.1** Android back-button breakage (handler sees the current route; up-navigation table exists).
- **R6a** 0-relay `Ok` → Success (unreachable on SDK 0.45.4) — the `success_count == 0` hardening is still included in B2.
- **M1** "DM resubscription every second" (no timer exists); **M4** signer/AI-IDB "missing from logout" (cleared via `set_read_only`).

## 7. Definition of done (per finding)

Code + inline test + all four feature targets check/clippy clean + `cargo test` green + (P-series) release-mode smoke on desktop + (web-affecting) `dx serve` manual smoke. Batches close with a changelog entry under `public/docs/changelogs/{version}.md` per repo convention.
