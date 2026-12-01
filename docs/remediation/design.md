# nostr.blue Validated-Issues Remediation

*   **Author:** Patrick
*   **Status:** Draft
*   **Date:** 2026-12-01

--------------------------------------------------------------------------------

## Overview

nostr.blue is a multi-platform Nostr client (Rust + Dioxus: WebAssembly for the
web, WebView for Android, native Linux desktop) that carries user money and
identity: a Cashu ecash wallet, Lightning/LNURL payments, Mostro P2P exchange,
and multi-account signers. An external review of the codebase was audited
against the exact compiled dependency versions (dioxus-core/hooks/signals
0.7.10, nostr 0.45.5, nostr-sdk 0.45.4, cdk/cdk-common 0.18.3,
lightning-invoice 0.34.1, ammonia 4.2.0) across 10 section audits. The audit
confirmed ~32 findings in full, ~18 partially, and refuted 1.

The confirmed defects cluster into seven classes:

1.  **Remote-triggerable spoofing** — forged edits, community moderation, zap
    receipts, and Mostro daemon responses are trusted without verification.
2.  **Funds safety** — invoices are paid after partial validation; the Cashu
    wallet deletes money-bearing state on the wrong conditions; wallet events
    double-publish or never fire; external-signer users get a non-deterministic
    seed.
3.  **User-data integrity** — replaceable list events publish from unverified
    bases and can clobber the user's remote state.
4.  **Privacy and secret handling** — an HTML injection chain in markdown
    rendering; gift-wrapped DMs broadcast to all WRITE relays; auth given to
    untrusted relays; secrets persisted or logged in plaintext. The page
    loads scripts from a CDN origin outside our control and downloads are
    unbounded (S9).
5.  **Relay lifecycle and subscription hygiene** — cleanup tasks that never
    run, subscriber leaks across client rebuilds, pool resets that evict
    indexers and user relays.
6.  **Crash/abort defects** — UTF-8 slice panics on remote input, dead
    `use_drop` spawns, init races, release-mode `panic = "abort"` divergence.
7.  **Android/JNI and audio platform defects** — blocking IPC on the wrong
    thread, unbounded local references, muted-state violations in Nests.

This design defines the remediation of every validated finding
(partially-valid findings are fixed for their validated sub-claims only; the
refuted findings are fenced off under Non-Goals). The remediation is a hardening
program, not a feature. Its architecture is:

*   a **nine-batch sequence** (B0 one-line criticals → B1 remote spoofing/DoS
    → B2 funds safety → B3 data integrity → B4 privacy/secrets → B5 relay
    lifecycle → B6 crashes → B7 JNI/audio → B8 performance/hygiene), ordered
    by user risk and by which fixes depend on which primitives;
*   **five cross-cutting helpers** built once and reused across findings
    (verified replaceable publish, surviving-scope cleanup spawn, invoice and
    NIP-57 verifiers, an account-state reset registry, scoped auth tokens plus
    strict-target sends);
*   a **per-finding definition of done** bound to the repository's validation
    ladder (the normative statement is Verification architecture; briefly:
    four feature-target checks, clippy `-D warnings`, `cargo test`,
    release-mode smoke for the crash and cleanup classes, per-batch
    changelog).

## The Problem

Each class below is stated as what a nostr.blue user can lose today. All
file:line references were verified during the validation audit; the fix APIs
were confirmed against the pinned dependency sources.

Finding IDs follow the validation audit's series: **N** remote-triggerable
spoofing and data-integrity, **F** funds safety, **S** privacy and secret
handling, **R** relay lifecycle and subscription hygiene, **P** crash/abort,
**M** performance and hygiene; sub-letter suffixes (N7d, S9a) are
sub-findings. The authoritative per-finding registry (definitions, file:line
anchors, fix-enabling API table) is the predecessor plan — see Additional
Resources; copy it into the repository alongside this document before B0
begins.

### Money can be lost, destroyed, or miscounted

*   Zap receipts (kind 9735) are displayed after reading the `bolt11` amount
    only. Nothing verifies the receipt's signature against the recipient's
    LNURL `nostrPubkey`, the invoice currency, the expiry, or that the
    description hash matches the zap request. A forged receipt can inflate a
    displayed zap total or impersonate a zapper (N5).
*   Invoices are paid after parsing the amount string at 10+ payment sites
    (zap modal, shop checkout, bounties, git zap distribution, Mostro hold
    invoices). No site checks currency (testnet invoices pass), expiry, exact
    expected millisatoshis, or the zap description hash before calling
    `nwc_store::pay_invoice` (F1).
*   The Cashu wallet deletes proofs that are still `Pending` at the mint
    (F3), drops mint quotes the mint itself has already marked `Paid` when the
    client-side expiry margin passes (F4), and its wallet-state events either
    fire twice or never — leaving orphaned history entries and placeholder
    event ids that break token-event linkage (F5).
*   A wallet created under an external signer (NIP-07/46/55) derives a fresh
    random seed each session, so the "backup phrase" shown to the user changes
    between sessions and cannot restore the funds it claims to back up (F2).

### User data can be silently overwritten or forged

*   Mutes, blocks, follows, bookmarks, and pinned notes are
    replaceable/addressable events. Mutations publish from whatever is in memory; when the
    relay fetch backing the mutation fails or returns empty, the client
    publishes from a stale or empty base and overwrites the user's remote list
    (N2, N3). Private-list content is reconstructed as bare tags instead of
    round-tripping, so entries silently disappear (list_encryption).
*   Badge awards display without checking that the award's issuer matches the
    badge definition or that the recipient matches the `p` tag (N6). Community
    moderation events mutate caches without checking the sender is a moderator
    (N4). Edit events (kind 1010) apply without checking the editor is the
    original author (N1).
*   Preference blobs (NIP-78) race: version-watcher effects fire before load
    completes and can publish empty or stale snapshots; the save path leaves
    `in_flight` stuck; live-sync subscriptions documented as wired into
    login/logout have zero callers (N8).

### Users can be spoofed, and their activity exposed

*   Markdown rendering autolinks bare URLs with a post-sanitize regex rewrite
    and decodes entities in mermaid blocks; the two combine into a working
    HTML injection chain reachable from any note content (S1). External anchor
    hrefs are rendered without scheme checks at 8+ sites (S9a).
*   Mostro responses are trusted from any sender — a forged PayInvoice or
    restore event can poison trade state (S2). Shop order status updates are
    accepted without checking the merchant's pubkey (S6).
*   Gift-wrapped DMs (NIP-59) are broadcast to every WRITE relay instead of
    being targeted to the recipient's kind-10050 inbox relays, disclosing who
    is talking to whom (S5). NIP-42 AUTH is answered for any relay the pool
    happens to reach — including untrusted hint/gossip relays — disclosing the
    user's pubkey (S10).
*   Secrets sit in plaintext: `nsec`, NWC URIs, Google OAuth access tokens,
    AI provider API keys, and wallet seeds are persisted without file mode
    restrictions and appear in logs and Debug output (S3, S8). Cloud backups
    derive their key from a hash with no passphrase KDF (S3).
*   A promoted Nest speaker's audio starts publishing without a consent
    dialog and unmuted (S7).

### The client leaks resources and crashes

*   Tasks spawned inside `use_drop` via `dioxus::prelude::spawn` are silently
    never polled, so relay subscriptions, cameras, and cleanup logic never
    shut down (R1). Missing singleton guards, deferred releases, and
    render-time mutations re-run or leak work (P11). Client rebuilds on
    login/logout drop dispatcher subscribers without firing their `OnEnd`
    hooks (R8).
*   `std::time::SystemTime::now()` panics under WASM (P3); multibyte string
    slicing panics on crafted URLs, keyset ids, and commit hashes (P4);
    wallet localstore init races (P1); release builds use `panic = "abort"`,
    so `catch_unwind` paths that pass in dev abort in production (P-series
    release-mode smoke requirement).

### Why this is a design problem, not 50 bug tickets

The findings share root
causes: publishing from unverified bases, mutating sanitized output after the
sanitizer, cleanup primitives that die with their component scope,
capability-blind relay targeting, and string handling that assumes ASCII.
They share fixes: the same verified-publish helper serves mutes, follows,
bookmarks, and pins; the same surviving-scope spawn serves subscriptions,
cameras, and monitors; the same invoice verifier serves every payment site.
Landing them as unrelated patches would re-implement each helper several
ways and sequence the shared primitives after their consumers. The design's
job is to define the helpers, their contracts, and the order they land.

## Goals

*   **G1 — Spoofing rejected before display.** Forged kind-1010 edits,
    kind-4551/34551 moderation, kind-9735 zap receipts, non-daemon Mostro
    responses, and non-merchant shop updates are rejected by verification
    before caching or rendering. External anchors render only for `http(s)`
    URLs with `rel="noopener noreferrer"`. AUTH is answered only for
    user-approved pool relays.
*   **G2 — Funds state is only destroyed on mint-confirmed terminal state.**
    Every invoice is validated (Bitcoin currency, not expired, exact expected
    millisatoshis, description hash for zaps) before any payment call.
    Pending proofs and paid quotes survive cleanup; wallet events publish
    exactly once with the queued `EventId` propagated; the wallet seed is
    deterministic across sessions for external-signer users and persisted in
    the NIP-44-encrypted wallet event.
*   **G3 — List mutations publish from a verified base.** All
    replaceable/addressable list mutations go through one helper (per-key
    mutex, DB-first newest-event fetch merged with a bounded relay probe,
    fail-closed on fetch error, verbatim preservation of unknown tags and
    `.content`, offline mutations marked and conflict-checked at next sync).
    Logout resets every account-scoped store through one registry with an
    integration test asserting all listed signals are empty afterward.
*   **G4 — Secrets stay contained.** Markdown output is produced by
    event-level autolinking and passes a final sanitizer pass with no
    post-sanitize mutation. Gift-wraps are targeted to resolved receiver
    inboxes and never broadcast. Cloud backups use scrypt-derived passphrase
    keys with versioned bundles. Secret files are written atomically with
    `0o600`; sensitive in-memory strings are zeroized.
