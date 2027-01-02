<!-- NBIP-01: Pinboards (kinds 30067, 39067); canonical source in nostr.blue (2026-12-21). Live kind 30817 event naddr in registry.rs `event`. -->
# NBIP-01: Pinboards

`NBIP` `addressable`

**Nostr Blue Improvement Possibility 01** defines a decoupled two-event architecture for visual pinboards and curated collections on Nostr:

- **Kind `30067` — Pinboard Set** (addressable): board metadata only, without embedding pins inside the board event.
- **Kind `39067` — Pin** (addressable): an individual content reference pointing to one or more boards.

Separating board metadata from individual pins prevents large boards from hitting relay event-size limits, enables collaborative pinning without overwriting the board owner's event, and lets a single pin belong to multiple boards simultaneously.

> **Live Nostr Spec:** NBIP-01 is also published natively on Nostr as a `kind 30817` ("NIPs on Nostr") addressable event (`d="pinboards"`).

## Kind `30067`: Pinboard Set

An addressable event (`30000–39999`) containing only the board's metadata. `content` is empty (`""`).

### Tags

| Tag | Required | Repeatable | Format | Description |
|---|---|---|---|---|
| `d` | Yes | No | `["d", "<slug>"]` | Unique board identifier (slugified title or random ID). |
| `title` | Yes | No | `["title", "<name>"]` | Human-readable board title. |
| `description` | No | No | `["description", "<text>"]` | Optional board description. |
| `image` | No | No | `["image", "<url>"]` | Cover image URL. |
| `t` | No | Yes | `["t", "<topic>"]` | Topic hashtags (e.g., `cookbook`, `trip-board`, `moodboard`, `design`, `nostr`). |
| `collaborative` | No | No | `["collaborative"]` | Presence flag allowing pins from any pubkey to appear on the board. When omitted, clients show only the board owner's pins. |
| `k` | No | Yes | `["k", "<kind-number>"]` | Optional primary content-kind affinity hint (e.g., `30023` for Cookbooks, `37515` for Trip Boards, `20` for Moodboards). Does not restrict what kinds may be pinned. |
| `a` | No | Yes | `["a", "<kind>:<hex-pubkey>:<d>", "<relay-hint>", "<marker>"]` | Optional companion board attachment — e.g., marker `"soundtrack"` pointing to a `34139` Music Playlist or `31237` Radio Station, or marker `"event"` pointing to a `31922`/`31923` Calendar Event. |

### Example Pinboard (`kind 30067`)

```json
{
  "kind": 30067,
  "pubkey": "<owner-pubkey>",
  "created_at": 1735000000,
  "tags": [
    ["d", "favorite-recipes"],
    ["title", "Favorite Recipes"],
    ["description", "Weeknight dinners and sourdough formulas"],
    ["image", "https://blossom.example.com/cover.jpg"],
    ["t", "cookbook"],
    ["t", "recipes"],
    ["collaborative"]
  ],
  "content": ""
}
```

## Kind `39067`: Pin

An addressable event referencing a piece of content — a Nostr event (`e`), an addressable coordinate (`a`), or an external [NIP-73](73.md) identifier (`i` + `k`) — and linking it to one or more `kind 30067` pinboards via `A` tags.

### Deterministic `d` Tag

To guarantee at most one pin event per `(author, referenced content)`, the `d` tag **MUST** be the first tag and derived directly from the pinned target:

- **Event pin (`e`):** `<event-id>`
- **Coordinate pin (`a`):** `<kind>:<pubkey>:<d-tag>`
- **External pin (`i`):** `<nip73-external-content-id>`

### Tags

| Tag | Required | Repeatable | Format | Description |
|---|---|---|---|---|
| `d` | Yes | No | `["d", "<target-id>"]` | Derived target identifier (first tag). |
| `A` | No | Yes | `["A", "30067:<owner>:<board-d>", "<relay-hint>"]` | Target pinboard coordinate(s). A pin with zero `A` tags acts as an unboarded saved pin. |
| `e` / `a` / `i`+`k` | Yes (one) | No | Standard [NIP-01](01.md) or [NIP-73](73.md) ref | The pinned content target (regular event, addressable event, or external URL/ISBN/geohash). |
| `title` | No | No | `["title", "<title>"]` | Optional display title override. |
| `image` | No | No | `["image", "<url>"]` | Optional thumbnail image URL. |
| `t` | No | Yes | `["t", "<tag>"]` | Optional user tags (including section conventions such as `day-1`, `day-2`, `food`, `stays`, `sights`). |
| `g` | No | No | `["g", "<geohash>"]` | Optional geohash (precision 4–8) so geographic pins plot on a map immediately without N+1 lookups. |
| `location` | No | No | `["location", "<lat>", "<lon>"]` | Optional WGS-84 decimal coordinate hint paired with place or trip pins. |

The `content` field holds optional user notes or commentary ("tasting notes") about the pinned item.

### Canonical `a` Tags, Per-Board Unpin & Nested Boards

- **Canonical `a` Coordinates:** When pinning an addressable event, the `a` tag **MUST** use canonical `<kind>:<lowercase-64-hex-pubkey>:<d-tag>` format (never a bech32 `naddr1…` string), matching the first `d` tag verbatim.
- **Pin Inbox (Unboarded Pins):** A `kind 39067` pin with zero `A` tags acts as an unboarded quick-save held in the author's Pin Inbox until assigned to boards.
- **Multi-Board Merging & Per-Board Unpin:**
  - **Quick-add / selector flows (additive):** Clients **MUST** check local storage plus a bounded relay fetch for the author's existing `kind 39067` event matching `d`, and union existing `30067:*` board references with newly selected boards before republishing, failing closed on fetch error.
  - **Per-board unpin:** Removing a pin from a single board republishes `kind 39067` with only that board's `A` tag removed (preserving the pin on remaining boards or in Pin Inbox).
  - **Global deletion:** Explicitly deleting a pin everywhere uses NIP-09 (`kind 5`) with `a`, `e`, and `k` (`39067`) tags.
- **Nested Boards ("Boards of Boards"):** A pin referencing `a = 30067:<owner>:<child-d>` embeds a child board inside a parent board. Clients **MUST** guard against cyclic references (max preview recursion depth = 1).

## Ecosystem Usage

- **Pinboards (`/pinboards`)**: Visual curation of notes, articles, images, videos, links, code repositories, music, podcasts, places, products, books, and nested pinboards, including collaborative open boards, playable mixtape boards, wishlists, and quiet visual moodboards.
- **Recipe Cookbooks (`/recipes`)**: Cookbooks are `kind 30067` pinboards (`t="cookbook"`, `k="30023"`) holding `kind 39067` pins referencing `kind 30023` recipes.
- **Trip Planning Boards (`/places`)**: Trip Boards are `kind 30067` pinboards (`t="trip-board"`, `k="37515"`) holding geo-tagged `kind 39067` pins for Nostr Places, OSM/BTCMap POIs, events, and travel notes plotted directly on an interactive map.
