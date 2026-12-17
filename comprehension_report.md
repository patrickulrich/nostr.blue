# Comprehension Report — Stage 6 (Comprehension Test)

- **Target:** `/home/patrick/nostr.blue/docs/designs/radio-remediation.md`
- **Ranges audited:** FeatureRange lines 1–259; DetailedRange lines 260–502 (full document read; self-containment judged from the document alone)
- **Reviewer:** `egm-comprehension` (Naive Reader persona; no document standard; no GoldfishContext — this stage reads the document alone)
- **Date:** 2026-12-16

## What this proposes

nostr.blue's `/radio` page — a ~40,000-station catalog published as kind-31237 Nostr events on the third-party WaveFunc relay — is broken because the app treats WaveFunc as a general pool relay even though the relay only accepts radio-shaped events, so the app's own refusal machinery bans it and every radio feature starves. The central move is to reclassify WaveFunc as a GOSSIP-only, targeted-access specialty relay (the pattern already used for the attestation relay), so ordinary app traffic can structurally never reach it and radio traffic reaches it only through explicit per-relay calls. On top of that, the design repairs reads (a concurrent two-lane fetch — targeted WaveFunc plus the general pool — a dedicated single-relay search entry point with a 100-result limit and 2–80-character guard, and DB-first station resolution racing relay hints), writes (every radio publish gets explicit dual destinations — the user's write relays plus WaveFunc — and the favorites read-modify-write gains the `#l` label filter WaveFunc requires, fixing the `EmptyBaseWhileLocalDataExists` abort), and playback (parse WaveFunc's real content-JSON schema, normalize bps/kbps bitrates, replace two contradictory stream rankers with one, and make fallback and cleartext handling platform-aware and self-consistent). The work ships in three independently green phases — relay isolation and verified writes (P0), schema parity and unified playback (P1), and optional discovery/social polish (P2) — with embeds and share links resolving along the way.

## How the existing system works, per this document

Today WaveFunc is added to the pool at login with READ|GOSSIP capabilities and strict subscription verification; ordinary REQs (home feed, preferences blob, profiles) are routed to it, refused with `CLOSED "restricted:"`, and a "refusal layer" bans it for 180 seconds — and because login warmup eagerly loads radio favorites, this happens for every signed-in user, so radio fetches skip the only relay holding the catalog. The connection wait short-circuits on a general fallback relay (`nos.lol`) while WaveFunc is still connecting; writes are enqueued without explicit targets so broadcast delivery never reaches the non-WRITE relay; and the favorites update aborts because its probe omits the label WaveFunc requires while the local database holds a copy. The parser reads superseded field shapes (losing description and country for ~94% of live stations), treats bps values as kbps, and nostr.blue's own publisher writes empty content that fails WaveFunc's schema; search broadcasts a `search` filter to relays that don't support it and trips WaveFunc's minimum-length and fixed-100-result rules, with per-relay errors swallowed into empty results so no fallback fires. Playback runs two rankers that disagree on the best stream, leaks fallback state across tracks, desyncs Android's native queue from the retry URL, and blocks the ~42% of stations streaming over plain `http://` on web and Android.

**Clarity evaluation:** The document is unusually traceable — each of the six defect classes carries file:line anchors and maps forward into Goals, CUJs, the technical plan, per-file change specs, and the verification plan; GOSSIP semantics, the E2E/MockRelay override, the dual-lane fetch, and the ranker weights are all defined inline; no section resisted paraphrase, so there are no Blockers. The gaps that remain are a handful of load-bearing-but-unexplained behaviors and one-off project identifiers. Per the audit rule, Nostr protocol vocabulary (kinds, tags, NIP numbers, REQ/CLOSED semantics, naddr) is treated as external domain-standard and is not flagged.

## Findings

### C-1 — 🟡 Major

- **Affected scope:** `allow_write_fallback` / `ALLOW_WRITE_FALLBACK = "1"` — "Writes: dual-destination, verified read-modify-write" (lines 148–166) and detailed files 8, 9, 14, 15 (lines 324, 326, 335, 370, 376)
- **Discrepancy & rationale:** This boolean (a new field in `ReplaceablePublishOptions`, set to `true` for the favorites update and `"1"` publish-queue metadata elsewhere) is never defined: the document never states what falls back, to what, or on which failure. It cannot be inferred from context, because the target list already includes the user's write relays unioned with WaveFunc (`radio_publish_target_relays`), so "fall back to write relays" is not obviously what it means. Since the dual-destination delivery and CUJ 3's "no abort" outcome lean on this flag, a fresh implementer cannot derive its behavioral contract. One sentence defining the fallback semantics is needed.

### C-2 — 🟡 Major

