# Nostr SDK, Relay Routing, NIP-78 Preferences & Data Modeling Guide

Authoritative guide for all `nostr-sdk` 0.45 interactions, relay capability semantics, signer readiness gating, profile loading, account lists, logout resets, unified NIP-78 preference blobs, and Nostr protocol modeling.

---

## 1. Nostr SDK Access Decision Table

Raw `client.fetch_events`, `subscribe`, `stream_events`, `notifications`, and `send_event` are **clippy `-D warnings` build failures** outside allowlisted wrapper modules (`clippy.toml`). Core client/relay/auth/publish-queue/profile/cache modules live in `crates/core/src/stores/` (and are transparently re-exported under `crate::stores::*` in root). Even inside wrappers, `client.fetch_events` is retired in favor of `nostr_client::streaming::collect_stream_events` and the quorum facade (zero `fetch_events` calls remain in the repo).

| You need to… | Use | Never |
|---|---|---|
| Fetch events once (UI/content read) | `nostr_client::fetch(filter, FetchProfile)` (`Fast` 3s / `Ui` 5s / `Std` 10s / `Slow` 15s / `Backfill` 30s / `Search` 5s / `Discovery` 10s w/ 3s `min_collect`) | raw `client.fetch_events(...)` |
| Fetch with explicit client (services, specialty relays) | `nostr_client::fetch_with_client(&client, FetchTarget::Auto/Targeted, profile)` | hand-rolled acquire+wait+fetch |
| Fetch one event by `note1`/`nevent1`/`naddr1`/hex | `nostr_client::fetch_event_by_id(input, profile)` | hand-rolled `Filter::new().id(...)` |
| Load profile metadata (kind 0) | `stores::profiles::{fetch_profile, queue_profile_request}` (`PROFILE_CACHE` → DB → indexers) | `sdk_compat::fetch_metadata` in UI |
| Fetch kind `0`/`10002`/`10050` (metadata/relays/DM relays) | `relay::nip65::fetch_events_from_indexers` (ONLY path reaching DISCOVERY-only indexers) | plain REQs (silently miss indexers) |
| Subscribe from a component | `use_relay_subscription_to` (targeted-capable, pool fallback) | raw `client.notifications()` loops |
| Subscribe from a store/service task | `subscription_manager::spawn_subscription` / `spawn_stream_listener` | hand-rolled spawn+loop |
| Wait for a reply to a sent message (Mostro, Cashu) | `subscription_manager::ReqWatcher` (`open` before send → `wait` / `wait_polling` → `close`) | `subscribe` + `notifications()` + `select!` |
| Stream one filter as events arrive | `nostr_client::streaming::stream_events_from` | raw `client.stream_events` |
| Publish an event | `stores::publish_queue::enqueue_builder` (or `enqueue` for pre-signed / targeted events) | direct `client.send_event` |
| Build a throwaway client (payments, warmup) | `nostr_client::ephemeral::ephemeral_client(keys, relays, caps)` | hand-rolled `Client::builder()` |
| Wait for readiness (signer/relays/any gate) | `nostr_client::wait_for_gate(...)` (`wait_for_signer`, `relay::wait_for_user_relays`) | 50ms poll loops |
| Quorum-EOSE fetch (newest replaceable or full set) | `nostr_client::fetch_newest_with_quorum` / `fetch_events_quorum` | waiting for ALL relays or hand-rolled collector |
| EOSE/quorum thresholds | `nostr_client::eose::{fetch_quorum_threshold, realtime_liveness_threshold}` | re-derived threshold math |

Results from facade fetches are already deduplicated (`BTreeSet` + pool dedup) and re-validated client-side against the originating filter (`Filter::match_event`).

---

## 2. Signer & Relay Readiness Gating

Components fetching or subscribing **on behalf of a signed-in user** MUST gate on signer + relay readiness so subscriptions never fire before NIP-65 relays connect:

- `HAS_SIGNER` (`stores/nostr_client`) — flips `true` synchronously when `set_signer` attaches.
- `USER_RELAYS_APPLIED` (`stores/relay`) — flips `true` only **after** NIP-65 relays are fetched and connected.
- `auth_store::get_pubkey()` returns `Some` immediately from localStorage at boot — it is **NOT** a readiness signal.

