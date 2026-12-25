# NKBIPs — Nostr Knowledge Base Implementation Possibilities

Authoritative reference for the 8-spec NKBIP series (`nkbip-01`..`nkbip-08`), verified Nostr event addresses, relay availability caveats, local repository archiving, and ready-to-build blueprints for currently unimplemented specs (`NKBIP-05` and `NKBIP-07`).

---

## 1. Series Overview & Authoritative Sources

NKBIPs (*Nostr Knowledge Base Implementation Possibilities*) are an external community specification series from the GitCitadel project, started in 2024 by `liminal` (`npub1m3xdppkd0njmrqe2ma8a6ys39zvgp5k8u22mev8xsnqp4nh80srqhqa5sf`) and maintained on Nostr by `Silberengel`:

- **Maintainer `npub`**: `npub1l5sga6xg72phsz5422ykujprejwud075ggrr3z2hwyrfgr7eylqstegx9z`
- **Maintainer hex pubkey**: `fd208ee8c8f283780a9552896e4823cc9dc6bfd442063889577106940fd927c1`
- **Primary relays** (`specialty::urls::KNOWLEDGE_BASE` — `GOSSIP`-only): `wss://thecitadel.nostr1.com`, `wss://theforest.nostr1.com` (secondary: `wss://nostr.wine`, `wss://mercury-relay.imwald.eu/relay`)
- **Historical origin**: [`github.com/limina1/NKBIPs`](https://github.com/limina1/NKBIPs) holds only the outdated 2024 draft (using `e`-tag article headers); never treat it as the current spec text.
- **Web mirrors**:
  - `kind 30817` docs (`01`, `03`, `04`, `07`): `https://nostrhub.io/<naddr>` (NostrHub indexes `30817` only).
  - `kind 30818` docs (`02`, `05`, `06`, `08`): `https://wikistr.imwald.eu/nkbip-XX` (note: the older `.com` wiki domain has lapsed and is parked — never link it!).

> **Why every NKBIP is archived locally in git:** `NKBIP-08` currently lives on a **single relay** (`wss://nostr.wine`) and `NKBIP-05` on only **two relays**. Keeping verbatim snapshots in `assets/docs/nips/nkbip_*.md` (supported specs) and `docs/specs/nkbip/nkbip_{05,07}.md` (reference-only specs) ensures `nostr.blue` never loses specification texts even if niche relays go offline.

---

## 2. Complete 8-Spec Catalog (`NKBIP-01` .. `NKBIP-08`)

Source of truth in code: `NKBIP_CATALOG` in [`crates/protocol/src/nips_registry/registry.rs`](../../crates/protocol/src/nips_registry/registry.rs). All `naddr` strings below use de-facto **big-endian** kind encoding (verified against `nostr 0.45` and NostrHub) and include primary relay hints.

| # | Title | Defines | Spec Kind | Status in `nostr.blue` | Local Snapshot | Verified Live `naddr` |
|---|---|---|---|---|---|---|
| **01** | Curated Publications | `30040` (index), `30041` (section) | `30817` | **Supported** (`/publications`, `/nips/nkbip-01`) | `assets/docs/nips/nkbip_01.md` | `naddr1qvzqqqrcvypzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqydhwumn8ghj7argv43kjarpv3jkctnwdaehgu339e3k7mgprfmhxue69uhhg6r9vehhyetnwshxummnw3erztnrdaksqzrwdd3xjupdxqcs64z8m4` |
| **02** | Vector Embeddings | `1987` (extends NIP-32) | `30818` | **Supported** (`embedding_store`, Related Embeddings panel, `/nips/nkbip-02`) | `assets/docs/nips/nkbip_02.md` | `naddr1qvzqqqrcvgpzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqydhwumn8ghj7argv43kjarpv3jkctnwdaehgu339e3k7mgprfmhxue69uhhg6r9vehhyetnwshxummnw3erztnrdaksqzrwdd3xjupdxqeq59xef0` |
| **03** | Citations | Regular kinds `30` (internal), `31` (web), `32` (hardcopy), `33` (AI prompt) + `[[citation::…]]` | `30817` | **Supported** (`/citations`, inline prose minicards, `/nips/nkbip-03`) | `assets/docs/nips/nkbip_03.md` | `naddr1qvzqqqrcvypzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqydhwumn8ghj7argv43kjarpv3jkctnwdaehgu339e3k7mgprfmhxue69uhhg6r9vehhyetnwshxummnw3erztnrdaksqzrwdd3xjupdxqes4gdasn` |
| **04** | Directories (Public/Private) | `30045` (UNIX-style nested dirs, NIP-44 ciphertext for private items) | `30817` | **Supported** (Publications Bookshelf `my-book-collection`, `AddressViewer`, `/nips/nkbip-04`) | `assets/docs/nips/nkbip_04.md` | `naddr1qvzqqqrcvypzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqydhwumn8ghj7argv43kjarpv3jkctnwdaehgu339e3k7mgprfmhxue69uhhg6r9vehhyetnwshxummnw3erztnrdaksqzrwdd3xjupdxq6q385zc2` |
| **05** | JSON Web Token | `13004` (`J` tag binding JWT pubkey ↔ `npub`) | `30818` | **Reference-only** (not in `SUPPORTED_SPECS`; resolves via `/{naddr}`) | [`docs/specs/nkbip/nkbip_05.md`](../specs/nkbip/nkbip_05.md) | `naddr1qvzqqqrcvgpzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqyg8wumn8ghj7mn0wd68ytnhd9hx2qfrwaehxw309akk2unrw4e8jttjv4kxz7fwd9khwctvvshx2af0wfjkccteqqyxu6mzd9cz6vp48ngxle` |
| **06** | Nostr MIME Types | `m` (standard MIME) + `M` (`category/use-case/replaceability`) tags | `30818` | **Supported** (`nkbip06.rs`, markup format auto-detection, `/nips/nkbip-06`) | `assets/docs/nips/nkbip_06.md` | `naddr1qvzqqqrcvgpzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqydhwumn8ghj7argv43kjarpv3jkctnwdaehgu339e3k7mgprfmhxue69uhhg6r9vehhyetnwshxummnw3erztnrdaksqzrwdd3xjupdxqmq2kcylr` |
| **07** | Hierarchical Blossom Piece Indexes | `32176` (ordered SHA-256 `b` piece tags + nested `32176` `a` sub-indexes) | `30817` | **Reference-only** (not in `SUPPORTED_SPECS`; resolves via `/{naddr}`) | [`docs/specs/nkbip/nkbip_07.md`](../specs/nkbip/nkbip_07.md) | `naddr1qvzqqqrcvypzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqydhwumn8ghj7argv43kjarpv3jkctnwdaehgu339e3k7mgprfmhxue69uhhg6r9vehhyetnwshxummnw3erztnrdaksqzrwdd3xjupdxqmstmnqxl` |
| **08** | Book Wikilinks | `book::[collection:]title [chapter][:section-range] [ \| version]` macro | `30818` | **Supported** (`nkbip08.rs`, `/publications/search`, `/nips/nkbip-08`) | `assets/docs/nips/nkbip_08.md` | `naddr1qvzqqqrcvgpzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqyg8wumn8ghj7mn0wd68ytnhd9hx2qqgde4ky6ts95crsqvteze` |

### Key Protocol Invariants Enforced in `nostr.blue`
1. **NKBIP-01 (`30040`/`30041`)**: Index `a` tags carry 4 elements (`["a", "<kind>:<pubkey>:<d>", "<relay>", "<event_id>"]`) using `Tag::custom("a", ...)` so readers can honor version pinning (`auto-update: no | ask | yes`). Publication trees allow nested `30040` sub-indexes and mixed leaf kinds (`30041`, `30818`, `30817`, `30023`) guarded by `MAX_TREE_DEPTH = 8` and cycle detection.
2. **NKBIP-02 (`1987`)**: Vectors may arrive as raw CSV floats or bracketed `[...]` JSON arrays; cosine similarity comparisons strictly compare embeddings sharing the exact same `(model, dimensions)` tuple. Filter multi-character `model` tags client-side (relays only index single-letter tags).
3. **NKBIP-03 (`30`–`33`)**: Kinds `30`, `31`, `32`, and `33` are **regular events**, never addressable. Always emit/address them via `nevent1…` (with relay hints) — never fabricate a `d` tag or `naddr1…`.
4. **NKBIP-04 (`30045`)**: Only `kind 30045` exists in the current spec (no `30042`–`30044` drives/tracebacks/symlinks). Private members live in NIP-44 ciphertext inside `.content` (NIP-51 style) and MUST be preserved verbatim on update if un-decryptable. Self-references are forbidden.
5. **NKBIP-06 (`m`/`M`)**: Determine replaceability using `Kind::from(k).is_replaceable() || Kind::from(k).is_addressable()` so kinds `0`/`3` and `30`–`33` classify accurately.

---

## 3. Reproducible Relay Discovery Recipes

When refreshing snapshots from Nostr relays:

1. **Primary maintainer query**: `{"authors":["fd208ee8c8f283780a9552896e4823cc9dc6bfd442063889577106940fd927c1"],"kinds":[30817,30818],"limit":500}` against `wss://thecitadel.nostr1.com` and `wss://theforest.nostr1.com` (always filter by `kinds` to avoid hitting relay limits on reactions/notes).
2. **Cross-author `d`-tag query**: `{"#d":["nkbip-01","nkbip-02","nkbip-03","nkbip-04","nkbip-05","nkbip-06","nkbip-07","nkbip-08"],"kinds":[30817,30818]}` against `wss://nostr.wine` and `wss://mercury-relay.imwald.eu/relay` (required for `nkbip-05` and `nkbip-08`).
3. **NIP-50 search**: `{"search":"NKBIP","kinds":[30817,30818]}` on `wss://nostr.wine` to detect any future `nkbip-09+` proposals.

---

## 4. Future Implementation Blueprints (Reference-Only Specs)

`NKBIP-05` and `NKBIP-07` are intentionally kept out of `SUPPORTED_SPECS` until prioritized. Their verbatim texts are archived under [`docs/specs/nkbip/`](../specs/nkbip/), and the ready-to-build technical plans follow below.

### Blueprint A: NKBIP-05 — JSON Web Token ↔ `npub` Binding (`kind 13004`)
- **Verbatim archive**: [`docs/specs/nkbip/nkbip_05.md`](../specs/nkbip/nkbip_05.md)
- **Spec shape**: Replaceable event (`kind 13004`, empty `content`), signed by the user's Nostr key, carrying `["J", "<JWT pubkey>", "<hex nostr pubkey>"]` where element 2 MUST match `event.pubkey` (modeled on NIP-98 / HTTP auth).
- **Product value**: Eliminates repeated NIP-98 (`kind 27235`) signer prompts (critical for NIP-46 remote bunkers and Android signers) during burst HTTP requests to compatible Blossom servers, private APIs, or relay admin endpoints. Sign one `kind 13004` binding an ephemeral local session keypair, then mint fast short-lived bearer JWTs locally.
- **Proposed modules**:
  1. `crates/protocol/src/nkbips/nkbip05.rs` — Pure-Rust `JwtBindingEvent` parser/builder/verifier (`kind == 13004`, `event.verify()`, `J[2] == event.pubkey.to_hex()`, empty content, optional NIP-40 `expiration`, `m`/`M` NKBIP-06 tags).
  2. `src/utils/nips/nkbip05_auth.rs` — Ephemeral session keypair manager using `platform::secure_storage` + `zeroize` (never plaintext `localStorage`), enforcing the HTTPS-only `parse_https_auth_url` guard from `src/utils/nips/nip98.rs`, and revoking/clearing on logout in `src/stores/account_reset.rs`.
- **Multi-device caveat**: Because `kind 13004` is **replaceable** (not addressable with a per-device `d` tag), publishing from Device B overwrites Device A's binding on shared relays. Either publish targeted strictly to the service's relay or track upstream adoption of an addressable per-session revision before enabling broadly.

### Blueprint B: NKBIP-07 — Hierarchical Blossom Piece Indexes (`kind 32176`)
- **Verbatim archive**: [`docs/specs/nkbip/nkbip_07.md`](../specs/nkbip/nkbip_07.md)
- **Spec shape**: Addressable event (`kind 32176`) reusing NKBIP-01's nested `30040` tree model for binary payloads: ordered SHA-256 piece hashes in single-letter `["b", "<sha256>", ...]` tags (≤ 1000 `a`/`b` tags per event) + nested `32176` sub-indexes via `a` tags, fetched from Blossom servers (`BUD-01`). Single-letter `b` tags enable relay `#b` reverse lookups (*"which indexes contain this blob?"*).
- **Product value**:
  - Bypasses per-blob Blossom server size limits for HD videos, podcasts, NIP-82 software release assets, and large encrypted archives.
  - Plugs directly into `nostr.blue`'s existing Blossom multi-server failover and SHA-256 verification stack (`src/stores/media/blossom_store.rs`, `blossom_uri.rs`, `active_media.rs`).
  - Enables **safe blob deletion** in `/blossom`: run a `#b` filter query for `kind 32176` before deleting a blob to warn users if removing a piece would break an indexed archive.
- **Proposed modules**:
  1. `crates/protocol/src/nkbips/nkbip07.rs` — Pure-Rust `BlossomPieceIndex` parser/builder/tree-walker enforcing ≤ 1000 `a`/`b` tags per event, `MAX_TREE_DEPTH = 8` + cycle guard (matching NKBIP-01 / NKBIP-04), plus `filter_indexes_containing_blob(sha256)` (`#b` query).
  2. `src/stores/media/blossom_piece_index.rs` — Chunked uploader (4–16 MiB pieces via `upload_raw_blob_with_signer`, auto-nesting above 1000 pieces, honoring BUD-07/NUT-24 paid uploads) and bounded-concurrency verified piece downloader (OPFS/`Blob` on Web WASM; streaming file I/O on Desktop/Android).
  3. `AddressViewer` support (`32176` → `BlossomIndexViewer` card showing filename, total size, piece count, Blossom availability probe, and 1-click verified download).
