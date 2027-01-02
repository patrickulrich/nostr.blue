<!-- NBIP-03: Unified Encrypted Client Preferences (NIP-78 Schema); canonical source in nostr.blue (2026-12-21). -->
# NBIP-03: Unified Encrypted Client Preferences (NIP-78 Schema)

`NBIP` `addressable` `extends: NIP-78`

**Nostr Blue Improvement Possibility 03** defines a versioned, [NIP-44](44.md) self-encrypted envelope pattern over [NIP-78](78.md) (`kind 30078`) application-specific data so multi-platform clients can synchronize settings, layout, reader preferences, and feature state reliably across Web, Desktop, and Mobile without hitting relay rate limits or clobbering variant-specific fields.

## Canonical `d` Tags

| `d` Tag | Encryption Key | Purpose |
|---|---|---|
| `nostr.blue/prefs` | Main Nostr signer (async NIP-44 to self) | Unified client settings, navigation layout, Fast Pass, `+` create launcher, quick reactions, article/publication reader preferences, notification cursor, terms versions, and optional vertical configs. |
| `nostr.blue/p2p` | Dedicated P2P identity key (sync NIP-44 to self) | P2P settings, daemon config, creation ledger, and bounded recent trade list (`MAX_RECENT_TRADES = 50`). |
| `nostr.blue/p2p/trades-archive` | Dedicated P2P identity key (sync NIP-44 to self) | Spillover archive for older trades referenced via `archive_cursor` (`"<created_at>:<event_id>"`) so the active `nostr.blue/p2p` event stays well under common 64–256 KB relay limits. |

## Wire Format (`kind 30078`)

```json
{
  "kind": 30078,
  "pubkey": "<user-pubkey>",
  "created_at": 1735000000,
  "tags": [
    ["d", "nostr.blue/prefs"],
    ["alt", "Encrypted nostr.blue user preferences"]
  ],
  "content": "<nip44-v2-ciphertext-encrypted-to-self>"
}
```

### Decrypted Payload Schema (`nostr.blue/prefs`)

```json
{
  "version": 1,
  "settings": {
    "theme": "system",
    "article_reader": {
      "font_family": "serif",
      "font_size": "md",
      "line_width": "standard",
      "surface": "default",
      "publication_reading_flow": "chapters"
    }
  },
  "sidebar": { "schema_version": 2, "items": [] },
  "fast_pass": { "slots": [] },
  "create_menu": { "primary": [], "context_keystone": true },
  "reactions": [],
  "notifications_checked_at": 1735000000
}
```

## Core Design Invariants

1. **Forward Compatibility (`#[serde(default)]`):** Every field in the decrypted JSON payload carries a serde default so older clients and newer clients interoperate cleanly without losing unrecognized state.
2. **Variant & Lean-Build Carry-Forward Preservation:** Builds that compile out optional verticals (such as Google Play Store builds without Cashu/Mostro, or lean builds without AI/Weather/Code Hosting) retain unrecognized or compiled-out JSON fields (`serde_json::Value`) and disabled sidebar slots in memory and write them back verbatim on save. Saving preferences from a lean build **MUST NOT** erase settings authored on a full build.
3. **Secret Sanitization for Local Storage:** Sensitive recovery material (such as unified BIP-39 recovery phrases or archived P2PK/seed recovery keys) is encrypted inside the NIP-44 relay envelope and **MUST** be stripped before writing plaintext fallback snapshots to local device caches (`sanitized_for_local_cache()`).
4. **Monotonic Merges & Coalesced Save Queue:** Cursors such as `notifications_checked_at` merge monotonically (`max(remote, local)`), P2P trade statuses enforce monotonic state-machine transitions, and rapid UI preference changes coalesce through an asynchronous debounced save queue before signing and publishing.
5. **Legacy Dual-Read Migration:** When `nostr.blue/prefs` does not yet exist on relays for an account, clients read legacy per-feature `kind 30078` d-tags once, assemble the unified envelope, and persist future updates solely to the canonical `nostr.blue/prefs` coordinate.