**Required pattern** (logged-out users proceed on `DEFAULT_RELAYS`):
1. In async tasks: call `relay::wait_for_user_relays(timeout, context)` (no-op when `!HAS_SIGNER`).
2. In `use_effect`: reactively read `HAS_SIGNER` + `USER_RELAYS_APPLIED` and early-return when `has_signer && !relays_applied`.
3. In `use_relay_subscription` / `use_relay_subscription_to`: pass `None` until `!has_signer || user_relays_applied`, then `Some(filter)`.
4. For sign-requiring actions (NIP-98, publish, react): check `*HAS_SIGNER.read()` / `get_signer().is_some()` and disable the control while false.

**Signer invariants** (`stores/signer.rs` — `BlueSigner`):
- Sign operations are async and may never resolve (dismissed NIP-07, timed-out NIP-46); always handle timeout/dismissal at call sites without hand-rolled retries.
- Never log private keys or surface a NIP-46 session keypair as the user's pubkey.
- All encryption (NIP-44, legacy NIP-04, NIP-59 gift-wrap) goes through `BlueSigner`.
- All NIP-46 remote signer sessions (`restore`, `bunker://`, `nostrconnect://` QR, proxy reapply) construct via `auth_store::nip46::build_nostr_connect` so native SOCKS5/Tor proxy options and `BlueAuthUrlHandler` stay unified.

**Reference implementations**: `routes/home/mod.rs`, `routes/dms.rs` (canonical triple-gate), `hooks/use_lists.rs`, `stores/ui/notifications.rs`, `stores/user_prefs/load.rs`, `stores/auth_store/`.

---

## 3. Relay Routing, Taxonomy & SDK 0.45 Semantics

| Category | Source | Holds | SDK Flags |
|---|---|---|---|
| Default/General | `pool::DEFAULT_RELAYS` | General events; bootstrap pool for logged-out users | `READ\|WRITE` |
| **Indexer** | User kind `10086` NIP-51 list (`INDEXER_RELAYS`), fallback `nip65::DEFAULT_INDEXER_RELAYS` | **kind `0`, `10002`, `10050`** profile/relay directory | **`DISCOVERY`-only** |
| NIP-65 | User kind `10002` (`USER_RELAY_METADATA` + `RELAY_COVERAGE`) | Write = author outbox; Read = author inbox | `READ` and/or `WRITE` |
| DM | NIP-17 kind `10050` (`DEFAULT_DM_RELAYS`) | Encrypted gift-wrapped DMs | `GOSSIP` / `READ` |
| Search | NIP-50 kind `10007` (`DEFAULT_SEARCH_RELAYS`, default `wss://search.brainstorm.world`) | Full-text & Brainstorm WoT search (`SearchRelayDialect`) | `GOSSIP`-only |
| Attestation | `specialty::urls::ATTESTATION` (`wss://relay.attestr.xyz`) | Attestations & Trusted Lists (`31871–31874`, `11871`, `30392–30395`) | `GOSSIP`-only |
| Knowledge Base | `specialty::urls::KNOWLEDGE_BASE` (`wss://thecitadel.nostr1.com`, `wss://theforest.nostr1.com`) | NKBIP publications (`30040`/`30041`), citations (`30–33`), directories (`30045`), embeddings (`1987`), community specs (`30817`/`30818`) | `GOSSIP`-only |
| Wiki Discovery | `specialty::urls::WIKI_DISCOVERY` (`wss://relay.wikifreedia.xyz`, `wss://thecitadel.nostr1.com`, `wss://nostr.wine`) | NIP-54 wikis (`30818`), redirects (`30819`), merge requests (`818`), curated relay/author lists (`10101`/`10102`) | `GOSSIP`-only |
| Specialty | `specialty::urls` (video/GIF/radio/music/live/marketplace/Mostro) | Domain-specific events | `GOSSIP`-only or `READ\|GOSSIP` |
| NIP-51 Private Relay Lists | Kinds `10006` (Blocked), `10007` (Search), `10012` (Favorite), `10013` (Outbox), `10086–10089` | Public `relay` tags ∪ NIP-44-encrypted `.content` (never gift-wrap!) | varies |

