<!-- NKBIP-05 (Archival Reference — Not in SUPPORTED_SPECS): event 7ef1d6ab694a87afd205eec90c1a01ea51109c6687dbfca2cb6c3b36c2d201de (kind 30818, d=nkbip-05); archived 2026-12-21 from Silberengel's NKBIP series. -->
# NKBIP-05: JSON Web Token (Archival Reference)

> **Status in `nostr.blue`:** Reference-only / **not currently implemented** (intentionally excluded from `SUPPORTED_SPECS` on `/nips`). Archived locally because this spec lives on only two relays (`wss://nostr.wine`, `wss://mercury-relay.imwald.eu/relay`).

## Canonical Nostr Reference

- **Author:** Silberengel (`npub1l5sga6xg72phsz5422ykujprejwud075ggrr3z2hwyrfgr7eylqstegx9z` / `fd208ee8c8f283780a9552896e4823cc9dc6bfd442063889577106940fd927c1`)
- **Kind:** `30818` (NIP-54 Wiki)
- **Identifier (`d`):** `nkbip-05`
- **Event ID:** `7ef1d6ab694a87afd205eec90c1a01ea51109c6687dbfca2cb6c3b36c2d201de`
- **Verified `naddr`:** `naddr1qvzqqqrcvgpzplfq3m5v3u5r0q9f255fdeyz8nyac6lagssx8zy4wugxjs8ajf7pqyg8wumn8ghj7mn0wd68ytnhd9hx2qfrwaehxw309akk2unrw4e8jttjv4kxz7fwd9khwctvvshx2af0wfjkccteqqyxu6mzd9cz6vp48ngxle`
- **Observed Relays:** `wss://nostr.wine`, `wss://mercury-relay.imwald.eu/relay`
- **Web Mirror:** `https://wikistr.imwald.eu/nkbip-05`

## Specification Summary

NKBIP-05 (based on NIP-98 HTTP Auth) binds a JSON Web Token (JWT) signing public key to a Nostr user's `npub` via a replaceable Nostr event.

- **Event Kind:** `13004` (earlier drafts used `30050`).
- **`content`:** Empty (`""`).
- **Required Tag:** `["J", "<jwt-pubkey>", "<hex-nostr-pubkey>"]`
  - Signed by the Nostr user's key; `<hex-nostr-pubkey>` **MUST** match the event's `pubkey` field.
- **Usage:** Services issuing or verifying bearer JWTs (such as `realy` `httpauth` backends) can verify that a JWT signed by `<jwt-pubkey>` was explicitly delegated by the Nostr identity `<hex-nostr-pubkey>` without requiring per-request NIP-98 event signing.

### Example Event (`kind 13004`)

```json
{
  "kind": 13004,
  "pubkey": "<hex-nostr-pubkey>",
  "created_at": 1742083200,
  "tags": [
    ["J", "<jwt-signing-pubkey>", "<hex-nostr-pubkey>"]
  ],
  "content": ""
}
```

## Future Integration Blueprint for `nostr.blue`

If a future `nostr.blue` feature requires bearer-JWT session delegation (for example, authenticating against an HTTP backend, relay proxy, or media/search service using `realy`-style `httpauth` instead of per-request NIP-98 headers):

1. **Protocol parser/builder (`crates/protocol/src/nkbips/nkbip05.rs`):** Add `KIND_JWT_BINDING: u16 = 13004`, parser validating that `J[1]` matches `event.pubkey.to_hex()`, and builder taking `(jwt_pubkey, nostr_pubkey)` + NIP-31 `alt`.
2. **Client flow:** Generate a short-lived ephemeral Ed25519/secp256k1 JWT keypair in memory, publish `kind 13004` via `publish_queue::enqueue_builder`, and rotate/delete (`kind 5`) on logout (`src/stores/account_reset.rs`).
3. **Security guardrails:** Never persist long-lived unencrypted JWT signing keys in `localStorage`; bind `exp` claims tightly and pair with NIP-40 `expiration` on the `13004` event.
4. **Promotion to `/nips`:** Once implemented, fetch the latest live event text into `assets/docs/nips/nkbip_05.md` and promote NKBIP-05 from `NKBIP_CATALOG` into `SUPPORTED_SPECS`.
