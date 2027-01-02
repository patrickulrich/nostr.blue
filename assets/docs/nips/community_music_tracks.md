<!-- Community Spec: Music Tracks (kind 36787, d=music-tracks); local archive snapshot (2026-12-21). Live kind 30817 event naddr in registry.rs. -->
# Community Spec: Music Tracks (`kind 36787`)

`community` `addressable`

Defines **kind `36787`**, an addressable Nostr event representing a publishable music track with direct audio streaming URL, artwork, duration, genre taxonomy, and optional AI-generation disclosure.

> **Live Nostr Spec:** This specification is published natively on Nostr as a `kind 30817` ("NIPs on Nostr") event (`d="music-tracks"`). This bundled copy serves as an offline fallback when relays are unreachable.

## Event Format (`kind 36787`)

| Field / Tag | Required | Repeatable | Format | Description |
|---|---|---|---|---|
| `d` | Yes | No | `["d", "<track-id>"]` | Unique identifier for the track under the author's pubkey. |
| `title` | Yes | No | `["title", "<track-title>"]` | Human-readable track title. |
| `url` | Yes | No | `["url", "<audio-url>"]` | Direct HTTPS streamable audio URL (MP3, OGG, AAC, FLAC, etc.). |
| `image` | No | No | `["image", "<cover-url>"]` | Track or album cover artwork URL. |
| `gradient` | No | No | `["gradient", "colors", "<css-gradient>"]` | Fallback CSS gradient when no cover image is provided. |
| `duration` | No | No | `["duration", "<seconds>"]` | Track duration in whole seconds. |
| `t` | No | Yes | `["t", "<genre>"]` | Topic/genre tags (typically includes `"music"` plus genre slugs). |
| `ai-generated` | No | No | `["ai-generated", "true" | "false"]` | Optional disclosure indicating AI-generated audio. |
| `alt` | No | No | `["alt", "<description>"]` | Fallback description per [NIP-31](31.md). |

The `content` field may contain lyrics, liner notes, or track credits.

### Example Event

```json
{
  "kind": 36787,
  "pubkey": "<artist-pubkey>",
  "created_at": 1735000000,
  "tags": [
    ["d", "midnight-relay-run"],
    ["title", "Midnight Relay Run"],
    ["url", "https://blossom.example.com/track.mp3"],
    ["image", "https://blossom.example.com/cover.jpg"],
    ["duration", "214"],
    ["t", "music"],
    ["t", "synthwave"],
    ["ai-generated", "false"]
  ],
  "content": "Recorded live in December 2026."
}
```

## Referencing Tracks

Playlists (`kind 34139`) and bookmark sets (`kind 30003`) reference tracks via addressable `a` tags:

```json
["a", "36787:<artist-pubkey>:<track-d-tag>", "<optional-relay-hint>"]
```
