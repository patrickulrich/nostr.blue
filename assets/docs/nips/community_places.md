<!-- Community Spec: GeoJSON Places, Place Reviews & Check-Ins (kinds 37515, 38381, 31555); local archive for nostr.blue (2026-12-22). -->
# Community Spec: GeoJSON Places & Reviews (`kinds 37515`, `38381`, `31555`)

`community` `addressable` `extends: NIP-52, NIP-73`

This specification defines decentralized physical locations, business listings, structured reviews, and check-ins on Nostr, interoperable with OpenStreetMap (OSM) identifiers and BTCMap circular-economy merchant registries.

## 1. GeoJSON Place (`kind 37515`)

An addressable event whose `content` is a GeoJSON `Point`, `Feature`, or `FeatureCollection` containing `[longitude, latitude]` coordinates.

### Core Tags

| Tag | Required | Format | Description |
|---|---|---|---|
| `d` | Yes | `["d", "<slug>"]` | Unique place identifier for the author. |
| `name` | Yes | `["name", "<place-name>"]` | Human-readable business or landmark name. |
| `g` | Yes | `["g", "<geohash>"]` | Hierarchical geohash tags (precision 1–8) enabling bounding-box relay queries. |
| `amenity` / `shop` / `tourism` / `leisure` | No | `["amenity", "cafe"]` | OpenStreetMap-aligned category tag. |
| `cuisine` | No | `["cuisine", "<cuisine>"]` | Food or drink specialty. |
| `opening_hours` | No | `["opening_hours", "Mo-Fr 08:00-18:00"]` | OSM `opening_hours` rule string (evaluated in `timezone`). |
| `timezone` | No | `["timezone", "America/New_York"]` | IANA timezone identifier for local open/closed evaluation. |
| `addr:street`, `addr:city`, `addr:state`, `addr:postcode`, `addr:country` | No | `["addr:city", "Austin"]` | Structured postal address fields. |
| `phone`, `website`, `logo_url`, `wheelchair`, `lud16` | No | `["website", "https://..."]` | Contact, accessibility, and Lightning address metadata. |
| `i` | No | `["i", "osm:node:<id>"]` | [NIP-73](73.md) canonical OpenStreetMap linkage (also reads legacy `["r", "osm:...", "osm_ref"]`). |
| `imeta` | No | `["imeta", "url https://...", ...]` | [NIP-92](92.md) photo attachments. |

### Sovereign Business Self-Claiming Extensions

Merchants publishing their own signed `kind 37515` Place event may attach:

- **`["a", "30405:<merchant-pubkey>:<collection-d>", "<relay>", "storefront"]`**: Links the physical place directly to a [NIP-99](99.md) / Open Markets storefront collection.
- **`["payment", "lightning" | "onchain" | "nfc" | "cashu"]`**: Repeatable accepted payment capability tags.

## 2. Place Reviews (`kind 38381` / `kind 31555`)

- Addressable reviews targeting either a signed place coordinate (`["a", "37515:<pubkey>:<d>"]`) or a canonical OSM identifier (`["d", "osm:node:<id>"]`, `["i", "osm:node:<id>"]`).
- Carries `["rating", "<0.0..1.0>"]` (with lenient `1..5` normalization) plus optional aspect sub-ratings (e.g., `["rating", "0.9", "service"]`) and `imeta` photos.
- Works alongside [Entity Star Ratings](community_entity_ratings.md) (`kind 34259`, `mark="places"`).

## 3. Public Place Check-Ins (`kind 1`) & Trip Planning

- Public check-ins publish standard `kind 1` notes with hierarchical `g` geohash tags, `["t", "checkin"]`, optional `["t", "spent-sats"]` + `["t", "bitcoin"]` for circular-economy merchant verification, and either an `a` tag (`37515:...`) or `i` tag (`osm:...`).
- Collaborative itineraries and trip planning use [NBIP-01](nbip_01.md) Pinboards (`kind 30067` / `kind 39067`) tagged `#trip-board` / `#travel`, paired with optional private encrypted Trip Scratchpads and Travel Passports defined in [NBIP-04](nbip_04.md).