*   **G5 — Cleanup actually runs.** Every `use_drop` cleanup uses
    `spawn_forever_catch_unwind`; dispatcher drains subscribers on Shutdown
    so `OnEnd` hooks fire; rebuild re-attach is epoch-guarded and
    event-driven — `rebuild_client` bumps a client-generation `AtomicU64`
    inside the client-swap critical section and calls `notify_waiters()`,
    and consumer loops re-check their generation before awaiting (the ~30 s
    watchdog replaces the 1000 ms sleep-poll); quorum fetches dedup EOSE
    (end-of-stored-events, the relay's historical-batch terminator) per relay
    and handle `Closed`; pool resets keep DISCOVERY/indexer and user NIP-65
    relays.
*   **G6 — Remote input cannot panic the client.** No unchecked multibyte
    slicing on remote input (`safe_slice` at all sites); WASM-safe clocks;
    single-owner stream handles; RAII guards for in-flight maps; release-mode
    desktop smoke added to the ladder for crash-class fixes and B5
    cleanup-class fixes.
*   **G7 — Process discipline.** One small commit per finding; the validation
    ladder (Verification architecture) green before every commit; an inline
    unit test per fix that has unit-testable logic (pure wiring/config/doc
    changes are exempt); a changelog entry per batch under
    `public/docs/changelogs/{version}.md`; no third-party client names in any
    comment, commit, or shipped doc.

## Non-Goals

*   **Fixing refuted findings.** The audit refuted: S4 (NIP-59 unwrap checks
    — nostr.blue matches the pinned nostr 0.45.5 and reference-client
    practice; upstream hardening is mirrored only when the dependency is
    bumped, via a TODO in `signer.rs`); F6 sub-claims (`02`-prefix prepend,
    66-char kind-10019 enforcement, `kv_write` UTF-8 panic); N9-f (NIP-96
    hashes raw bytes — spec-mandated); P7a (cross-thread JNI UB — the guard
    is `!Send` and Dioxus 0.7 tasks are single-threaded) and P7b
    (slash-separated class names — ART resolves both; name normalization is
    hygiene only); P8.1 (Android back-button); R6a (0-relay `Ok` —
    unreachable on SDK 0.45.4, though the `success_count == 0` hardening
    still lands; the reachability claim is re-verified against nostr-sdk
    0.45.4's relay send paths when B2 starts); M1 "DM resubscription every
    second"; M4's *signer/AI-chat-history* sub-claim (the signer is dropped
    by the rebuild and the AI chat-history IndexedDB is already cleared in
    `logout()` — `auth_store.rs:1416`; the S8/B8 additions clear *other*
    account-scoped state — the AI-provider credentials store, Mostro admin
    keys, prefs cache keys — which are validated omissions).
*   **Partially-valid findings beyond their validated sub-claims.** F6 is
    fixed for the validated subset only (recovery alignment, DB scoping, lock
    normalization, quote-store migration, keyset length acceptance).
*   **God-file decomposition.** Deferred to a follow-up plan; this design
    only notes it.
*   **Dependency bumps as the fix mechanism.** All fixes are in-repo against
    the pinned versions (e.g., the NIP-57 verifier is built in-repo because
    nostr 0.45.5 ships builders only). The single planned new direct
    dependency is `scrypt` 0.12.0, already compiled in the graph.
*   **Re-architecting** the Cashu wallet, publish queue, or relay pool beyond
    the targeted fixes each finding requires.
*   **New features.** Behavior is preserved except where the defect was the
    behavior (e.g., muted-on-publish in Nests).
*   **Applying the repository naming rule retroactively to protocol wire
    values.** `mialuna.story` is a label value and stays.

## Open Questions

One question is deferred by design:

*   **The deferred question (S1):** verifying the baseline CSP directive set
    for `index.html` (stated in the B4 entry) against the vendored bundle —
    tuned after the S9 MoQ vendoring removes the esm.sh import (CSP lands
    last within B4, after the vendor bundle exists).

Resolved during drafting: D1 and D2 are recorded under Decision points;
preferences inherited from the predecessor plan are recorded under
Decisions inherited. Rejected alternatives are recorded under
Alternatives Considered.

## Critical User Journeys (CUJs)

### CUJ 1: Forged zap receipts are not displayed

*   **Given**: a user viewing a note whose zap totals are rendered from kind
    9735 receipts, with the recipient's LNURL metadata cached.
*   **When**: a forged receipt arrives (wrong zapper pubkey, testnet invoice,
    description hash mismatch, or amount not matching the invoice).
*   **Then**: the NIP-57 verifier rejects it; the displayed zap total and
    zapper identity remain driven only by verified receipts.

### CUJ 2: Logout leaves no account state behind

*   **Given**: a signed-in user on a shared device (signer attached, prefs
    loaded, publish queue may hold retries, Mostro keys present).
*   **When**: the user logs out.
*   **Then**: the central registry resets every account-scoped store (signer
    and its persisted info, prefs caches and live-sync subscriptions,
    bookmarks/pins, contacts cache, edit cache, relay coverage, NIP-51 relay
    signals, Mostro admin keys, AI-provider store, publish queue), and
    indexer-based fetches still work for the next account.

### CUJ 3: Backup phrase is stable for external-signer users

*   **Given**: a Cashu wallet created with a NIP-07/55 external signer.
*   **When**: the user reveals the backup phrase, reloads the app, and
    reveals it again.
*   **Then**: both derivations come from the seed persisted in the
    NIP-44-encrypted wallet event and are identical.

### CUJ 4: A paid quote near expiry is still minted

*   **Given**: a user who paid a mint quote and whose client comes back
    online after the client-side expiry margin has passed.
*   **When**: the wallet syncs with the mint.
*   **Then**: the quote's mint-side `Paid`/`Issued` state is checked before
    any expiry gate, the tokens are minted, and the history event fires.

### CUJ 5: A relay miss does not clobber the mute list

*   **Given**: a user with private mutes stored as an encrypted NIP-51 list.
*   **When**: the user un-mutes someone while the backing relay fetch fails.
*   **Then**: the mutation aborts with a visible error; the remote list is
    unchanged; a retry after connectivity succeeds from the newest base.

### CUJ 6: Speaking in a Nest requires consent and starts muted

*   **Given**: a listener in a NIP-53 Nest audio room.
*   **When**: the host promotes them to speaker.
*   **Then**: an invitation dialog appears; no publish task or audio starts
    until accepted; publishing starts muted with the microphone engine muted
    first; `service_url` must be joinable (https + public) at join and
    promote time.

### CUJ 7: A second account's wallet survives the first account's migration

*   **Given**: a shared device where account A logs in first after the D2
    migration lands.
*   **When**: account B logs in afterwards.
*   **Then**: no funds-bearing record was destroyed by A's migration — B
    re-derives its wallet from mint-side proofs and the F2 seed, or recovers
    from the retained legacy store; the migration is idempotent if re-run.

## Technical Plan (Architecture)

Relay vocabulary used throughout: the SDK pool gives each relay capability
flags — **READ** (general event fetches), **WRITE** (publishing),
**DISCOVERY** (directory service; indexer relays such as
`DEFAULT_INDEXER_RELAYS` are DISCOVERY-only and serve kind 0/10002/10050
lookups), **GOSSIP** (per-author routing). `USER_RELAY_METADATA` mirrors the
user's NIP-65 kind-10002 list; ephemeral relays are temporarily-connected
targets (e.g., recipient DM inboxes).

### Shape of the remediation

The unit of remediation is the finding; the unit of landing is the batch; the
gate for every commit is the repository's validation ladder. Every validated
finding maps to exactly one batch, and every batch lands as a series of small
commits (one per finding).

| Batch | Content | Estimate |
|---|---|---|
| B0 | One-line criticals — 10 single-site fixes (N10, P9, P3, P4, R9a, N9a, N7d, F1-p, P11h × 2) | ½ day |
| B1 | Remote-triggerable spoofing/DoS (N1, N4, N5, S10, S9a) | 1–2 days |
| B2 | Funds safety (F1, F2, F3, F4, F5, F6-subset, R6) | 3–4 days |
| B3 | User-data integrity — shared helper + N2, N3, N6, N8, N9, R2 | 2–3 days |
| B4 | Privacy & secret handling (S1–S9) | 3–4 days |
| B5 | Relay lifecycle & subscription hygiene — `use_drop` spawn class + R1–R9 | 3–4 days |
| B6 | Crash/abort class (P1–P11) | 2–3 days |
| B7 | Android/JNI + audio platform defects | 1–2 days |
| B8 | Performance & hygiene (M1–M5) | 2–3 days |

(Estimates are the predecessor plan's, carried forward without independent
validation; they sum to 17.5–25.5 days — the predecessor's "~14–19 focused
days" total predates the batch expansion.)

### Cross-cutting helper layer

The remediation's architecture is its helper layer. Each helper encodes one
root-cause fix; findings consume the helper instead of re-implementing it.

| Helper | Module | Built in | Consumed by |
|---|---|---|---|
| `publish_verified_replaceable(kind, d_tag, build_fn)` | `stores/replaceable_publish.rs` (new) | B3 | N2 (mutes/blocks/follows), N3 (bookmarks/pins/communities), N6 (badges), later `list_encryption` paths |
| `spawn_forever_catch_unwind` in every `use_drop` | `platform/spawn.rs` (primitive exists) | B5 wiring | R1 subscriptions, qr_scanner (B6/P11), Mostro monitors |
| `validate_invoice` + `validate_zap_receipt` | `utils/bolt11.rs` (extend), `utils/nips/nip57_verify.rs` (new) | B2 / B1 | every payment site; every zap display site |
| `reset_all_account_state()` | `stores/account_reset.rs` (new) | B8 | `logout()` — covers the S8, M4, R2, N3 resets |
| BUD-11 scoped auth tokens + strict-target send mode | `publish_queue` `send_routed`; blossom/dms | B3 / B4 | N9 (Blossom), S5 (DM gift-wrap), S6 (shop orders) |

Helper contracts:

1.  **Verified replaceable publish.** Signature:
    `publish_verified_replaceable(kind: Kind, d_tag: Option<String>,
    mutation: ListMutation) -> Result<EventId, VerifiedPublishError>`.
    `ListMutation` is an explicit delta (add-tag/remove-tag predicates over
    the base event); `VerifiedPublishError` is an enum (`FetchFailed`,
    `EmptyBaseWhileLocalDataExists`, `MergeConflict`) surfaced to the UI as
    a user-visible error with a retry action. Mutations serialize through one
    lock map keyed per `(pubkey, kind, d_tag)` (empty `d_tag` for replaceable
    kinds). Fetch the newest event DB-first, then a bounded (2–3 s)
    newest-base relay probe; merge onto `max(DB, relay)` by `created_at`. If
    the fetch errors, or returns empty while local state or the database had
    data, abort — never publish from an unverified base. On probe failure or
    timeout (offline), fall back to the DB base and mark the mutation as
    potentially rebased: the next sync compares the remote event's tags
    against the applied delta and surfaces a conflict notice. Merge by
    preserving all unknown tags and `.content` verbatim; apply only the
    delta. Publish via the queue.
2.  **Surviving-scope cleanup.** Every `use_drop` body spawns through
    `platform::spawn::spawn_forever_catch_unwind`, which reaches
    `dioxus::core::spawn_forever`. Plain `dioxus::prelude::spawn` inside
    `use_drop` is dead code — the runtime never polls it (dioxus-core 0.7.10
    `Runtime::spawn` doc, `tasks.rs:149`: "Whenever the component that owns
    this future is dropped, the future will be dropped as well") — and the
    doc comment in `platform/spawn.rs` is updated to say so. Guarantee,
    stated precisely: cleanup *runs* (the `spawn_forever` reachability fix
    is the mechanism); panic containment via `catch_unwind` is dev-only
    diagnostics — release aborts on panic by profile. Standing decision:
    every `use_drop` body follows the G6 panic-free-by-construction
    discipline (a `clippy.toml` disallowed-methods rule partially enforces
    it), and abort-on-cleanup-panic is an accepted residual.
3.  **Invoice and receipt verification.** `validate_invoice` (pre-payment
    only) checks: Bitcoin currency, not expired, `amount_milli_satoshis`
    equal to the user-approved expected amount, and (for zaps)
    `description_hash == sha256(zap_request_json)`. `validate_zap_receipt`
    parses the `description` tag as a kind-9734 event, verifies it,
    cross-checks the bolt11 fields (currency and amount — no expiry check on
    settled receipts, which are always past expiry), and checks the receipt
    pubkey against the LNURL `nostrPubkey`, fetching the metadata on cache
    miss and failing closed (reject or visible annotation) when the receipt
    cannot be bound; the bolt11 amount is the source of truth for the
    displayed value.
4.  **Account-state reset registry.** One function calling every
    account-scoped reset in one place, invoked from `logout()`. An
    integration test snapshots the listed signals before logout and asserts
    `None`/empty after.
5.  **Scoped auth and strict-target sends.** BUD-11 `["server", url]` tags
    scope Blossom auth tokens per server (delete/mirror mint their own
    tokens). `send_routed(Some(urls))` ephemeral-connects missing relays and
    targets them with no WRITE-relay fallback and no broadcast. Strictness
    is a per-enqueue flag, not a global `send_routed` change: existing
    `target_relays: Some` callers keep prefer-then-fallback semantics;
    gift-wrap enqueues opt into strict mode. When inbox resolution yields
    zero relays, the send fails closed with a user-facing error and a retry
    option — never broadcast, never silent; B4 audits and lists every
    existing `Some`-caller before the mode lands. GiftWrap events are never
    broadcast with unspecified relay targets — receiver inboxes are resolved
    and targeted instead.

### Key data flows

```text
[Verified replaceable publish]
mutation (mute / block / follow / bookmark / pin / badge)
   → per-(pubkey, kind) mutex            (serialize mutations)
   → newest event fetch, DB-first        (fail-closed on error,
                                          or on empty while local data exists)
   → merge                               (keep unknown tags + .content
                                          verbatim; apply the tag delta)
   → publish queue
   → relays
```

```text
[Zap receipt verification, kind 9735]
receipt
   → parse "description" tag → kind 9734 zap request → verify signature
   → bolt11: currency == Bitcoin, amount is source of truth
     (no expiry check on settled receipts — expiry is
      validate_invoice, pre-payment only)
   → bolt11 description_hash == sha256(zap_request_json)
   → receipt.pubkey == LNURL nostr_pubkey
     (fetch/await metadata on miss; unbindable receipts are
      rejected or visibly annotated — never silently accepted)
   → only then: display amount / count interaction
```

```text
[Invoice validation before payment]
user approves amount (msats)
   → validate_invoice(pr, expected_msats, zap_request?)
        (currency, expiry, exact amount match, description hash)
   → nwc_store::pay_invoice
```

```text
[Account lifecycle]
login  → HAS_SIGNER (synchronous — flips when a signer attaches)
       → wait_for_user_relays → USER_RELAYS_APPLIED
         (flips once the user's NIP-65 relays connect)
       → run_post_login_init (session-generation guarded):
             load_user_prefs → load_mostro_prefs → Cashu auto-load
       → queued events rehydrate per-pubkey
         (set_signer loads the persisted queue; processor starts)
logout → INVARIANT: no account-scoped state is destroyed before
         the final delivery attempt completes
       → publish queue drain (loop process_once to empty-or-deadline,
         after pausing the 2s background processor; a single call
         processes ≤5 events and no-ops while its guard is held)
       → reset_all_account_state()  (all account-scoped stores; the
         queue reset clears in-memory state only — each account's
         per-pubkey persisted store survives for its next login)
       → undeliverable remainder surfaced ("N unsent items kept")
       → set_read_only → rebuild_client(None)
       [signing happens at enqueue, so signer clearing does not
        block delivery; D1: DISCOVERY/indexer relays and
        USER_RELAY_METADATA survive the reset]
```

```text
[Batch sequencing and dependency edges]
B0 → B1 → B2 → B3 → B4 → B5 → B6 → B7 → B8
              │         │
              │         └─ S1 CSP lands after S9 MoQ vendoring
              │            (in-batch order within B4)
              └─ publish-queue return API (B2: R6/F5) is a prerequisite
                 for B3's N-series event publishers
B5's use_drop spawn primitive is a prerequisite for parts of B6
(qr camera): pull it forward if B6 lands first.
R3 + R6 both touch set_read_only → land as one PR (D1 below).
The arrows are a dependency order — batches may interleave as long as
prerequisites land first.
```

### API surface changes

New and changed modules and functions:

*   `utils/nips/nip57_verify.rs` — `validate_zap_receipt(receipt, expected)
    -> Result<u64, ZapError>` with `ZapExpectation` (target `p`/`e` tags,
    optional LNURL `nostr_pubkey`, optional expected amount).
*   `stores/replaceable_publish.rs` — `publish_verified_replaceable`.
*   `stores/account_reset.rs` — `reset_all_account_state()`.
*   `utils/validation.rs` (extend) — `safe_external_anchor(url)`, building on
    the existing `is_valid_http_url`/`is_public_host`.
*   `utils/bolt11.rs` — `validate_invoice(pr, expected_msats, zap_request)`.
*   `services/cloud_backup/crypto.rs` (rewrite key derivation) —
    `derive_backup_key(passphrase, salt)`, replacing the current HMAC-based
    derivation.

Changed signatures and behavior:

*   `publish_queue`: new `enqueue_and_return_id`; strict-target mode in
    `send_routed`; enqueue holds the lock through remove+push and drops older
    replaceable events when a newer one is queued; `enqueue_and_await`
    returns immediately when superseded; logout drains to empty-or-deadline
    and retains each account's per-pubkey persisted store (explicit wipe only
    via user action).
*   `stores/cashu/lightning.rs` `send_signed_builder` returns the queued
    event's `EventId` (no fabricated `Output`).
*   `stores/mostro/client.rs` `unwrap_mostro_response` gains
    `expected_daemon: &PublicKey`.
*   `stores/social/dms.rs` `recipient_has_inbox_relays` returns
    `Vec<RelayUrl>`.
*   `stores/mostro/cleanup.rs` `effective_max_age_secs() -> Option<u64>`
    (None = never).
*   `services/admission_policy.rs`: overrides `admit_auth` (verified against
    the pinned SDK — nostr-sdk 0.45.4 `policy.rs:74`, invoked at
    `relay/inner.rs:1838`; the approved set is `DEFAULT_RELAYS` ∪ the user's
    NIP-65 relays, `DEFAULT_RELAYS` only when logged out, read through a
    lock-guarded static mirror mirroring the `mirrored_pubkey()` pattern at
    :43-47 — GlobalSignals panic on admission-policy threads); removes the
    read-side protected-event rejection; size caps.
*   `WalletEvent` content schema gains optional `["seed", hex]`
    (NIP-44-encrypted as today).
*   `validate_proof_format` accepts 16 or 66 keyset chars (CDK Id Display
    v1/v2).
*   MPRIS command mapping (`Play`/`Pause`/`Toggle` → engine verbs).

Dependency change: `scrypt` 0.12.0 becomes a direct dependency — it is
already compiled in the graph via the NIP-49 chain, so this adds zero new
code. License classification (expected MIT OR Apache-2.0) is recorded in the
PR description after reading the registry LICENSE file, per repository
policy. No other new dependencies.

### Decision points

**D1 — `set_read_only` and the relay pool (R3 + R6, one PR). RESOLVED
(author, 2026-12-01): exemption list inside `reset_pool_to_defaults`.**

The reset keeps running at logout but skips force-removal for relays with
DISCOVERY capability or present in `DEFAULT_INDEXER_RELAYS`, and stops
removing `USER_RELAY_METADATA` (that responsibility moves to login-time init
only). R6's flush-before-rebuild ordering (`process_once_guarded` before
`rebuild_client(None)`) and the test "logout →
`fetch_events_from_indexers` succeeds" land in the same PR.

Rejected alternative — skipping the reset call entirely — is recorded under
Alternatives Considered (Alternative 5).

**D2 — IndexedDB per-account scoping (F6). RESOLVED (author, 2026-12-01):
per-account database names.**

The IndexedDB name gains an account suffix (the first 16 hex chars of the
pubkey); each account opens its own database. Isolation is by construction —
an account switch cannot read another account's stores, and query paths stay
simple (no per-record account key). The one-time migration runs in
`run_post_login_init` once the pubkey is known: it renames the legacy shared
database aside (`cashu_wallet_db` → `cashu_wallet_db_legacy`), imports into
the per-account database with a per-store record-count reconciliation, and
hard-deletes the legacy store only after the import is verified complete and
the migrating wallet has re-synced with its mints (or one full release has
passed). The import is idempotent and re-runnable against the renamed store.
Account attribution is explicit: legacy shared-store data belongs to the
first account that migrates; other accounts re-derive their wallet state
from mint-side proofs plus the F2 seed (mirrors the repo's own cdb-redb
`.v5.bak` convention at `internal.rs:176-194`). The redb path keeps the same
per-account scoping (`wallet_{pubkey_prefix}.redb`).

Rejected alternative — per-pubkey stores inside one shared database — is
recorded under Alternatives Considered (Alternative 6).

### Decisions inherited from the predecessor plan

*   **N8 trades archive:** **deferred** (resolution decision, 2026-12-01).
    The B3 deliverable is cap-at-last-50 with the bound surfaced in the
    trade-history UI; the `nostr.blue/p2p/trades-archive` spillover
    writer/reader moves to Future Improvements, gated on a real overflow
    report. Rationale: a new persistent wire convention inside a security
    program with no demand signal; the Mostro daemon's restore path
    (hardened as S2) is the natural recovery source. The original inherited
    preference and its record remain under Alternative 7.
*   **S3 backup cipher:** chacha20poly1305 with associated data bound to the
    bundle's `sub` field (the Google account id the backup belongs to),
    scrypt KDF (N=2¹⁵, r=8, p=1, 32-byte output), random 16-byte salt per
    backup stored alongside the ciphertext, and a versioned `BackupBundleV2`
    with a retained v1 read path. The rejected NIP-44 alternative is
    recorded under Alternatives Considered (Alternative 8).

### Couplings and ordering constraints

Stated once, in the batch-sequencing diagram above (Key data flows): the
B2→B3 publish-queue prerequisite, the R3+R6 one-PR rule, the B5→B6
pull-forward, and the S1-after-S9 ordering. The arrows are a dependency
order — batches may interleave as long as prerequisites land first. The one
coordination note the diagram does not carry: B2's R6 piece and B5's R3
piece both touch `set_read_only` and land as one PR (D1).

### What this section does not enumerate

The per-finding file:line enumeration, per-file rationale, and per-fix test
list belong to the Detailed Implementation Plan (next section). This section
fixes the helper contracts, the batch order, the decision resolutions, and
the coupling constraints those files hang on.

### Verification architecture

Per commit (the normative statement of the validation ladder — referenced
from the Overview and G7): `dx check --platform web` → `cargo check` +
`cargo clippy -D warnings` on all four feature targets (web default,
`--no-default-features --features desktop`, `mobile`, `playstore`) →
`cargo test`. Crash-class (P-series) fixes and B5 cleanup-class fixes
additionally get a release-mode desktop smoke because `panic = "abort"`
diverges from dev-mode `catch_unwind` behavior.
Web-affecting fixes get a `dx serve` manual smoke. Each batch closes with a
changelog entry under `public/docs/changelogs/{version}.md`. Naming rule
enforced throughout: no third-party client names in any comment, commit
message, or shipped doc.

## Alternatives Considered

The refuted findings in §6 of the predecessor plan are scope fences (claims
the audit disproved), not design alternatives; they are not repeated here.
The alternatives below were weighed and rejected during the audit, the plan,
or this draft's decision gates. Rejections made in this draft's gates are
marked with the gate date.

### Alternative 1: One big-bang remediation PR

*   **Pros**: Single review context; no inter-batch merge conflicts; one
    validation pass at the end.
*   **Cons**: An unreviewable diff spanning 50+ findings across nine
    batches; regression attribution impossible; all other work blocked for
    weeks; any single CI failure gates everything.
*   **Reason for Rejection**: Rejected by author: the plan's working rules
    mandate small commits per finding; per-finding bisectability is the point
    of the validation ladder, and the four-target check/clippy/test gate must
    pass at each step, not once at the end.

### Alternative 2: Fix every claim the external review made

*   **Pros**: No audit triage step; nothing contested gets deferred.
*   **Cons**: The ~18 partially-valid findings would receive fixes for
    non-validated sub-claims — wasted effort with regression risk in code
    that is actually correct; the refuted claim would get a "fix" for a
    non-bug; the estimate balloons past the 17.5–25.5-day envelope implied
    by the batch table.
*   **Reason for Rejection**: Rejected by author: every claim was validated
    against the pinned dependency sources before planning; the refutations
    carry evidence (§6 of the plan), and "fixing" a refuted finding means
    changing correct code.

### Alternative 3: Dependency bumps as the fix mechanism

*   **Pros**: Some fixes exist upstream (NIP-59 hardening on nostr master);
    less in-repo code to maintain.
*   **Cons**: A version bump invalidates the audit's file:line verification,
    which was done against the exact compiled graph; mid-remediation drift
    re-risks the entire finding set; release coordination across four
    targets.
*   **Reason for Rejection**: Rejected by author: the audit validated fix
    mechanisms against the pinned versions; the in-repo fixes (the NIP-57
    verifier, the `admit_auth` override) are small; upstream mirroring for
    S4 is deferred to the next dependency bump via a TODO in `signer.rs`.

### Alternative 4: Fold god-file decomposition into this effort

*   **Pros**: The touched files (`routes/home/mod.rs`, `stores/social/dms.rs`)
    would shrink while being edited anyway.
*   **Cons**: Refactor churn mixed with security fixes obscures review and
    regression attribution; a PR's blast radius stops being "one finding";
    ladder failures become ambiguous.
*   **Reason for Rejection**: Rejected by author: deferred to a follow-up
    plan (noted in M5); this effort stays behavior-preserving except where
    the defect was the behavior.

### Alternative 5: `set_read_only` skips the pool reset entirely (D1)

*   **Pros**: No exemption list to maintain; fewer moving parts at logout;
    relies only on bootstrap having added defaults + indexers.
*   **Cons**: Session-accumulated relays (ephemeral, gossip, specialty)
    survive the logout boundary with no owner; the "defaults already
    present" invariant is untested and can break silently.
*   **Reason for Rejection**: Rejected by author (gated 2026-12-01): one
    choke point — `reset_pool_to_defaults` — stays responsible for pool
    shape, with an explicit, testable exemption set for DISCOVERY/indexer
    relays and `USER_RELAY_METADATA`.

### Alternative 6: Per-pubkey stores inside the shared IndexedDB (D2)

*   **Pros**: A single database handle; no per-account database objects.
*   **Cons**: Every read/write path must apply the account scope; a missed
    path is a cross-account data bleed; the store set grows with each
    account.
*   **Reason for Rejection**: Rejected by author (gated 2026-12-01):
    isolation by construction (per-account database names) beats
    discipline-by-convention for wallet data.

### Alternative 7: Cap Mostro trade history at last-50 and document (N8)

*   **Pros**: No new event kind; less code.
*   **Cons**: Trades past the bound become silently unavailable to the user;
    the cap is a hidden data-loss contract.
*   **Reason for Rejection**: Rejected by author per the predecessor plan:
    implement the `nostr.blue/p2p/trades-archive` spillover writer/reader so
    overflow trades remain recoverable.
*   **Resolution note (2026-12-01)**: re-evaluated during review — this
    alternative (cap and document) is now the B3 deliverable; the spillover
    is deferred to Future Improvements behind a real overflow report.

### Alternative 8: NIP-44 for the backup bundle ciphertext (S3)

*   **Pros**: Reuses the signer's crypto path; one fewer cipher in the tree.
*   **Cons**: Decryption then requires the nostr identity signer, coupling
    restore to signer availability; a key backup encrypted by the key it
    backs up is circular; NIP-44 provides no associated-data binding to the
    bundle.
*   **Reason for Rejection**: Rejected by author per the predecessor plan:
    chacha20poly1305 with associated data bound to the bundle's `sub` field,
    with the scrypt passphrase KDF — the existing dependency, and a backup
    whose secrecy rests on the passphrase rather than the key material
    inside it.

### Alternative 9: Post-sanitize regex autolinking with placeholder machinery (S1, current approach)

*   **Pros**: Smallest diff to keep; the regex approach is familiar.
*   **Cons**: It is the vulnerability — rewriting HTML after ammonia means
    the sanitizer is no longer the last mutation; the mermaid entity
    double-decode compounds it into a working injection chain.
*   **Reason for Rejection**: Rejected by author: sanitize-last becomes the
    invariant; bare-URL autolinking moves to pulldown-cmark event level so
    ammonia sees the final markup, and a final sanitize pass runs after
    mermaid conversion.

### Alternative 10: Fabricated publish outputs (F5, current approach)

*   **Pros**: No `publish_queue` API change needed; callers keep their
    present shape.
*   **Cons**: Placeholder ids break token-event linkage and orphan history
    events; the re-sign retry path duplicates retries the queue already
    performs.
*   **Reason for Rejection**: Rejected by author: do not fabricate
    `Output::new` — event ids come from the queue via
    `enqueue_and_return_id`.

### Alternative 11: Broadcast gift-wraps to the WRITE pool (S5, current approach)

*   **Pros**: Code as-is; no recipient-inbox resolution needed.
*   **Cons**: Discloses DM participants to every WRITE relay; NIP-17
    inbox routing (kind 10050) exists for exactly this.
*   **Reason for Rejection**: Rejected by author: strict-target send mode
    with resolved receiver inbox relays; a guard makes broadcast impossible
    for `Kind::GiftWrap` with unspecified targets.

### Alternative 12: Read-side rejection of protected events (S10, current approach)

*   **Pros**: Conservative handling of NIP-70 protected events.
*   **Cons**: NIP-70 governs publishing, not reading; rejecting reads drops
    legitimately received protected events from display.
*   **Reason for Rejection**: Rejected by author: the read-side rejection is
    removed; protected handling stays on the write side (never re-broadcast
    another user's protected events).

### Alternative 13: Full single-signal logout consolidation now (R2)

*   **Pros**: The complete fix for the stale-signer window class in one
    change.
*   **Cons**: Touches every account-scoped store at once, duplicating B8's
    registry work early and out of order.
*   **Reason for Rejection**: Rejected by author: a targeted
    `signer::clear_signer()` in `logout()` and `login_with_npub` closes the
    window now; the full consolidation lands as B8's
    `reset_all_account_state()`.

--------------------------------------------------------------------------------

## Risks & Mitigations

Risks the remediation itself introduces, each with a mitigation or
accepted-risk statement:

*   **Migration data loss (D2).** Rename-aside + verified-complete import +
    attribution rule; the legacy store is retained until the migrating
    wallet re-syncs (CUJ 7). Residual: transient storage duplication.
*   **Delivery loss at logout (account lifecycle).** Drain-to-deadline +
    per-pubkey retention. Residual: a logout can outlive the deadline — the
    remainder is retained, surfaced, and retried at next login.
*   **DM delivery under strict targeting (S5).** Zero-inbox recipients fail
    closed with a user-facing error and retry. Residual: recipients who
    never published a kind-10050 list cannot receive strict-target DMs
    until they do (stated in the error UI).
*   **Offline list mutations (G3).** Fail-closed mutations are impossible
    offline — an accepted regression of the verified-base contract;
    stale-base mutations are marked and conflict-checked at next sync.
*   **Performance.** scrypt (N=2¹⁵, ~32 MiB, expected sub-second to a few
    seconds on WASM) runs once per backup/restore outside interactive
    paths — the only new compute budget; measured at B2 landing. The
    NIP-57 verifier's per-receipt work is expected at sub-millisecond
    scale (kind-9734 parse + bolt11 field checks), bounded per feed by the
    LNURL metadata cache; a measured bound lands with the B1 tests. No
    other new latency budgets.
*   **Release panic divergence.** `panic = "abort"` makes `catch_unwind`
    void in release; cleanup bodies follow the panic-free discipline (G6)
    and abort-on-cleanup-panic is an accepted residual; the release smoke
    covers B5 cleanup paths.
*   **Plain-JS files (B4).** `public/sw.js`, `google-drive.js`,
    `moq-nest.js` sit outside the cargo ladder: per-commit `node --check`
    syntax gate + `dx serve` manual smoke; no JS test framework is
    introduced (accepted risk, reviewed per commit).
*   **Vendored bundle trust (S9).** `public/vendor/moq-net.esm.js` is
    first-party trust-boundary code: license recorded at vendoring;
    quarterly re-vendor check (or on security advisory), each bump
    re-validating the CSP and the S9 exploit tests.
*   **Batch sequencing slippage.** The B2→B3 prerequisite and the R3+R6
    one-PR rule are the hard edges; estimates carry no independent
    validation (batch table note).

--------------------------------------------------------------------------------

## Non-Functional Requirements

*   **Security & Privacy (critical):** sanitize-last is an invariant of the
    markdown pipeline (S1). Secrets containment covers storage (`0o600`
    atomic writes), memory (`ZeroizeString`, redacted `Debug`), and logs.
    AUTH is answered only for user-approved pool relays (S10). Gift-wrap
    targeting (S5) and BUD-11 scoped tokens (N9) bound the disclosure
    surface. The single new dependency (`scrypt`) is license-classified from
    its registry LICENSE before landing.
*   **Performance & Latency:** no new latency budgets on interactive paths
    (backup/restore gains a one-time scrypt KDF — see Risks & Mitigations).
    The M-series removes work (gated evals, batched LRU writes, version-split
    signals) and bounds memory (cache caps). The NIP-57 verifier adds
    per-receipt work bounded by the cached LNURL metadata; the kind-9734
    parse and bolt11 checks are expected at sub-millisecond scale, measured
    when B1 lands. Quorum fetches gain
    early-exit paths (per-relay EOSE dedup, `Closed` handling) that reduce
    wait time.
*   **Rollout & Rollback:** each batch is a PR series whose per-finding
    commits are independent rollback units. Backward compatibility: the
    `WalletEvent` seed field is optional (old events parse; old code ignores
    it); `BackupBundleV2` retains a v1 read path; the IndexedDB migration is
    a one-time login import that renames the legacy store aside and deletes
    it only after verified-complete import; the CSP meta tag lands last, after the vendored
    MoQ bundle removes the esm.sh dependency. The feature-gating surface is
    unchanged — no new feature flags.

## Additional Resources

*   Predecessor plan: `/home/patrick/.opencode/plan/validated-issues-remediation.md`
    (batches, finding IDs, file:line anchors, fix-enabling API table).
*   The validation audit it summarizes (10 section audits; ~32 validated /
    ~18 partially valid / 1 refuted).
*   Pinned dependency sources: the cargo registry (compiled versions) plus
    the reference checkouts `/home/patrick/nostr`, `/home/patrick/dioxus`,
    `/home/patrick/mostro` (mostrod), `/home/patrick/cdk`, and a reference
    Android Nostr client checkout (path recorded in the predecessor plan).
*   Repository conventions: `AGENTS.md` (validation ladder, SDK access
    decision table, relay taxonomy, naming rule, dependency licensing
    policy).

## Future Improvements

*   God-file decomposition (`routes/home/mod.rs`, `stores/social/dms.rs`) as
    a dedicated follow-up plan, once the remediation lands.
*   Full single-signal logout consolidation replacing the targeted
    `clear_signer()` window-closure — the R2 follow-up that B8's registry
    partially delivers.
*   Mirror upstream nostr NIP-59 unwrap hardening at the next dependency
    bump (the S4 TODO).
*   Isolated Cashu proofs to enable the gated-off `"cashu"` shop payment
    method (S6).
*   Extend BUD-11 scoped auth tokens beyond Blossom delete/mirror to all
    server-scoped operations.
*   The `nostr.blue/p2p/trades-archive` spillover writer/reader, deferred
    from B3 — implement when a real overflow report exists.

--------------------------------------------------------------------------------

## Detailed Implementation Plan

One list, grouped by landing batch (the PR unit). Each entry gives the
operation (Create/Modify), the finding ID, the change, and its test where a
unit-testable assertion exists; entries that consume a shared tested helper,
and pure config/doc/UI-wiring changes, are covered by the ladder (build,
clippy, integration, manual smoke) rather than an inline test. All paths
were verified against the working tree on 2026-12-01. Line numbers below
refer to the audited pre-fix state and are anchors, not post-fix positions.

### New cross-cutting modules

*   `src/utils/nips/nip57_verify.rs` (Create — N5, B1): `validate_zap_receipt(receipt, expected) -> Result<u64, ZapError>` and the `ZapExpectation` input struct. Rationale: nostr 0.45.5 ships kind-9734/9735 builders only, so the verifier is built in-repo against `lightning-invoice` and the LNURL metadata cache.
*   `src/stores/replaceable_publish.rs` (Create — shared helper, B3): `publish_verified_replaceable(kind, d_tag, build_fn)` implementing the helper contract (per-key mutex, DB-first newest fetch, fail-closed abort, verbatim tag/content preservation, queue publish). Rationale: one root cause (publishing from unverified bases) serves N2/N3/N6 and later `list_encryption` paths.
*   `src/stores/account_reset.rs` (Create — M4, B8): `reset_all_account_state()` — the central logout registry. Rationale: logout resets are scattered and incomplete today; one registry makes the reset testable as a whole.
*   `public/vendor/moq-net.esm.js` (Create — S9, B4): esbuild output of `@moq/net` 0.1.2, produced by the new `moq:build` script. Rationale: removes the esm.sh CDN dependency so the S1 CSP can lock `default-src` to `'self'`. Maintenance: a quarterly re-vendor check (or on security advisory) — each bump re-validates the CSP and the S9 exploit tests; the bundle is audited as first-party code, and its license/attribution is read and recorded in the PR description (repository licensing policy applies to shipped code).
*   `src/stores/mod.rs` (Modify — registration): declare `replaceable_publish` and `account_reset` modules.
*   `src/utils/nips/mod.rs` (Modify — registration): declare `nip57_verify` module.

### Batch 0 — one-line criticals (one PR)

*   `src/stores/mostro/cleanup.rs` (Modify — N10): `effective_max_age_secs() -> Option<u64>` where `None` means "never expire"; the age comparison at :186 becomes `if let Some(max)`. Test: `days == 0` retains all trades; `days == 30` expires old ones.
*   `src/platform/editor_dom.rs` (Modify — P9): drop the extra `'{}'` quotes at :56-59 so the script contains `getElementById(<js_string_literal output>)`. Test: existing `js_string_literal` round-trip test (:112) plus script assertion `getElementById("id")`.
*   `src/components/mention_autocomplete.rs` (Modify — P9): same quote fix at :428-432.
*   `src/stores/cashu/offline_receive.rs` (Modify — P3): `std::time::SystemTime::now()` at :19-24 → `crate::platform::timestamp::now_millis()`. Test: a `clippy.toml` `disallowed-methods` entry for `std::time::SystemTime::now` (allowlisted at sanctioned sites), activating with M5's ratchet.
*   `src/stores/cashu/mint_backup.rs` (Modify — P3): same replacement at :58-66.
*   `src/utils/parsing/content_parser.rs` (Modify — P4): `extract_youtube_id` (:608-674) matches the pattern against a `to_ascii_lowercase()` copy (byte-length-preserving) and slices the *original* URL at the matched offsets — preserves ID casing, cannot panic on multibyte. Test: crafted `İ` (U+0130 — two-code-point lowering) URL — no panic; extracted ID preserves original casing.
*   `src/stores/cashu/nutzap.rs` (Modify — P4): :262 → `safe_slice`. Test: multibyte kind-10019 tag — no panic.
*   `src/utils/format.rs` (Modify — P4): `truncate_commit` (:132-137) → `safe_slice`. Test: multibyte commit hash — no panic.
*   `src/stores/relay/nip65.rs` (Modify — R9a): the kind-10050 *backup parser* in `fetch_own_lists_from_indexers` filters `tag.kind() == "r"` (:1225) — inconsistent with NIP-17, with the repo's publisher (`publish_dm_relay_list` :432-455, which already emits `Tag::custom("relay", …)` at :439) and with the primary parser `parse_dm_relay_list` (:291-301, `"relay"` at :294). Change the backup filter to `"relay"` with dual acceptance of legacy `"r"` tags from events published by older clients. Test: parse a 10050 event with `relay` tags → non-empty; with legacy `r` tags → non-empty.
*   `src/stores/social/dms.rs` (Modify — N9a): `pubkey: String::new()` → `partner_pubkey.clone()` at :246-261. Test: live-upserted conversation carries the partner pubkey.
*   `src/stores/social/group_store/mod.rs` (Modify — N7d): `parse_group_admins` (:444-468) reads role from `slice.get(2)` and permissions from `skip(3)` — current NIP-29 shape; the repo's own writer (publish.rs:156-163) already emits it. Test: tag `["p", pk, "ceo"]` → role `"ceo"`.
*   `src/services/payments/lnurl.rs` (Modify — F1-p): build the callback URL via `url::Url::query_pairs_mut` (pattern at `utils/audio/v4v_payment.rs:126-128`) instead of string `?` concatenation (:240-243, :303); sats→msat via `checked_mul(1000)`. Test: callback with existing `?k1=` keeps both parameters.
*   `src/components/music/player/mod.rs` (Modify — P11h): map MPRIS `Play`/`Pause`/`Toggle` → engine `play`/`pause`/`toggle_play` (:133-141). Test: mapping unit test.
*   `src/components/media_uploader.rs` (Modify — P11h): remove `#[props(default = Uuid::new_v4…)]` at :43; generate the id via `use_signal` inside the component. Test: prop no longer changes per render.

### Batch 1 — remote-triggerable spoofing/DoS

*   `src/services/aggregation/streaming.rs` (Modify — N1): resolve the original event's author from the local SDK database (`client.database().event_by_id(original_id)`) before `process_edit_event` (:445-453); require `edit_event.created_at >= original.created_at`. Test: kind-1010 from a non-author → ignored.
*   `src/stores/edit_cache.rs` (Modify — N1): `original_author: PublicKey` becomes a mandatory parameter (:89-93, :130-136). Rationale: callers must prove provenance instead of defaulting it.
*   `src/services/aggregation/counting.rs` (Modify — N1, N5): delete `sync_interaction_counts` (:1095, `#[allow(dead_code)]`; :1192 is a call inside it — its doc comment's retention-for-`COUNTS_FIRST_LOAD_BACKFILL` rationale at :1089-1093 is superseded by this plan, and the ~12 s wasm-stall measurement is preserved in the commit message); `extract_zap_amount` drops the description-JSON fallback (:1521-1547) and routes through the verifier. Test: forged-amount receipts rejected.
*   `src/stores/social/community_store/mod.rs` (Modify — N4): 4551 removals are cached only after verifying `event.pubkey ∈ {community.pubkey} ∪ community.moderators` (mirror the approval arm at :497-504); `REMOVALS_CACHE`/`APPROVALS_CACHE` keyed by `(a_tag, post_id)` with the removal's `a` tag validated against the viewed community. Test: forged 4551 rejected; cross-community removal ignored.
*   `src/stores/social/community_store/fetch.rs` (Modify — N4): `fetch_user_communities` (:165-205) requires `event.pubkey == community.pubkey` for 34551 lists; `fetch_approved_members` (:533-545) stops inserting an empty set on relay miss. Test: forged 34551 rejected.
*   `src/stores/social/community_store/publish.rs` (Modify — N4): approve/decline (:273-336) fail-closed — fetch the newest list event first, never `unwrap_or_default()`. Test: relay-miss aborts instead of publishing an empty list.
*   `src/utils/nips/nip57_verify.rs` (Create — N5, see cross-cutting modules): checks — description tag parsed as a kind-9734 `Event` and verified; bolt11 `currency == Bitcoin`, `description_hash == sha256(zap_request_json)` (both `Sha256` types via existing deps), `amount_milli_satoshis()` as source of truth (no expiry check on settled receipts); `receipt.pubkey == lnurl nostr_pubkey`, reading a small TTL cache of `LnUrlPayResponse` (new, in `services/payments/lnurl.rs`, mirroring the nip05 status-cache pattern), fetching on miss and rejecting/annotating when unobtainable. `nip57_verify` and the existing `utils/nips/nip57_private.rs` share one entry point — private-zap receipts (whose anon tag decrypts to the inner zap request) pass the same bolt11/description verification before display. Rationale anchor: nostr 0.45.5 `nips/nip57.rs` exports builders only — no verification API. Retirement note: migrate to the upstream verifier at the next nostr bump that ships one, keeping these tests as conformance checks (mirrors the S4 TODO). Tests: wrong-pubkey, testnet-invoice, mismatched-hash, and fake-amount receipts all rejected.
*   `src/stores/content/zap_goals_store.rs` (Modify — N5): `extract_zap_amount_sats` routes through the verifier.
*   `src/routes/notifications.rs` (Modify — N5): `extract_zap_amount`/`extract_zapper_pubkey` route through the verifier.
*   `src/services/admission_policy.rs` (Modify — S10, R9): remove the `is_protected()` read-side rejection (NIP-70 governs publishing, not reading) (:42-79); size caps — keep `content.len() ≤ 100_000`, add `tags.len() ≤ 1_000` and a total serialized-size cap of 1 MiB; drop the redundant `event.verify()` and duplicate `is_expired` (verified: nostr-sdk 0.45.4 verifies and caches before `admit_event` — `relay/inner.rs:1270-1275`); override `admit_auth` (verified: nostr-sdk 0.45.4 `policy.rs:74`, invoked at `relay/inner.rs:1838`) to refuse relays outside the approved set — `DEFAULT_RELAYS` ∪ the user's NIP-65 relays, `DEFAULT_RELAYS` only when logged out — read through a lock-guarded static mirror updated at login/logout/reset (mirroring the `mirrored_pubkey()` pattern at :43-47; GlobalSignals panic on admission-policy threads); `admit_connection` (:84-89) refuses blocked relays. Tests: protected event ingested; oversized tags rejected; AUTH refused for a non-approved relay.
*   `src/stores/nostr_client/relay_publishing.rs` (Modify — S10): skip re-broadcasting events where `is_protected() && pubkey != user`.
*   `src/utils/nkbips/nkbip08.rs` (Modify — S10): cap expanded ranges — `end - start ≤ 1_000` else error (:208-228). Test: oversized range errors.
*   `src/services/ai_chat.rs` (Modify — S10): `data:image/` allowlist — png/jpeg/webp/gif only (:837-842). Test: disallowed mime rejected.
*   `src/components/external_identities.rs` (Modify — S10): "Verified on" → "Linked on" (:81, :94) — no proof verification exists behind the label.
*   `src/utils/validation.rs` (Modify — S9a): new `safe_external_anchor(url)` — `is_valid_http_url` + `rel="noopener noreferrer"` + `target="_blank"`, hidden otherwise. Test: `javascript:` hidden; `http(s)` passes.
*   `src/components/viewers/profile_viewer.rs` (Modify — S9a): anchor hardening at :1496.
*   `src/components/viewers/podcast_nostr_viewer.rs` (Modify — S9a): :371-377.
*   `src/routes/podcast/podcast_rss_detail.rs` (Modify — S9a): :343-356.
*   `src/components/podcast/chapters.rs` (Modify — S9a): :161-168.
*   `src/components/podcast/persons.rs` (Modify — S9a): :161-184.
*   `src/components/viewers/calendar_event_viewer.rs` (Modify — S9a): :749-756.
*   `src/components/mostro/trade_chat.rs` (Modify — S9a): :263-268.
*   `src/components/mostro/dispute_chat.rs` (Modify — S9a): :197.

### Batch 2 — funds safety

*   `src/utils/bolt11.rs` (Modify — F1): extend the existing parser with `validate_invoice(pr, expected_msats, zap_request)` — Bitcoin currency, not expired, exact expected-millisats match, and `description_hash == sha256(zap_request_json)` when a zap request is present. Tests: inflated amount, testnet, expired, wrong-hash — all rejected.
*   `src/services/payments/lnurl.rs` (Modify — F1): `request_zap_invoice`/`request_simple_invoice` validate before returning; `validate_url` delegates to `utils/validation.rs::is_public_host` (already implements IPv4-mapped IPv6, `0.0.0.0`, and CGNAT `100.64/10` — :304-357, tested at :514-521), deleting its partial hand-rolled blocklist. Test: mapped-IPv6 SSRF rejected.
*   `src/components/zap_modal.rs` (Modify — F1): validate against the user-approved amount before `nwc_store::pay_invoice` (:485, :508, :541, :593).
*   `src/components/code/zap_distribution.rs` (Modify — F1): same at :519.
*   `src/services/git_hosting/bounties.rs` (Modify — F1): same at :269-277.
*   `src/routes/shop/shop_checkout.rs` (Modify — F1): same at :568-604 and :775.
*   `src/components/mostro/hold_invoice_panel.rs` (Modify — F1): same at :131.
*   `src/utils/audio/v4v_payment.rs` (Modify — F1): validate `info.callback` via `utils/validation.rs::is_public_host` at :123 (amount validation already present — left alone).
*   `src/stores/publish_queue/mod.rs` (Modify — F5, R6): new `enqueue_and_return_id` (enqueue, then read the queued event's id — the queue already keys by id); enqueue holds the lock through remove+push with persistence inside the critical section; older replaceable events are dropped when a newer one is queued; `enqueue_and_await` (:315-343) returns immediately when the awaited id was superseded. Tests: coalescing under concurrency; superseded await resolves fast.
*   `src/stores/publish_queue/persistence.rs` (Modify — R6): the persisted queue store is per-pubkey prefixed — each account's signed, undelivered events survive logout and reload at that account's next login; explicit wipe only via user action. Test: logout drains then retains; the same account's next login rehydrates its queue.
*   `src/stores/publish_queue/processor.rs` (Modify — R6): `success_count == 0` handling without the `fail_count > 0` guard (:343); `propagate_via_gossip` (:474) wrapped in a timeout (30s bound) and already-succeeded WRITE relays subtracted from the gossip URL set.
*   `src/stores/cashu/lightning.rs` (Modify — F5, F4): `send_signed_builder` (:36-47) returns the queued event's `EventId` — never synthesize a success `Output`; callers at :194 (mint), :759 (melt change), :927 (history) use the returned id and drop the `!event_output.success.is_empty()` dead branches and the re-sign retry path (the queue retries). F4: mint-quote state check (`MintQuoteState::Paid/Issued`) before the expiry gate (:113-132); on `wallet.mint()` error, re-check the quote state at the mint and delete the local record only on Unpaid/unknown-terminal (:142-152) — transport errors keep the record for boot recovery; melt paths (:473-479, :709-716) keep `InFlightMeltRequest` + quote until `sync_proofs_with_mint_after_failure` reconciles. Tests: mint produces exactly one 7375 event + history event; paid-quote-near-expiry mints; transport error keeps records; melt reconciliation removes after settle.
*   `src/stores/cashu/internal.rs` (Modify — F3, F4, F2, F6): purge only `State::Spent`; `Pending` → keep, mark reserved, register in `PENDING_BY_MINT_SECRETS` (:519-555, pattern at recovery.rs:258-264); republished kind-7375 includes Pending proofs with per-token `unit` (not hardcoded "sat"); NIP-09 deletion events (:627-676) cover only confirmed-Spent originals; DB scoping — `data_dir().join(format!("wallet_{pubkey_prefix}.redb"))` (:166); `validate_proof_format` accepts 16 or 66 keyset chars (:408-415); wallet init uses the persisted seed for `init_multi_mint_wallet` (:794-798) with the current `derive_wallet_seed` as fallback; the in-memory seed cache (:42-46) re-hydrates from the event. Tests: Pending proofs survive cleanup; only Spent NIP-09-deleted; v2 keyset proof accepted.
*   `src/stores/cashu/recovery.rs` (Modify — F6): 1:1 proof/state alignment — build `Vec<Option<CdkProof>>` and `Vec<Option<State>>`, propagate per-item errors as `None`, skip pairs where either is `None` (:185-243); `&secret[..8]` → `safe_slice` (:212, :254, :262, :269); recovered proofs published as a token event after `recover_unrecorded_proofs` (:887-928). Test: recovery alignment with an erroring proof.
*   `src/stores/cashu/indexeddb_database.rs` (Modify — F6): per-account database names with a one-time import at login from the existing shared DB, then delete it (:668) — the D2 resolution; `update_mint_url` includes `STORE_MELT_QUOTES` (:1210-1217). Test: account switch cannot read another account's stores.
*   `src/stores/cashu/signals.rs` (Modify — F6): `reset_wallet_state()` + `clear_shared_localstore` (:509, :514) exposed for the logout path; `try_acquire_mint_lock` (:497-507) normalizes mint URLs before compare. Test: lock normalizes http/https equivalents.
*   `src/stores/auth_store.rs` (Modify — F6): logout (:1428-1438) calls `reset_wallet_state()` + `clear_shared_localstore`.
*   `src/stores/cashu/payment_request.rs` (Modify — F6): `validate_url(transport.target)` (:351-377); rumor `finalize_unsigned(sender_pubkey)` uses the sender's transport key, not the recipient's (:321-328).
*   `src/stores/cashu/mint_mgmt.rs` (Modify — F6): `extract_keyset_id_from_proof` accepts 16/66 chars, drops 14/64 (:191-200).
*   `src/stores/cashu/spending_conditions.rs` (Modify — F6): delete `verify_sig_all_signatures` (:179-196) — dead code that reports a signature as valid whenever it is non-empty, without verifying it.
*   `src/stores/cashu/mod.rs` (Modify — F6): remove the re-export at :196.
*   `src/stores/cashu/init.rs` (Modify — F2): `WalletEvent` gains `seed: Option<String>` (:24-32); `create_wallet` (:407-466) generates a 64-byte seed (rand is a dependency) and adds `["seed", hex]` to the content array (:438-441); `decrypt_wallet_event` (:475-529) parses it. Test: wallet event round-trip with seed; external-signer flow yields an identical seed after reload.
*   `src/stores/cashu/mint_backup.rs` (Modify — F2): `derive_backup_keys` reads the persisted seed — the backup phrase becomes stable across sessions.
*   `src/stores/nostr_client/mod.rs` (Modify — R6): `set_read_only` (:1054-1067) drains (loop `process_once` until empty or a bounded deadline, after pausing the background processor) **before** `rebuild_client(None)`. Lands in one PR with B5's R3 change to `reset_pool_to_defaults` (the D1 resolution keeps the reset running with exemptions).

### Batch 3 — user-data integrity

*   `src/stores/replaceable_publish.rs` (Create — shared helper; see cross-cutting modules). Tests: relay-miss does not publish; mutations serialize; unknown tags round-trip verbatim.
*   `src/stores/nostr_client/muting.rs` (Modify — N2, P2): all mutations (`mute_post`, `block_user`, `mute_word`) route through the helper; read paths decrypt NIP-51 `.content` so private mutes are honored; un-mute paths keep current guards; `report_post` (:493-505) snapshots `blossom_store::get_servers()` before spawning. Tests: relay-miss does not publish; private mutes round-trip.
*   `src/stores/nostr_client/contacts.rs` (Modify — N2): `follow_user` routes through the helper; the fetch stays DB-first (`fetch_events_aggregated_with_client`, fetching.rs:283-298), with `fresh=true` relay refresh as a follow-up task, not the base.
*   `src/stores/bookmarks.rs` (Modify — N3): mutations publish through the helper; the read path keeps `a`-coordinate bookmarks (`init_bookmarks` currently drops them, :87-108); publish keeps `t`/`r` tags and `.content` (:438-442 rebuild).
*   `src/stores/social/pinned_notes.rs` (Modify — N3): helper; signal reset registered in the central logout registry.
*   `src/stores/social/pinned_communities.rs` (Modify — N3): same.
*   `src/stores/social/group_store/publish.rs` (Modify — N3): propagate errors — no `unwrap_or_default` (:534, :548).
*   `src/stores/social/group_store/fetch.rs` (Modify — N3, R5): distinguish empty vs error (:229-240); relays fetched with GOSSIP (not default READ|WRITE) per R5.
*   `src/utils/list_encryption.rs` (Modify — N3): preserve the full private tag JSON — round-trip the encrypted blob's original tags instead of reconstructing bare `p` tags (:29-40). Test: private list round-trip loses nothing.
*   `src/utils/nips/nip58.rs` (Modify — N6): `parse_badge_award` verifies `event.pubkey == a-tag pubkey` (:119-146); `accept_badge`/`reject_badge` propagate fetch errors instead of `unwrap_or_default()` (:428-430, :472-474). Test: forged award rejected.
*   `src/components/profile_badges.rs` (Modify — N6): fetch and verify each kind-8 award (award.pubkey == definition pubkey, matching `a` tag, recipient in `p` tags) before display (:27-49); read and write kind-10008 alongside 30008 (current NIP-58 format).
*   `src/routes/mod.rs` (Modify — N8, P8): both version-watcher effects gated on `USER_PREFS_STATE`/`MOSTRO_PREFS_LOAD_STATE` being `Loaded` — skip version 0 (:1070-1104); P8's scroll-restore effects merge here (:1010-1043, :974-979 — see B6).
*   `src/stores/user_prefs/sidecar.rs` (Modify — N8): snapshot actual `ai_credentials` and `archive_cursor` (:55, :98, :105-110); `sidebar.version` = 2 literal; trades history is capped at the last-50 with the bound surfaced in the UI (the `nostr.blue/p2p/trades-archive` spillover is deferred — see Decisions inherited; the constant stays unused for now); `start_subscriptions()`/`stop_subscriptions()` (:247-266) wired into login/logout — currently zero callers.
*   `src/stores/ui/settings_store.rs` (Modify — N8): write `SETTINGS` **before** `enqueue_main_from_signals()` (:292-293).
*   `src/stores/user_prefs/save.rs` (Modify — N8): `in_flight` reset via an RAII guard and on logout; the `Some` branch of the snapshot-publish path also resets (:53-96).
*   `src/stores/user_prefs/fetch.rs` (Modify — N8): create `client.notifications()` **before** `subscribe` (:32-65); dedup EOSE per relay via the message's `relay_url`; replace the "3 fast empty relays" behavior with a min-collect floor (`eose.rs` threshold + small floor); add a Drop guard.
*   `src/stores/auth_store.rs` (Modify — N8, R2, R7): sequence `load_user_prefs` → `load_mostro_prefs` → Cashu auto-load (chained awaits; legacy NIP-78 loaders stay parallel) (:1078-1147); `logout` (:1411-1498) and `login_with_npub` (:756-768) call `signer::clear_signer()`; `run_post_login_init` (:893-1194) captures a session-generation `AtomicU64` and aborts on mismatch after every `.await`.
*   `src/stores/signer.rs` (Modify — S4 note): TODO comment at :81-104 referencing upstream master's NIP-59 hardening, to be mirrored at the next dependency bump.
*   `src/main.rs` (Modify — N8, R7): bounded retry of `USER_PREFS_STATE`/`MOSTRO_PREFS_LOAD_STATE` on Failed; `restore_session_async` (:252-258) sets an `AUTH_RESTORING` gate so pre-signer waits hold.
*   `src/stores/social/dms.rs` (Modify — N9, S5): `since = LAST_DM_SYNC - 48h` (`fetch_self_sent_dms` :336-359 takes `since` as a parameter — `init_dms`'s limit-only filters at :389-397 gain the bound from `LAST_DM_SYNC` :523; NIP-59 randomization window); `ConversationMessage::id` uses `rumor.id` (the NIP-59 inner, unsealed message) when present (:139-144); `decrypt_dm` rejects/flags kind-4 without `?iv=` (:700-709); `recipient_has_inbox_relays` (:36) refactored to return `Vec<RelayUrl>` (kind 10050 via indexers, NIP-65 fallback) and `send_dm`/`send_dm_with_temporary_keys` (:588-599, :674-679) pass `Some(urls)` for both wraps (strict mode; zero-inbox fails closed with a user-facing error).
*   `src/stores/media/blossom_store.rs` (Modify — N9, S9): `get_auth_header` adds the BUD-11 `["server", url]` tag (:1237-1295); delete/mirror mint per-server tokens (:1488-1505, :1590-1601); `upload_pipeline` carries `media_proof` into the `/upload` fallback (:813) and preserves 402 payment headers after 404 preflight (vendor error path); mirror verifies the returned sha256 (:1628-1660); `download_blob` (:1067-1082) validates the URL (`is_public_media_url`) and verifies sha256 of the bytes unless the caller decrypts with AES-GCM. Tests: scoped token rejected cross-server; tampered mirror blob rejected.
*   `src/stores/media/nip96_store.rs` (Modify — N9): verify the response hash when `no_transform` (:238, from_tags :97-98); scheme-validate the endpoint URL.
*   `src/stores/nostr_client/types.rs` (Modify — N9): `convert_raw_tags` reads `tag_vec[4]` into `public_key` (:173-230).

### Batch 4 — privacy & secret handling

*   `src/utils/parsing/markdown.rs` (Modify — S1): delete `auto_link_bare_urls` and its placeholder machinery; bare-URL autolinking moves to the pulldown-cmark event level (map `Event::Text` through the bare-URL regex, emit link start/text/end events — the event-iteration pattern exists at `markdown_to_text`, :181-200); `convert_mermaid_blocks` (:91-123) stops decoding `&quot;`/`&#34;`/`&#x27;`/`&#39;` (keep only `&amp;` → `&`; never decode `&lt;`/`&gt;`); a final `sanitize_html()` pass after mermaid conversion as defense-in-depth; existing ammonia config at :129-177 otherwise unchanged. Tests: the two audited exploit chains (placeholder-swallow payload; mermaid `&amp;quot;` double-decode) produce no `onmouseover`/raw quotes.
*   `index.html` (Modify — S1): CSP `<meta http-equiv="Content-Security-Policy" …>` with the baseline directive set `default-src 'self'; script-src 'self'; worker-src 'self' blob:; connect-src 'self' wss: https:; img-src 'self' https: data: blob:; media-src 'self' https: blob:; style-src 'self' 'unsafe-inline'; font-src 'self' data:; object-src 'none'; base-uri 'self'` — lands **after** the S9 vendoring below (in-batch order). The deferred question narrows to verifying this baseline against the vendored bundle and each app surface (relay websockets, Blossom/NIP-96 uploads, AI-chat streaming, remote media), tightening what can be tightened; `style-src 'unsafe-inline'` (Dioxus inline style attributes) is the one baseline relaxation to attack first. `frame-ancestors` is not enforceable via a meta tag and is out of scope.
*   `src/stores/mostro/client.rs` (Modify — S2, R1, M5): `unwrap_mostro_response` (:148) gains `expected_daemon: &PublicKey` and rejects `sender != *expected_daemon` (mostrod signs all seals (the NIP-59 outer, signed layer) with its master keypair — verified: mostro checkout `src/app/admin_cancel.rs:29-30`, `admin_settle.rs:312`); `apply_mostro_action` (:682) stops ignoring `_sender`; monitor handle kept in a static session slot (:1316) with unregister in `mostro::reset_all`; the third-party client name in the comment at :679 replaced with an idea-level description (naming rule).
*   `src/stores/mostro/restore.rs` (Modify — S2): `handle_restore_event` (:421-443) applies the same daemon check on the standard-unwrap path (currently only `try_parse_rumor_direct` :500 has it). Test: restore poisoning rejected.
*   `src/services/cloud_backup/crypto.rs` (Modify — S3): `derive_backup_key(passphrase, salt: &[u8; 16])` via scrypt (N=2¹⁵, r=8, p=1, 32-byte output); random salt per backup stored alongside the ciphertext; encryption via the existing chacha20poly1305 dependency with associated data bound to `sub`. Tests: round-trip with passphrase; wrong passphrase fails.
*   `src/services/cloud_backup/types.rs` (Modify — S3): versioned `BackupBundleV2 { v: 2, salt, kdf_params, nonce, ciphertext }`; v1 read path retained with a "re-encrypt with passphrase" migration banner; v1 write path deleted. The next backup after upgrade prompts for a passphrase, re-encrypts as V2, and re-uploads; v1 files remain readable until then. Test: v1 file decrypts via the legacy path.
*   `src/services/cloud_backup/manager.rs` (Modify — S3): passphrase prompt (two-field confirm) on backup and restore; empty passphrase refused.
*   `src/routes/settings/home.rs` (Modify — S3): the backup/restore UI hosts the passphrase prompt fields.
*   `src/utils/zeroize_string.rs` (Modify — S3): applied at their definition sites — `access_token` (GoogleAuthResult) and `nsec_input`/`nwc_uri` (the restore bundle) in `src/services/cloud_backup/types.rs` (:24, :40); the login form's `nsec_input` signal in `src/routes/home/login.rs` (:479); the Google-backup mnemonic `words` binding in `src/routes/home/login.rs` (:380-391) — the Mostro mnemonic at `stores/mostro/keys.rs:61` is already zeroized (`nsec_hex` already uses it).
*   `src/stores/ui/ai_provider_store.rs` (Modify — S3): API-key fields get a manual redacted `Debug`.
*   `src/stores/publish_queue/processor.rs` (Modify — S5): `send_routed` (:48-76) strict-target mode — `Some(urls)` → ephemeral-connect missing relays (`relay::coverage::connect_ephemeral_relays`) and `sender.to(urls)` with **no** WRITE fallback and no broadcast; explicit guard: never `broadcast()` a `Kind::GiftWrap` event with unspecified relays — resolve and target instead. Strict mode is opt-in per enqueue (existing `Some`-callers keep prefer-then-fallback semantics; B4 audits and lists them); zero-inbox resolution fails closed with a user-facing error + retry. Test: gift-wrap never hits the WRITE pool; targeted send reaches a non-pool relay; zero-inbox send fails closed with the error surfaced.
*   `src/stores/shop_store/orders.rs` (Modify — S5, S6): `send_gift_wrapped_rumor` (:383-395) targets inboxes; `process_order_message` (:802-868) requires `sender_pubkey == Some(order.merchant_pubkey)` for PaymentRequest/StatusUpdate/ShippingUpdate, else skip + log; `listen_for_order_updates` skips self-addressed copies (also fixes phantom seller orders); `create_shop_order` gets per-merchant `payment_proof` and per-merchant subtotals in the payment receipt (:627-673); the `"cashu"` payment-method string stays gated off until isolated proofs exist. Tests: forged status update ignored; self-copy skipped; two-merchant cart sends distinct proofs.
*   `src/components/viewers/nest_viewer.rs` (Modify — S7): the 30312 promotion effect (:455-541) shows a speaker-invitation dialog (accept/decline — `declined_publish` state exists at :482) before `promote()`; `promote()` (:1532-1545) calls the engine `mute()` before `start_publishing`; `is_joinable()` enforced on `service_url` at join (:868-893) and in the promotion effect (:502). Test: promotion without consent spawns no publish task.
*   `public/moq-nest.js` (Modify — S7, S9): `micMuted: true` initial (:86) — the publisher starts muted; the dynamic import of `@moq/net` (:58) switches to the local `public/vendor/moq-net.esm.js` bundle.
*   `src/services/nests_audio/native.rs` (Modify — S7): `AtomicBool::new(true)` for the muted flag (:246); `do_start_publishing` (:448-450) respects `is_muted`.
*   `src/utils/nips/nip98.rs` (Modify — S7): `create_auth_header` (:31) and `create_auth_header_with_payload` (:78) reject non-https URLs. Test: http auth URL refused.
*   `src/utils/nips/nip53.rs` (Modify — S7): `is_joinable` (:1048) is the enforcement predicate consumed by nest_viewer (https + public).
*   `src/stores/auth_store.rs` (Modify — S8): logout additions — clear the AI-provider IndexedDB via the `ai_chat_store` clear function (same one used at :1413), call `mostro::admin_keys::clear()` (exposed at `stores/mostro/mod.rs:85`, never called today), delete `PREFS_CACHE_PREFIX{pubkey}` keys (`user_prefs/mod.rs:78,80`); Google Backup restore stops persisting `STORAGE_KEY_AUTO_PASSWORD` to storage (:679-680 — in-memory only for the session); `cancel_password_prompt` (:1578-1593) also deletes it.
*   `src/platform/storage.rs` (Modify — S8): `save_store` (:144-155) writes atomically — temp file + rename, `0o600` mode on create via `OpenOptions`.
*   `src/stores/nwc_store.rs` (Modify — S8): create with `mode(0o600)` before writing content (:31-44).
*   `package.json` (Modify — S9): `@moq/net@0.1.2` dev dependency + `moq:build` esbuild script following the `git-worker:build` pattern.
*   `public/sw.js` (Modify — S9): `new URL(event.request.url).origin === self.location.origin` at :74; `openWindow` target validation (same-origin paths only) and the `client.url.includes(origin)` substring check fixed at :235-244. Test: prefix-bypass URL rejected.
*   `public/google-drive.js` (Modify — S9): `encodeURIComponent(fileId)` (:150, :163); `info.aud === CLIENT_ID` check in signIn (:64-73); upload `Location` host validated (https + allowlist: `www.googleapis.com`, `*.googleusercontent.com`) before PUT (:122-128).
*   `src/utils/url_metadata.rs` (Modify — S9): `is_public_media_url` + bounded body read (content-length cap + chunked counter) (:43-95). Test: oversized download aborted.
*   `src/components/mostro/attachment_download.rs` (Modify — S9): sanitize filenames — strip path components, length cap (:45-49).

### Batch 5 — relay lifecycle & subscription hygiene

*   `src/hooks/use_relay_subscription.rs` (Modify — use_drop class, R1, R8, R9): `use_drop` spawns via `spawn_forever_catch_unwind` (:246-248); `sub_state.write().take()` the stored `Arc` before `Arc::try_unwrap` (:241-260) so `handle.unregister()` runs; `use_relay_subscription_to` gains a generation counter (AtomicU64) — stale subscribe tasks abort before `sub_state.set`; empty `relay_urls` → keep the filter `None` (no subscription) instead of pool-wide Auto (:134-135, :181-182); subscription ids pre-generated and registered before `subscribe().with_id(...)`. Test: dropping the hook after subscribe runs `handle.unregister()` (mock dispatcher).
*   `src/hooks/use_group_subscription.rs` (Modify — use_drop class, R1, R5): same `use_drop` + `take()` fixes (:193-217); relays added with GOSSIP at :137.
*   `src/routes/home/mod.rs` (Modify — use_drop class, R5): `use_drop` spawn fix (:3227-3234); feed relays added with GOSSIP, tracking only newly-added URLs (:2583-2669).
*   `src/platform/spawn.rs` (Modify — use_drop class): doc comment at :6 warns that `dioxus::prelude::spawn` is dead code inside `use_drop`.
*   `src/stores/notification_dispatcher.rs` (Modify — R1, R8, M4): `DispatcherHandle::create` (:407-419) stops caching `dispatcher.client` — `nostr_client::get_client()` resolves at `unregister` (:422-427); on `Shutdown`, drain `inner.subscribers` (drop all senders → listeners' `rx.recv()` returns `None` → `OnEnd` hooks fire) and clear the map; the 1000ms re-attach sleep (:311, :393) replaced by the epoch-guarded Notify — `rebuild_client` bumps a client-generation `AtomicU64` inside the client-swap critical section and calls `notify_waiters()`, and consumers re-check their generation before awaiting. Tests: rebuild → OnEnd fires; no subscriber leak across rebuild; a signal during consumer unwind is not lost (generation re-check).
*   `src/stores/relay/pool.rs` (Modify — R3, R9): `reset_pool_to_defaults` (:60-94) — the D1 resolution: skip force-removal for DISCOVERY-capable and `DEFAULT_INDEXER_RELAYS` members, stop removing `USER_RELAY_METADATA` (login-time only); the `pool.retain(...)` mirror update (:84-88) applies the same exemption set so `RELAY_POOL` stays consistent with the client pool; `remove_blocked_relays_from_pool` (:41) adds `.force()`. Test: logout → `fetch_events_from_indexers` succeeds. **Lands in one PR with B2's R6 `set_read_only` change.**
*   `src/stores/relay/health.rs` (Modify — R4): `poll_relay_health` (:57-112) counts failures only for `Disconnected | Terminated | Banned` (and sustained failed `Connecting`); `Sleeping | Initialized | Pending` are healthy; module doc (:1-13) updated. Test: Sleeping relay accrues no failures.
*   `src/stores/relay/coverage.rs` (Modify — R5, R8, M4): `connect_ephemeral_relays` (:494-509) — membership via parsed `RelayUrl` equality (normalize trailing slash), status-agnostic (in-pool counts even if Sleeping), removal recorded only where `add_relay` returned `Ok(true)`, `Ok(false)` not ignored; the failed-connect reclaim stops force-removing in-pool persistent relays (:577-583); `cleanup_gossip_relays` (:620-638) skips `EPHEMERAL_IN_USE` + active Nest room relays; the re-attach sleep (:687) replaced by the epoch-guarded Notify (generation counter + notify_waiters; consumers re-check their generation before awaiting). Tests: persistent NIP-65 relay survives a feed switch + ephemeral cycle; nest relay survives the 5-minute sweep.
*   `src/stores/relay/room_relays.rs` (Modify — R5): the nest room registry consulted by the gossip sweep.
*   `src/components/viewers/profile_viewer.rs` (Modify — R5): relay list predicate `has_gossip() && !has_discovery()` (:219-233) — matches the ephemeral shape actually created.
*   `src/stores/relay/connection.rs` (Modify — R7): `wait_for_user_relays` (:180-195) re-checks `HAS_SIGNER` inside the poll loop (currently peeked once at :181) and aborts when it flips false; `wait_for_gate` (`src/stores/nostr_client/mod.rs:188-199`) gains the same loop check. Test: a gate wait aborts on logout.
*   `src/stores/nostr_client/facade.rs` (Modify — R7): `get_client()` moves after the await at :210-215 (facade first — it covers most consumers; the other audited sites follow the same pattern).
*   `src/hooks/use_nostr_resource.rs` (Modify — R7): reads `USER_RELAYS_APPLIED` reactively (re-runs on flip); `fetcher()` lazy.
*   `src/stores/nostr_client/mod.rs` (Modify — R8): `rebuild_client` bumps the client-generation `AtomicU64` inside the client-swap critical section and signals the Notify consumed by the dispatcher/eose/coverage re-attach loops.
*   `src/stores/eose_tracker.rs` (Modify — R8): the 1000ms re-attach sleep (:90) replaced by the epoch-guarded Notify (generation re-check before awaiting).
*   `src/stores/subscription_manager.rs` (Modify — R8): `spawn_subscription_opts` (:406-411) pre-generates the `SubscriptionId`, registers the dispatcher entry, then subscribes with the id (order swap).
*   `src/stores/ui/notifications.rs` (Modify — R8): `SUBSCRIPTION_ID` cleared synchronously in `stop_realtime_subscription` (:417-430; the clear at :429 follows the awaits — moved before them); the one-shot `WaitDurationAfterEOSE(600s)` realtime subscription replaced by a re-arm loop (on_end → restart with `since` = last sync); `spawn_etag_qtag_subscriptions` (:432-490) consolidated to ≤5 tracked subscriptions with combined OR filters, ids kept, unsubscribe on stop. Test: notifications re-arm after 600s (mock clock).
*   `src/stores/nostr_client/fetching.rs` (Modify — R9): `fetch_events_quorum_multi` (:92-255) — Drop guard unsubscribes all pool REQs; per-relay EOSE dedup via the message's `relay_url`; `RelayMessage::Closed` marks the relay done (exit when all done or quorum reached); `target == 0` → immediate `Ok(vec![])`.
*   `src/hooks/use_mostro_session.rs` (Modify — R9): empty `relay_urls` → filter stays `None` (:58-82) — no Auto broadcast of DM/Mostro filters.
*   `src/stores/relay/refusal.rs` (Modify — R9): auth-required refusals are not stamped while the SDK is authenticating (gate on `HAS_SIGNER` + in-flight auth state); `REFUSALS` cleared on login/logout.
*   `src/stores/relay/specialty.rs` (Modify — R9): marketplace relays get GOSSIP instead of DISCOVERY, comment updated (:625-627).

### Batch 6 — crash/abort class

*   `src/stores/cashu/internal.rs` (Modify — P1): `get_shared_localstore` (:116-128) creation guarded by `tokio::sync::OnceCell`; `SHARED_LOCALSTORE` written synchronously after the await — never hold a `RefCell` write across `.await`. Test: concurrent init + publish-persistence access.
*   `src/hooks/use_nest_audio.rs` (Modify — P2): `publish_presence_goodbye` (:184-199) snapshots room data + presence inputs before `spawn_detached` and passes them as values.
*   `src/stores/cashu/ws.rs` (Modify — P5): `WsSubscription { sub_id, receiver, … }` handle whose `Drop` calls `close_connection` (:114 — currently zero callers); the `WS_CLOSURES` removal in `cleanup_subscription_state` (:103-105) moves behind a `spawn_local` microtask (clear JS handlers first, invalidate the executing closure instead of dropping it mid-flight); the watch paths (:823-891) drop via the handle.
*   `src/components/animated_qr.rs` (Modify — P6): `generation` read via `.peek()` before computing the next value (:48-105). Test: effect runs once per external dependency change — no spin.
*   `src/hooks/use_unsaved_changes.rs` (Modify — P6): `closure_id` via `.peek()` (:87-98).
*   `src/routes/mod.rs` (Modify — P8): the two scroll-restore effects merge (:1010-1043); `previous_route_key` writer reads the current route signal (re-runs on navigation); `sidebar_total_pages` joins the sidebar clamp's `use_reactive` tuple (:974-979).
*   `src/routes/home/mod.rs` (Modify — P10): the native NDB `subscribe(SubKey::FollowingFeed, …)` block (:2930-2950) moves **before** the notifications loop (:2841-2928).
*   `src/stores/ndb/unknown_ids.rs` (Modify — P10): `is_empty` includes `event_queue` (:38-40); the drain takes the queue and loops until ids and queue are both empty, merging concurrent pushes — no `mem::swap` over a live queue; `send_and_clear` (:137-179) replaces unclosed `client.subscribe` with one-shot `nostr_client::fetch` (kind 0 via the indexer path) or tracked-and-closed subscriptions.
*   `src/platform/geolocation.rs` (Modify — P11): the JS promise fix (call `resolve`, set `settled`, `clearTimeout`) (:9-39) and `serde_wasm_bindgen` decoding (fixes the double-encoding at :79-97).
*   `src/components/qr_scanner.rs` (Modify — P11): `use_drop` → `stop_camera` via `spawn_forever_catch_unwind` (uses the B5 primitive — pull it forward if B6 lands first).
*   `src/services/aggregation/streaming.rs` (Modify — P11): `Clone` removed from `InteractionStreamHandle` (:17-44); the five call sites keep one handle.
*   `src/stores/payto_targets_cache.rs` (Modify — P11): RAII guard removes the in-flight entry on drop (:30-96).
*   `src/stores/profiles.rs` (Modify — P11, M1): singleton guard (OnceLock/AtomicBool) on `start_profile_sweep` (:1496); M1 splits `PROFILE_QUEUE_VERSION` from `PROFILE_CACHE_VERSION`.
*   `src/stores/mostro/cleanup.rs` (Modify — P11): singleton guard (:76).
*   `src/stores/mostro/client.rs` (Modify — P11): singleton guard (:1267).
*   `src/stores/cashu/offline_receive.rs` (Modify — P11): singleton guard (:98).
*   `src/platform/download.rs` (Modify — P11): `revoke_object_url` deferred via a `gloo_timers` timeout (:96-102).
*   `src/utils/download.rs` (Modify — P11): same (:199-205).
*   `src/components/voice/recorder.rs` (Modify — P11): auto-stop transitions state and collects the blob (mirrors the manual path :147-216) (:107-121).
*   `src/hooks/use_reaction.rs` (Modify — P11): signal reads move out of the `PartialEq` — compare plain snapshots (:75-81).

### Batch 7 — Android/JNI + audio platform defects

(B7's items roll up several audit findings whose sub-IDs are recorded in the audit registry, not the predecessor's batch list; tag them from the registry when it is copied in-repo — see The Problem preamble.)

*   `src/platform/android_signer.rs` (Modify — B7/JNI-ipc): `call_content_resolver` IPC (:544-:700 region) moves inside `tokio::task::spawn_blocking` on a dedicated JNI-attached thread (`vm.attach_current_thread`, pattern at :815-:819). Test: a concurrent IPC call does not block the UI task (instrumented timeout).
*   `src/platform/android_signer.rs` (Modify — B7/JNI-refs): local references bounded with `with_local_frame` in the pick loops; `exception_clear` on error paths (repo-wide helper). Test: a loop producing more than 16 local references completes.
*   `src/platform/android_signer.rs` (Modify — B7/JNI-nonce): `already_in_flight` (:187, :221, :424) replaced with a per-operation nonce — a fresh 16-byte hex nonce passed as the `nb_nonce` intent extra and echoed by the response; responses with a missing or mismatched nonce are rejected (mirrors the SignEvent payload validation at :336-352). Test: stale/mismatched nonce response rejected.
*   `src/platform/mobile.rs` (Modify — B7): `is_null()` checks before `get_string` (:90-126). Test: a null string extra returns `None`, no panic.
*   `src/platform/pip.rs` (Modify — hygiene): class name normalized to dot form (:23).
*   `src/services/nests_audio/android.rs` (Modify — hygiene): class name normalized to dot form (:17).
*   `src/services/nests_audio/native.rs` (Modify — B7/audio-abort): replaced decode tasks are aborted (SubState replacement aborts the previous `AbortHandle` — dropping a handle does not abort). Test: replacing a decode task aborts the previous one.
*   `src/services/nests_audio/native.rs` (Modify — B7/audio-track): `do_start_publishing` (:546) checks `self.track` (:541) before building the input stream. Test: start without a track errors instead of building the stream.
*   `src/services/nests_audio/native.rs` (Modify — B7/audio-ring): the ring-buffer `extend`/`drain` (:820-823, `pcm_buffer.drain` :709) move out of the cpal callback — the callback only writes into a preallocated lock-free SPSC ring (no allocation, no locks); the encoding thread in `do_start_publishing` drains it. Test: the callback under load never allocates or blocks.
*   `src/services/nests_audio/native.rs` (Modify — B7/audio-bridge): read-only pollers use `get_bridge_or_none` — no auto-creation of bridges (dropped from the predecessor's B7; restored).

### Batch 8 — performance & hygiene

*   `src/stores/profiles.rs` (Modify — M1): queue-length version split from cache-content version (consumers re-evaluate only on what they render).
*   `src/components/note_card.rs` (Modify — M1): the author `use_memo` (:113-128) stops calling `queue_profile_request`/`author_metadata.set` during render — moves to an effect; `NoteCountsSync` (:699-768) equality-guards each `set` (peek-compare).
*   `src/components/rich_content/mentions.rs` (Modify — M1): in-flight guard + negative cache (:71-98).
*   `src/routes/dms.rs` (Modify — M1): `two_days_ago` memoized once per mount (:273-274).
*   `src/stores/social/dms.rs` (Modify — M1): `send_dm` appends optimistically instead of a full `init_dms()` (:601).
*   `src/services/sync.rs` (Modify — M2): write only on change (:74-81).
*   `src/components/music/player/mod.rs` (Modify — M2): evals gated on `is_playing` (:129-156, :441-482).
*   `src/stores/audio/music_player.rs` (Modify — M2): change guards (:1549-1616).
*   `src/routes/home/mod.rs` (Modify — M2): skip the eval when `ENGAGED_IDS` is empty (peek) (:3287-3342).
*   `src/stores/ui/online_status.rs` (Modify — M2): event listener where possible (:34-46).
*   `src/stores/ndb/worker.rs` (Modify — M2): channel-driven wake instead of fixed-interval polls.
*   `src/platform/storage.rs` (Modify — M2): `OnceLock<PathBuf>` for the Android data_dir (:82-92).
*   `src/stores/feed_cache_db.rs` (Modify — M3): batched `put_lru_entry` (single readwrite transaction, mirroring `put_feed_page` :374-436).
*   `src/stores/feed_cache.rs` (Modify — M3): dead `touch_items` deleted — the web impl (:459-471) and the non-web stub (:158-162) — replaced by the batched path; `load_cached_feed` (:270-275) and eviction (:436-441) use it.
*   `src/stores/feed_cache.rs` (Modify — M3): `load_cached_feed` (:270-275) and eviction (:436-441) use the batched path.
*   `src/stores/edit_cache.rs` (Modify — M4): LRU bound + `clear_edit_cache()` registered in the logout registry.
*   `src/stores/ui/scroll_restore.rs` (Modify — M4): bounded history.
*   `src/stores/relay/coverage.rs` (Modify — M4): per-pubkey map bound; `clear_coverage` (currently dead code) registered in the logout registry.
*   `src/stores/account_reset.rs` (Create — M4; see cross-cutting modules): the registry calls every account-scoped reset — mostro admin keys, user_prefs (subscriptions + cache + stop), bookmarks/pinned_notes/pinned_communities signals, contacts cache, edit cache, relay coverage, nip65 `OWN_LIST_APPLIED_AT` + NIP-51 relay signals, blossom in-memory store, publish queue in-memory state (per R6; the per-pubkey persisted store survives), plus the Batch 3/4 additions (enumerated: cashu `reset_wallet_state` + `clear_shared_localstore`, `signer::clear_signer`, the AI-provider credentials store clear, `mostro::admin_keys::clear`, PREFS_CACHE key deletes). B8 deletes the B2-B4 inline logout additions it absorbs so each reset has one call site. Test: snapshot all listed signals before logout, assert all `None`/empty after.
*   `src/stores/auth_store.rs` (Modify — M4): `logout()` calls `reset_all_account_state()`.
*   `README.md` (Modify — M5): CDK 0.18.3 / cdk-redb / rust 1.95.
*   `AGENTS.md` (Modify — M5): same version corrections; the `stop_subscriptions()` claim becomes true after Batch 3.
*   `clippy.toml` (Modify — M5): the remaining raw SDK call sites migrate to the sanctioned wrappers (`src/routes/home/mod.rs`, `src/services/aggregation/streaming.rs`, `src/services/search/*.rs`, `src/stores/mostro/client.rs`, `src/stores/cashu/nutzap.rs`, `src/stores/social/group_store/*`) and the four commented-out `disallowed-methods` entries activate.
*   `public/docs/changelogs/{version}.md` (Create — every batch): per-batch changelog entry, per repository convention.

### Verification Plan

*   **Compilation/Build**: `dx check --platform web`; `cargo check` on all four feature targets (web default; `--no-default-features --features desktop`; `mobile`; `playstore`); `npm run build` for the S9 vendoring change; release-mode `cargo build --release` + desktop run for every P-series fix and B5 cleanup-class fix (`panic = "abort"` diverges from dev); B4's plain-JS commits add a `node --check` syntax gate and a `dx serve` manual smoke step (see Risks & Mitigations).
*   **Unit Tests**: `cargo test` (inline `#[cfg(test)]` blocks per repo convention) — the per-finding tests are enumerated with each entry above where a unit-testable assertion exists (coverage rule: Detailed Implementation Plan preamble).
*   **Static Analysis & Linting**: `cargo clippy -D warnings` on all four targets; `clippy.toml` `disallowed-methods` active from M5.
*   **Integration**: the account-reset snapshot test (M4); logout → `fetch_events_from_indexers` succeeds (R3/R6, one PR); gift-wrap send-target inspection (S5).
*   **Regression (S1)**: the two audited exploit chains as unit tests — placeholder-swallow payload and mermaid double-decode payload.
*   **Manual smoke**: `dx serve` for web-affecting fixes; desktop release run for the crash class.
*   **Licensing**: `scrypt` registry LICENSE read and classified in the PR description (expected MIT OR Apache-2.0) before its commit lands.

--------------------------------------------------------------------------------

<!-- Provenance: Indicates initial structural drafting via EGM. -->

*Drafted with EGM*
