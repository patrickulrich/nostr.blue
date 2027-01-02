<!-- Community Spec: Structured Entity Star Ratings (kind 34259); local archive for nostr.blue (2026-12-22). -->
# Community Spec: Structured Entity Star Ratings (`kind 34259`)

`community` `addressable`

Kind `34259` provides an interoperable, replaceable 1–5 star rating event for any Nostr addressable resource, event, or external identifier (recipes, places, marketplace products, books, or general targets), cleanly separated by namespace (`mark`).

## Event Structure (`kind 34259`)

Each user publishes at most one addressable rating per target using a deterministic `d` tag so updating a rating cleanly replaces the previous score on relays.

### Tags

| Tag | Required | Format | Description |
|---|---|---|---|
| `d` | Yes | `["d", "<mark>:<target>"]` | Deterministic composite key preventing duplicate ratings from the same author for the same target. |
| `mark` | Yes | `["mark", "recipes" \| "places" \| "products" \| "books" \| "general"]` | Domain namespace used for scoped queries and UI rendering. |
| `rating` | Yes | `["rating", "<0.2..1.0>" \| "<1..5>"]` | Normalized rating score (`0.2` = 1★ through `1.0` = 5★; integer `1`–`5` accepted leniently on read and normalized by dividing by 5). |
| `a` | Conditional | `["a", "<kind>:<pubkey>:<d-tag>", "<relay>"]` | Present when rating a Nostr addressable event (e.g., a `30023` recipe, `37515` place, or `30402` product). |
| `e` | Conditional | `["e", "<event-id-hex>", "<relay>"]` | Present when rating a regular event ID or pinning a specific revision. |
| `i` | Conditional | `["i", "<external-id>"]` | Present when rating a [NIP-73](73.md) external entity such as `osm:node:123` or `isbn:...`. |
| `p` | No | `["p", "<target-author-pubkey>"]` | Author of the rated resource for notifications and attribution. |
| `k` | No | `["k", "<target-kind>"]` | Kind number of the rated event (e.g., `"30023"`, `"37515"`). |
| `alt` | No | `["alt", "<human-summary>"]` | [NIP-31](31.md) fallback summary (e.g., `"Rated 5/5 stars"`). |

### Content

Optional plain-text written review accompanying the star score. Empty `content` is valid for quick star-only ratings.

## Aggregation & Trust Filtering

- Clients deduplicate ratings per `(author_pubkey, d-tag)` keeping the newest `created_at`.
- Summary widgets display mean star rating (1.0–5.0), total reviewer count, and optional Web-of-Trust filtering so users can prioritize reviews from people they follow or trust.
