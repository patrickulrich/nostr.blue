<!-- NKBIP-07 (Archival Reference — Not in SUPPORTED_SPECS): event 35d64b9dd439ebddd2a42ad80fde1602a8cbf51f00746f1f0ff87468a7339056 (kind 30817, d=nkbip-07); archived 2026-12-21 from Silberengel's NKBIP series. -->
# NKBIP-07: Hierarchical Blossom Piece Indexes (Archival Reference)

> **Status in `nostr.blue`:** Reference-only / **not currently implemented** (intentionally excluded from `SUPPORTED_SPECS` on `/nips`). Archived locally for long-term preservation alongside the rest of the NKBIP series.

## Canonical Nostr Reference

- **Author:** Silberengel (`npub1l5sga6xg72phsz5422ykujprejwud075ggrr3z2hwyrfgr7eylqstegx9z` / `fd208ee8c8f283780a9552896e4823cc9dc6bfd442063889577106940fd927c1`)
- **Kind:** `30817` (NIPs on Nostr)
- **Identifier (`d`):** `nkbip-07`
- **Event ID:** `35d64b9dd439ebddd2a42ad80fde1602a8cbf51f00746f1f0ff87468a7339056`
- **Verified `naddr`:** `naddr1qvzqqqrcvypzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqydhwumn8ghj7argv43kjarpv3jkctnwdaehgu339e3k7mgprfmhxue69uhhg6r9vehhyetnwshxummnw3erztnrdaksqzrwdd3xjupdxqmstmnqxl`
- **Primary Relays:** `wss://thecitadel.nostr1.com`, `wss://theforest.nostr1.com`
- **Web Mirror:** `https://nostrhub.io/naddr1qvzqqqrcvypzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqydhwumn8ghj7argv43kjarpv3jkctnwdaehgu339e3k7mgprfmhxue69uhhg6r9vehhyetnwshxummnw3erztnrdaksqzrwdd3xjupdxqmstmnqxl`

## Specification Summary

NKBIP-07 reuses NKBIP-01's hierarchical index topology (`kind 30040`) for large binary payloads stored across Blossom servers (BUD-01 / BUD-02).

- **Event Kind:** `32176` (addressable).
- **Empty Content:** `content` is empty (`""`); structure lives entirely in ordered tags.
- **Ordered Pieces (`b` tags):** Each piece is referenced by its lowercase hex SHA-256 hash in a single-letter `b` tag: `["b", "<sha256-hex>", "<optional-blossom-server-hint>"]`.
  - Using single-letter `b` enables relay-side `#b` reverse lookups (*"which piece indexes contain this Blossom blob?"*).
- **Nested Sub-Indexes (`a` tags):** Large files split into nested `kind 32176` sub-indexes via `["a", "32176:<pubkey>:<sub-d-tag>", "<relay-hint>", "<optional-event-id>"]`.
- **Size Limit:** At most `1000` combined `a` / `b` child tags per `kind 32176` event; deeper trees fan out recursively.
- **Metadata Tags:** `d` (unique slug), `title`, `m` (standard MIME type of the reassembled file), `x` (SHA-256 of the complete reassembled file), `size` (total byte length), and optional Blossom `server` hints.

### Example Event (`kind 32176`)

```json
{
  "kind": 32176,
  "pubkey": "<uploader-pubkey>",
  "created_at": 1755475200,
  "tags": [
    ["d", "archive-2026-tar-zst"],
    ["title", "Archive 2026 (.tar.zst)"],
    ["m", "application/zstd"],
    ["x", "<full-file-sha256>"],
    ["size", "524288000"],
    ["b", "<piece-0-sha256>", "https://blossom.example.com"],
    ["b", "<piece-1-sha256>", "https://blossom.example.com"]
  ],
  "content": ""
}
```

## Future Integration Blueprint for `nostr.blue`

NKBIP-07 is a strong fit for large media, long video uploads, or release artifacts (`NIP-82` `kind 3063`) that exceed single-blob Blossom upload limits:

1. **Protocol module (`crates/protocol/src/nkbips/nkbip07.rs`):** Pure-Rust parser/builder for `kind 32176` enforcing the `<= 1000` `a`/`b` tag bound, tree cycle/depth guard, and SHA-256 hex validation.
2. **Multi-source Blossom downloader (`src/services/blossom_piece_download.rs`):** Resolve `32176` tree recursively (reusing `publication_store`'s cycle-guarded tree walker), fetch pieces concurrently across the author's BUD-03 server list (`kind 10063`) + per-tag hints via `platform::http::http_client()`, verify each piece's SHA-256 on receipt, and verify the reassembled `x` SHA-256 before streaming/saving via `platform::download`.
3. **Chunked uploader (`src/stores/media/blossom_store.rs`):** Split payloads above the target server's BUD-06 max size into fixed-size pieces (e.g., 4–8 MiB), upload pieces in parallel via BUD-02, mirror across user servers via BUD-04, and publish the `kind 32176` root/sub-index events via `publish_queue::enqueue_builder`.
4. **Promotion to `/nips`:** Once implemented, fetch the latest live event text into `assets/docs/nips/nkbip_07.md` and promote NKBIP-07 from `NKBIP_CATALOG` into `SUPPORTED_SPECS`.