- **Affected scope:** "Alternatives Considered" preamble (line 186), resolved only by "Additional Resources" (line 246)
- **Discrepancy & rationale:** Line 186 opens with "The remediation plan did not carry a standalone alternatives section; the rejections below are drawn from its audit-correction table" — but this document's own title is a remediation plan and it does carry an alternatives section, so on first read the sentence is self-contradictory. The actual referent is the predecessor document ("Architecture Review & Audited Remediation Plan"), which is identified by description only 60 lines later, and never given a path or link, unlike the WaveFunc and nostr-sdk resources alongside it. A fresh reader cannot locate or consult the "audit-correction table" that eight of the nine alternatives claim provenance from. Adding "predecessor" to line 186 and a path to line 246 resolves it.

### C-3 — 🟢 Nit

- **Affected scope:** `FetchProfile::Std` / `FetchProfile::Ui` — dual-path reads diagram (lines 128–131) and file 6 (line 306)
- **Discrepancy & rationale:** The two fetch lanes deliberately pick different profiles (Std for the targeted lane, Ui for the Auto lane), implying the choice matters, but the project's FetchProfile concept — presumably a timeout/behavior class — is never defined or referenced to a file. A fresh reader cannot tell what the profiles trade off or why the lanes differ.

### C-4 — 🟢 Nit

- **Affected scope:** "the refusal layer" — Overview (line 13), Problem §1/§5 (lines 21, 29), Goals (line 37), CUJ 2 (line 70), Alternative B (line 197)
- **Discrepancy & rationale:** The mechanism's behavior is well described (`CLOSED "restricted:"` → one-strike 180-second ban → refused relays filtered out of fetches), but the document never says which component implements it — app code or SDK — or where it lives, while nearly every other mechanism in the document carries a file:line anchor. A reader verifying the "zero `CLOSED \"restricted:\"`" goal has no enforcement point to inspect.

### C-5 — 🟢 Nit

- **Affected scope:** "client rebuild" / `Arc::ptr_eq` guard / "dead-pool fast-fail" — lines 134, 138, 306, 364
- **Discrepancy & rationale:** These assume the reader knows the app tears down and rebuilds its shared Nostr client (on login/logout) and that in-flight fetches must detect the swap via pointer equality and retry — stated nowhere in the document. "Keep the dead-pool fast-fail" (line 306) likewise references an existing behavior without describing it.

### C-6 — 🟢 Nit

- **Affected scope:** `publish_verified_replaceable` location — Problem §3 (line 25: `replaceable_publish.rs:605`) vs file 8 (line 324: "line 582")
- **Discrepancy & rationale:** Two different line anchors are given for the same existing function with no explanation; at least one is stale, and a fresh implementer following the wrong one lands in the wrong place.

### C-7 — 🟢 Nit

- **Affected scope:** Phase framework — Non-Goals (line 49) and Open Questions (line 54) vs first phase headings (lines 174, 180) and the Detailed Implementation Plan (lines 264, 385, 438)
- **Discrepancy & rationale:** "Phase 3" is invoked ~130 lines before the document establishes that the work is phased at all, and the reader learns Phase 3's contents without ever seeing what Phases 1–2 are. The Overview never says "three phases"; one sentence there would anchor every later phase reference.

### C-8 — 🟢 Nit

- **Affected scope:** One-off project identifiers — `RADIO_FAVORITES` (line 314), `NOSTR_CLIENT` (line 208), `RadioFetchTask` (line 215), `rank_streams(...)` (line 435), `mentions.rs` (line 294), "staff lists" (line 455), music-vote events kind 33169 (lines 168, 382)
- **Discrepancy & rationale:** Each is inferable from context but none is defined or pathed. `mentions.rs` is the most consequential: it is cited as a consumer to check ("see also file 7 and the `mentions.rs` consumers") yet never appears in the implementation plan's file list, so the reader cannot tell whether it changes or is merely affected; `rank_streams` appears only in file 23 while file 17 defines `stream_score` and deletes the two old rankers, leaving the relationship unstated.

### C-9 — 🟢 Nit

- **Affected scope:** File 24 (line 443) — "`now_millis()` stays untouched — `tests/source_hygiene.rs:925` sanctions its `SystemTime` use"
- **Discrepancy & rationale:** The operative instruction (don't move `now_millis`; a hygiene test will fail) is clear, but the underlying repo rule — that direct `SystemTime` clock use is generally forbidden outside sanctioned sites — is never stated, so "sanctions its `SystemTime` use" reads as unexplained trivia to a fresh reader. The same light-touch assumption appears with "the four SDK denials" (line 493) and the "`account_reset.rs` classification contract and its AST test" (line 240), though those two convey enough consequence to act on.
