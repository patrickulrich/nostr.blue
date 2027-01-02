<!-- Community Spec: Music Playlists with Podcasting 2.0 GUIDs (kind 34139, d=music-playlists-with-pc-20-guids); local archive snapshot (2026-12-21). Live kind 30817 event naddr in registry.rs. -->
# Community Spec: Music Playlists (`kind 34139`)

`community` `addressable`

Defines **kind `34139`**, an addressable music playlist event supporting ordered Nostr music tracks (`kind 36787`) as well as Podcasting 2.0 RSS/GUID music items, visibility flags, and collaborative curation.

> **Live Nostr Spec:** This specification is published natively on Nostr as a `kind 30817` ("NIPs on Nostr") event (`d="music-playlists-with-pc-20-guids"`). This bundled copy serves as an offline fallback when relays are unreachable.

## Event Format (`kind 34139`)

| Tag | Required | Repeatable | Format | Description |
|---|---|---|---|---|
| `d` | Yes | No | `["d", "<playlist-slug>"]` | Unique identifier for the playlist under the curator's pubkey. |
| `title` | Yes | No | `["title", "<name>"]` | Human-readable playlist title. |
| `description` | No | No | `["description", "<text>"]` | Optional playlist summary (may also appear in `content`). |
| `image` | No | No | `["image", "<cover-url>"]` | Playlist cover artwork URL. |
| `gradient` | No | No | `["gradient", "colors", "<css-gradient>"]` | Optional fallback CSS gradient. |
| `a` | No | Yes | `["a", "36787:<pubkey>:<d-tag>", "<relay-hint>"]` | Ordered Nostr music track references. |
| `i` | No | Yes | `["i", "podcast:item:guid:<guid>", "<feed-hint>"]` | Ordered Podcasting 2.0 track GUID references ([NIP-73](73.md)). |
| `t` | No | Yes | `["t", "<category>"]` | Genre/mood tags. |
| `public` / `private` | No | No | `["public"]` or `["private"]` | Visibility flag. Absence of `private` defaults to public; `private` is authoritative when present. |
| `collaborative` | No | No | `["collaborative"]` | Marks a playlist open to collaborative track additions. |

### Example Event

```json
{
  "kind": 34139,
  "pubkey": "<curator-pubkey>",
  "created_at": 1735000000,
  "tags": [
    ["d", "late-night-coding"],
    ["title", "Late Night Coding"],
    ["description", "Ambient electronics and instrumental tracks"],
    ["image", "https://blossom.example.com/playlist.jpg"],
    ["public"],
    ["t", "ambient"],
    ["t", "electronic"],
    ["a", "36787:<artist-pubkey>:midnight-relay-run", "wss://relay.example.com"]
  ],
  "content": ""
}
```

## NIP-51 Fallback Interoperability

For broad interoperability with existing Nostr music clients, `nostr.blue` also recognizes playlist-shaped [NIP-51](51.md) bookmark sets (`kind 30003`) carrying `["t", "playlist"]` and one or more `["a", "36787:..."]` track coordinates.