**SDK 0.45 `RelayCapabilities` rules** (verified against `/home/patrick/nostr` `v0.45`):
- Plain `stream_events()` / `fetch()` / `subscribe()` query **only `READ`** relays — they **cannot reach `DISCOVERY`-only indexers**. Always use `relay::nip65::fetch_events_from_indexers` for kind `0`/`10002`/`10050`.
- Plain `send_event(&event)` uses gossip routing (author outbox + p-tag inbox + `WRITE`); `.broadcast()` hits only `WRITE`.
- User's **own** kind `0`, `10002`, `10050` events MUST also advertise to indexers via `relay::nip65::publish_event_to_indexers` (do NOT give indexers `WRITE`).
- `client.relays()` returns only `READ|WRITE`; use `.all()` or `.with_capabilities(...)` to include indexers.
- **Sparse knowledge fetches & `naddr` relay hints**: Use `FetchProfile::Discovery` (`min_collect = 3s`) when querying `KNOWLEDGE_BASE` or `WIKI_DISCOVERY` relays so fast empty general relays do not short-circuit slower specialty relays. Always preserve relay hints embedded in `naddr1…` / `nevent1…` (`nostr_client::fetch_event_by_id` passes decoded hints directly to targeted relay fetches via `ensure_connected_with_capabilities_bounded(..., Some(RelayCapabilities::GOSSIP), ...)`). Never pass `AddRelay::opts(...)` (clobbers native SOCKS5/Tor proxy — clippy error).
- **Client rebuild**: SDK 0.45 attaches signers at build time (`ClientBuilder::authenticator`). `rebuild_client` (private to `stores/nostr_client`) swaps clients on login/logout while sharing DB + gossip store across rebuilds; `NotificationDispatcher` multiplexes notifications app-wide and `Monitor` drives relay health signals. Note on Web SQLite WASM (`sqlite-wasm-rs 0.5.5`): `FTS5`/`RTREE` are compiled unconditionally by upstream `sqlite-wasm-rs`'s `build.rs` (audited and intentionally left unvendored).
- **Marmot / NIP-EE OpenMLS split**: MIP-04 pure AES-GCM/HKDF encrypted media (`marmot_media`) lives in `crates/protocol`, while Post-Quantum (`0x0020` ML-KEM-768 + ML-DSA-44) RFC 9420 OpenMLS (`openmls`, `hpke-rs-rust-crypto`, `k256`), `0xF2E1` Blossom external ratchet trees, and MIP-05 `marmot-push-v2` (`446–449`, per-leaf `0xF2E3` capability, `XWingDraft06` HPKE `2,170 B` chunks) live in `crates/marmot` (in-process on native) and run inside the lazy `/marmot-worker.js` (`crates/marmot-wasm` → `public/marmot-sdk/`) sidecar on Web WASM, leaving main-thread `stores/social/marmot_store/` responsible for NIP-07/NIP-46 signing, kind `30443` KeyPackage publishing, NIP-59 Welcome unwrapping, and kind `445` relay subscriptions.
- **Adaptive Relay Engine, NIP-43/45/86 & Health Checkup**:
  - **Adaptive refusal pacing (`stores/relay/refusal.rs`)**: Parses NIP-01 trailing `retry-after` ms per command lane (`REQ`/`EVENT`/`COUNT`), honors relay-reported max filter limits, learns `disallowedKinds` from `CLOSED` frames, and splits oversized filter sets into sibling REQs.
  - **NIP-45 `COUNT` (`services/aggregation/counting/nip45.rs`)**: Uses `relay.notifications()` `COUNT` wrapper with one-shot NIP-42 AUTH wait/retry, adaptive rate-limit tracking, and exact event-fetch fallback (HLL union merging intentionally deferred pending SDK `RelayMessage::Count` HLL support).
  - **Active 3-Client Relay Health Checkup**: Isolated authenticated, anonymous, and throwaway-stranger clients verify connect, NIP-11, expiring NIP-40 write probe, stranger inbox delivery, DM read-privacy audit, NIP-50 search, and NIP-09 cleanup from `/settings/relays` and `/relays/:relay_id`.
  - **NIP-86 Relay Management & NIP-43 Membership**: `crates/protocol/src/nips/{nip86,nip43}.rs` implement all 32 standard NIP-86 JSON-RPC methods (NIP-98 payload-hash auth, strict `application/nostr+json+rpc` headers) and NIP-43 membership/role verification (`13534`/`33534`/`8000`/`8001` verified against `nip11.self` + `["-"]`, plus `10010`/`28934`/`28936`), surfaced on `/relays/:relay_id`.
