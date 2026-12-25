<!-- NBIP-02: Calendar Extensions — Availability, Booking & Encrypted Group Calendars (kinds 31926, 31927 + 31922-31925 extensions); canonical source in nostr.blue (2026-12-21). -->
# NBIP-02: Calendar Extensions (Availability, Booking & Encrypted Group Calendars)

`NBIP` `addressable` `extends: NIP-52`

**Nostr Blue Improvement Possibility 02** extends [NIP-52](52.md) (`kinds 31922–31925`) with:

1. **Availability Templates (`kind 31926`)** for publishing recurring bookable time windows.
2. **Availability Blocks (`kind 31927`)** for blocking off busy intervals.
3. **Structured Calendar Event Extensions** on `kinds 31922`, `31923`, `31924`, and `31925` (cancellation status, venues, RSVP limits, NIP-29 group scoping, linked Places/Live Streams/Zap Goals, and organizer update broadcasts).
4. **Encrypted Group Calendars** via [NIP-EE](EE.md) / Marmot MLS group channels.

All additions are backward-compatible with standard [NIP-52](52.md) clients: clients that do not recognize the extra tags continue to display core event titles, times, locations, and RSVPs cleanly.

## Kind `31926`: Availability Template

An addressable event describing recurring bookable office hours or appointment slots.

### Tags

| Tag | Required | Repeatable | Format | Description |
|---|---|---|---|---|
| `d` | Yes | No | `["d", "<slug>"]` | Unique template identifier. |
| `title` | Yes | No | `["title", "<name>"]` | Template title (e.g., `"30-min Coffee Chat"`). |
| `sch` | Yes | Yes | `["sch", "<day>", "<start-HH:MM>", "<end-HH:MM>"]` | Recurring weekly window (`MO`, `TU`, `WE`, `TH`, `FR`, `SA`, `SU`). |
| `duration` | Yes | No | `["duration", "<minutes>"]` | Slot length in minutes (e.g., `"30"`). |
| `interval` | No | No | `["interval", "<minutes>"]` | Step interval between selectable start times. |
| `buffer_before` | No | No | `["buffer_before", "<minutes>"]` | Padding required before a booked slot. |
| `buffer_after` | No | No | `["buffer_after", "<minutes>"]` | Padding required after a booked slot. |
| `tzid` | No | No | `["tzid", "<IANA-TZ>"]` | IANA timezone identifier (e.g., `"America/New_York"`). |
| `min_notice` | No | No | `["min_notice", "<minutes>"]` | Minimum advance booking notice. |
| `max_advance` | No | No | `["max_advance", "<days>"]` | Maximum booking horizon in days. |
| `amount` | No | No | `["amount", "<sats>"]` | Optional booking fee or zap amount in satoshis. |
| `location` | No | Yes | `["location", "<url-or-place>"]` | Meeting URL or physical location. |

### Booking Request Flow

Booking requests are sent privately to the host using [NIP-17](17.md) direct messages (referencing the `31926` coordinate and requested start/end slot), allowing the host to confirm by publishing a `kind 31923` calendar event or `kind 31927` busy block without exposing requester details publicly.

## Kind `31927`: Availability Block

An addressable event representing a busy or unavailable time window subtracted from open `kind 31926` availability slots.

| Tag | Required | Format | Description |
|---|---|---|---|
| `d` | Yes | `["d", "<id>"]` | Unique block identifier. |
| `start` | Yes | `["start", "<unix-seconds>"]` | Block start timestamp (UTC seconds). |
| `end` | Yes | `["end", "<unix-seconds>"]` | Block end timestamp (UTC seconds). |
| `title` | No | `["title", "<label>"]` | Optional display label (often omitted or `"Busy"` for privacy). |

## Extensions to NIP-52 Events (`kinds 31922`, `31923`, `31924`, `31925`)

### Event Lifecycle, Venues & Limits (`31922` / `31923`)

- **`["status", "active" | "cancelled"]`**: Explicit cancellation flag so cancelled events remain discoverable with a cancelled badge instead of vanishing silently.
- **`["venue_name", "<name>"]`**, **`["location_clarification", "<details>"]`**, **`["googleMapsUri", "<url>"]`**: Rich physical venue metadata alongside standard `location` and `g` (geohash) tags.
- **`["url", "<url>"]`** / **`["website", "<url>"]`**: External event webpage or registration link.
- **`["rsvp_limit", "<count>"]`**: Maximum capacity for accepted RSVPs.
- **`["h", "<group-id>", "<relay-url>"]`**: Scopes the calendar event to a [NIP-29](29.md) relay-based group.
- **Cross-protocol `a` / `goal` references**:
  - `["a", "37515:<pubkey>:<d-tag>"]` — links to a GeoJSON Place event.
  - `["a", "30311:<pubkey>:<d-tag>"]` (or `30312`/`30313`) — links to a [NIP-53](53.md) Live Activity.
  - `["goal", "<event-id>", "<relay>"]` — links to a [NIP-75](75.md) Zap Goal.
- **Organizer Update Broadcasts**: Organizers publish updates as [NIP-22](22.md) `kind 1111` comments targeting the event coordinate with `["t", "organizer-update"]`, surfaced prominently in the event header.

### Calendar Collection Metadata (`31924`)

In addition to `d`, `title`, and `a` references, `kind 31924` calendar collections may include `image`, `summary`, `t` (topics), `g` (geohash), `p` (curators), and `r` (reference URLs).

### Dinner Party & Potluck Planner (`31923` & `31925`)

Time-based calendar events (`kind 31923`) may link one or more culinary recipes ([Recipes](community_recipes.md)) and declare claimable potluck dish slots:

- **`["a", "30023:<pubkey>:<d-tag>", "<relay>", "recipe"]`**: Attaches a planned dish to the event's interactive menu section.
- **`["potluck", "<slot-id>", "<dish-or-category-label>"]`**: Declares a claimable potluck slot (e.g., `["potluck", "slot-1", "Side salad or bread"]`).
- **Guest Claim RSVPs (`kind 31925`)**: Guests claim a slot by including `["potluck", "<slot-id>", "<what-they-are-bringing>"]` (and optional `["a", "30023:...", "", "recipe"]`) inside their standard NIP-52 RSVP event, enabling live potluck coordination without extra event kinds.

## Encrypted Group Calendars (Marmot MLS)

Private team and family calendars run inside Marmot / [NIP-EE](EE.md) MLS groups:

- Standard unsigned NIP-52 rumor payloads (`kind 31922`, `kind 31923`, and `kind 31925` RSVPs) are sent as MLS application messages inside the encrypted group channel.
- Clients fold incoming MLS rumors by `(kind, pubkey, d-tag)` keeping the newest `created_at` per coordinate (`fold_mls_calendar_events`), rendering private group events seamlessly inside the unified calendar view with a lock indicator while never leaking metadata to public relays.
