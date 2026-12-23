<!-- NBIP-04: Stealth Private Lists, Encrypted Companion Blobs & Private Outbox Routing (kinds 10013, 30078, 30029, 10026); canonical source in nostr.blue (2026-12-22). -->
# NBIP-04: Stealth Private Lists, Encrypted Companion Blobs & Private Outbox

`NBIP` `addressable` `extends: NIP-51, NIP-78`

**Nostr Blue Improvement Possibility 04** specifies privacy-hardened conventions for private Nostr lists, per-feature encrypted companion documents, Private Outbox relay routing, and subscribable community mute sets.

## 1. Private Outbox Relay Routing (`kind 10013`)

Standard [NIP-51](51.md) private lists store encrypted entries inside `content`, while leaving event `kind`, `d` tag, and public metadata visible on every public outbox relay in a user's [NIP-65](65.md) list.

To minimize metadata leakage:

- Users optionally publish a **Private Outbox Relay List** (`kind 10013`) containing relay URLs (self-encrypted or dedicated private relays) designated for private storage events.
- When `kind 10013` relays are configured, `nostr.blue` routes all stealth lists, encrypted companion blobs, and private NIP-51 writes **strictly** to those relays instead of public broadcast relays.
- Every client write acquires a per-list mutation lock, performs a write-through local cache update, and records a fail-closed encrypted backup snapshot before mutating remote state.

## 2. Stealth Private Lists (`kind 30078`)

Unlike standard NIP-51 lists whose `kind` and `d` tag reveal that a user maintains a specific mute list, bookmark set, or follow list, **NBIP-04 Stealth Lists** hide both list type and list title inside [NIP-44](44.md) self-encrypted `kind 30078` payloads under opaque identifiers:

| Tag | Format | Description |
|---|---|---|
| `d` | `["d", "nostr.blue/stealth-list/<opaque-id>"]` | Opaque random or hashed identifier; leaks neither list category nor title. |
| `alt` | `["alt", "Encrypted application data"]` | Generic [NIP-31](31.md) alt text avoiding sensitive category disclosure. |

### Decrypted JSON Payload (`schemaVersion: 1`)

```json
{
  "schemaVersion": 1,
  "id": "<opaque-id>",
  "title": "Quiet Research Follows",
  "category": "people | bookmarks | notes | topics | custom",
  "items": [
    { "kind": "p", "value": "<pubkey-hex>", "relay": "wss://...", "petname": "Alice" }
  ],
  "updatedAt": 1734840000
}
```

- Unknown fields are preserved losslessly via `extra` map round-tripping.
- Clients encountering `schemaVersion > 1` open the document in **read-only protection mode** so older clients never overwrite newer schemas.

## 3. Encrypted Companion Blobs (`kind 30078`)

Feature-specific private companion state uses the same versioned [NIP-44](44.md) self-encrypted envelope (`schemaVersion: 1`), Private Outbox routing (`kind 10013`), and local per-account offline mirror:

| `d` Tag | Feature | Contents |
|---|---|---|
| `nostr.blue/trip-pad/<sha256-prefix>` | Places Trip Boards | Private packing checklist, visited pin checkoffs, and trip budget notes (hashed board coordinate prevents leaking which Trip Board is referenced). |
| `nostr.blue/travel-passport` | Places Travel Passport | Private chronological check-in coordinates, cities explored, and Bitcoin circular-economy stamps. |
| `nostr.blue/recipe-keepers` | Recipes Keepers | Private saved recipe coordinate list (`30023:...`). |
| `nostr.blue/kitchen-grocery` | My Kitchen Grocery List | Private grocery items with checked state and source recipe coordinate. |
| `nostr.blue/kitchen-pantry` | My Kitchen Pantry | Private stocked pantry items powering offline *"Cook From My Pantry"* coverage scoring. |
| `nostr.blue/kitchen-mealplan` | My Kitchen Meal Plan | Private weekly meal plan slots (`Mon–Sun` × `Breakfast/Lunch/Dinner`). |

## 4. Subscribable Mute Sets (`kind 30029` & `kind 10026`)

- **Shared Mute Set (`kind 30029`)**: Addressable curated lists of muted pubkeys (`p`), hashtags (`t`), words (`word`), and event IDs (`e`) authored by trusted curators.
- **Mute Set Subscriptions (`kind 10026`)**: Replaceable user list referencing subscribed `30029:<pubkey>:<d-tag>` sets via `a` tags.
- `nostr.blue` compiles active word mutes from the user's NIP-51 mute list and all subscribed `30029` sets into a single linear-time pure-Rust Aho-Corasick automaton for instant client-side feed filtering.