- **Real-Time Call Signaling (`NIP-AC`), Push (`3079–3083`), NIP-03 OTS & BUD-11**:
  - **NIP-AC (`crates/protocol/src/nips/nip_ac.rs`, `crates/core/src/stores/call_store.rs`)**: Ephemeral `kind:21059` wraps (no `kind:13` seal, real-time `created_at`, single `p` tag) + signed `kinds 25050–25055` with `<= 20s` freshness cutoff, two-layer ICE buffering, deterministic mesh/glare tie-breakers, and TURN-only relay privacy mode when proxy/Tor is active.
  - **Encrypted Push (`crates/protocol/src/nips/nip_push.rs`)**: NIP-44 encrypted push control events (`3079`/`3080`/`3083`, `< 7d` expiration) and HTTP Push Relay (`22242` → `p`-tag-stripped `1059` wakes), integrated with Android flavor-isolated UnifiedPush (`mobile`) / silent-wake FCM (`playstore`).
  - **NIP-03 OpenTimestamps (`src/stores/social/ots_store.rs`)**: Persists pending calendar stamps locally, polls `<calendar>/timestamp/<commitment>` in the background, publishes `kind:1040` (with relay hint + `k` tag) strictly after Bitcoin confirmation, and renders verified badges on `NoteCard`.
  - **Blossom BUD-11 `401` Read-Auth & Deep Local Search**: `ResilientImage` / `blossom_store` support reactive host-consented `401` `t=get` read-auth for gated blobs; `local_search.rs` queries `nostrdb` FTS / SQLite / paged scans without a 400-event cap using word-boundary `-exclude`, extended query grammar (`OR`, `to:`, `label:`, `group:`, NIP-73 scopes), and NIP-78 Saved Searches.
- **Interactive NIP-42 AUTH** (`stores/relay/auth_coordinator.rs` + `RelayAuthBanner`): Tier 1 auto-approves user lists & joined NIP-29 groups; Tier 2 honors persisted `AllowAlways`/`DenyAlways`; Tier 3 prompts interactively (`Allow Once` / `Always` / `Never`).

### Batched Profile Loading (`stores/profiles.rs`)

- UI reads `get_cached_profile_tracked(&pk)` / `get_profile_tracked(&pk)` (O(1) `PROFILE_REGISTRY` `GlobalEntityStore`); non-UI reads `get_cached_profile()`.
- Cards enqueue missing pubkeys via `queue_profile_request(pubkey)`; the shell drains after 200ms into one chunked `fetch_profiles_batch_native` call (kinds `[0, 10002, 10050]` from indexers, chunk size 200, feeding `RELAY_COVERAGE` and `PROFILE_EXHAUSTED` 5-min cooldown).

---

## 4. Publish Queue, Account Lists & Logout Hygiene

- **Publish Queue** (`stores/publish_queue/`): Coalesces replaceable/addressable events (`is_replaceable() || is_addressable()`), signs via `BlueSigner`, and retries. Always call `enqueue_builder` / `enqueue_builder_tracked` / `enqueue` directly — never wrap per store.
- **Account Lists** (`replaceable_publish::publish_verified_replaceable` + `OptimisticListSync<L>`): Mutate account lists (follows, bookmarks, pins, mutes, emojis, subscriptions) strictly as **deltas** over the newest fetched version, preserving unknown tags. Never republish a whole list rebuilt from an in-memory signal (causes cross-device data loss and account-isolation leaks).
- **Logout Reset Registry** (`stores/account_reset.rs`):
  - Every account-scoped in-memory static is reset in `reset_all_account_state` (called from `auth_store::logout` after `clear_auth` and queue drain) and added to the `LISTED` contract test.
  - Every `Signal::global(` / `GlobalSignal::new(` / `Global::new(` across `src/` and `crates/*/src/` MUST be classified in `CLEARED_AT_LOGOUT` or `NOT_CLEARED_AT_LOGOUT` (`every_global_signal_is_classified` fails otherwise).
  - Keep memory resets pure signal writes (split disk cleanup outside the contract-tested half).

---

## 5. Unified NIP-78 Preference Blobs (`stores/user_prefs/`)

Two encrypted kind-`30078` blobs share one generic `PrefsBlob` / `BlobSlot` engine (`load.rs`, `save.rs`, `sidecar.rs`):

- **`nostr.blue/prefs`** (`UserPrefsBlob`, NIP-44 to self via main signer): settings, `sidebar`, `fast_pass`, `create_menu`, reactions, AI credentials, notification read-pointer, and terms flags.
- **`nostr.blue/p2p`** (`MostroPrefsBlob`, NIP-44 to self via Mostro wallet BIP-32 HD key `m/44'/1237'/38383'/0/0`): Mostro settings, node config, bounded last-50 trade history (+ spillover `nostr.blue/p2p/trades-archive`).

**Rules**:
1. **Load once**: `user_prefs::migration::load_preferences()` (from `run_post_login_init`) reads unified blobs first and falls back to legacy per-store d-tags only when a blob is absent. Never call legacy loaders directly.
2. **Pubkey-scoped cache**: Hydrated synchronously at boot in `main.rs` right after `auth_store::init_auth()` from `nostr.blue/prefs/{pubkey}`, and refreshed on initial load, optimistic local save, and live cross-device subscription updates.
3. **Preserve disabled-feature fields**: Store customizable shortcut/action lists as forward-compatible string IDs (`Vec<String>`) and carry disabled-feature fields in `PRESERVED_DISABLED_FIELDS` so lean or `playstore` builds never erase `mostro`/`cashu`/full-build preferences on save.
4. **Save & live sync**: Write signals optimistically + cache locally, then call `enqueue_main_from_signals()` (2s debounce via `spawn_forever_catch_unwind`) or `publish_main_now()` for explicit user confirmations. Self-published events are skipped via `LAST_PUBLISHED_EVENT_ID`.

---

## 6. Protocol Documentation & Nostr Data Modeling

**Source of truth for supported specs**: `crates/protocol/src/nips_registry/registry.rs` (`SUPPORTED_SPECS`, 165 canonical specs rendered at `/nips`).

| Protocol | Upstream Reference |
|---|---|
| NIPs | `mcp__nostrbook__read_nip` / [nostr-protocol/nips](https://github.com/nostr-protocol/nips) (`assets/docs/nips/nip_*.md`; uppercase hex `5A.md`, `EE.md`; incl. official `43`, `86` and external drafts `41`, `101e`, `AC`, `B1`, `BC`, `OA`) |
| **NBIPs** (*Nostr Blue Improvement Possibilities*) | [patrickulrich/nostr.blue](https://github.com/patrickulrich/nostr.blue/tree/main/assets/docs/nips) (`NBIP-01` Pinboards `30067/39067`, `NBIP-02` NIP-52 Calendar Extensions `31926/31927`, `NBIP-03` Unified Encrypted NIP-78 Preferences `30078`, `NBIP-04` Stealth Private Lists & Private Outbox `10013/30078/30029/10026`, `NBIP-05` Bitcoin Cash Tips & CashAddr Discovery `9323/10133`) |
| Community | `SpecType::Community` (14 external community specs: `NIPs on Nostr` `30817`, `Attestations` `31871–31874/11871/30392–30395`, `Music Tracks` `36787`, `Music Playlists` `34139`, `Stories & Close Friends` `20/22/1417/30000`, `Internet Radio` `31237–31240`, `Recipes` `30023`, `Entity Star Ratings` `34259`, `GeoJSON Places` `37515/38381/31555`, `Scruple Tips` `10022/9322`, `CLINK` `21001–21003`, `Encrypted Push` `3079/3080/3083`, `MIP-05 Marmot Push` `446–449`, `Interactive Napplets (5D)` `15129/35129/5129` — each archived locally at `assets/docs/nips/`) |
| NUTs | [cashubtc/nuts](https://github.com/cashubtc/nuts) (`11`/`12`/`14` live under `legacy/` upstream) |
| BUDs | [hzrd149/blossom/buds](https://github.com/hzrd149/blossom/tree/master/buds) |
| Market | [GammaMarkets/market-spec](https://github.com/GammaMarkets/market-spec) (Open Markets NIP-99 + Event Markets `30409`/`3841`/`30410`) |
| DIPs | [damus-io/dips](https://github.com/damus-io/dips) (`DIP-03` Private Zaps) |
| **NKBIPs** | Authoritative 8-spec Nostr-native series (`01`–`08`) by Silberengel — see [`docs/guide/nkbips.md`](nkbips.md) for verified big-endian `naddr`s, relays, and fragile-relay caveats. Supported (`SUPPORTED_SPECS`): `01` Curated Publications (`30040`/`30041`), `02` Vector Embeddings (`1987`), `03` Citations (regular kinds `30–33`, addressed by `nevent`, **never** `naddr`), `04` Directories (`30045` only — public/NIP-44 private), `06` Nostr MIME Types (`m`/`M` tags), `08` Book Wikilinks (`book::` macro). Archived reference-only in `docs/specs/nkbip/`: `05` JWT (`13004`) and `07` Blossom Piece Indexes (`32176`). Never link the lapsed legacy `.com` wiki domain (`wikistr.imwald.eu` is the live mirror); `limina1/NKBIPs` is only the outdated 2024 historical draft. |

**Spec governance & long-term archiving rules**:
- **NBIP vs. Community rule**: When `nostr.blue` pioneers an unstandardized kind or tag extension with no official NIP home, assign the next `NBIP-XX`, bundle `assets/docs/nips/nbip_XX.md` (with GitHub origin link + optional live `kind 30817` `event` `naddr`), and cross-link from any parent official NIP's `impl_notes`. Never claim external community `30817` or external repo specs as NBIPs — register those under `SpecType::Community`.
- **Long-Term Local Spec Archive Rule**: Every spec `nostr.blue` depends on is archived locally in git so single-relay Nostr specs can never vanish: supported specs (all 8 families, including `Community` fallbacks) live in `assets/docs/nips/` (enforced 1:1 with `SUPPORTED_SPECS` by `test_all_notes_files_exist_and_are_synced_on_disk`), while fragile reference-only specs (`NKBIP-05`, `NKBIP-07`) live verbatim in `docs/specs/nkbip/`. Refresh upstream snapshots via `./scripts/sync-specs.sh`.

**Modeling rules**:
- **Pre-flight**: Always check existing NIPs/kinds before designing a feature; extend an existing kind via tags rather than inventing custom kinds.
- **Kind ranges**: Use SDK helpers (`event.kind.is_replaceable()`, `is_addressable()`) — regular `1000–9999` (plus NKBIP-03 `30–33`), replaceable `0, 3, 10000–19999`, addressable `30000–39999`, ephemeral `20000–29999`.
- **Tags**: Read tags through `utils::event` (`tag_value`, `tag_values`, `imeta_*`, `build_naddr`). Relays only index single-letter tags (`#t`, `#d`, `#p`, `#e`, `#a`, `#w`, `#b`). Put structured/queryable data in tags, not `content`. For 4-element `a` tags (NKBIP-01 `event_id` version pins, NIP-54 `fork`/`defer` markers, NKBIP-04 labels), use `Tag::custom("a", vec![coord, relay_hint, fourth])` rather than `Tag::coordinate(...)`.
- **NIP-54 `d`-tag normalization**: Preserve digits and Unicode letters while lowercasing and collapsing non-letter/non-digit runs to `-` (`crates/protocol/src/nips/nip54.rs`) — never strip digits (e.g., `nkbip-01`, `web3`, `nip-54` must survive intact).
- **Custom kinds**: Always include a NIP-31 `alt` tag.
- **NIP-19**: Route NIP-19 identifiers at URL root (`/npub1…`, `/note1…`, `/naddr1…` via `AddressViewer`), parse via `utils::nips::{nip19, nip19_urls}`, and always decode bech32 → hex/coordinate before building a `Filter`. Encode `naddr` kind TLV in big-endian (de-facto ecosystem convention matched by `nostr 0.45`).
