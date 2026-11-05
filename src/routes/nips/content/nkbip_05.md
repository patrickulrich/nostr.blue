# NKBIP-05: Stories

A **story** is an ordinary NIP-68 picture (kind 20) or NIP-71 short video
(kind 22) event that:

- carries a [NIP-40](https://github.com/nostr-protocol/nips/blob/master/40.md)
  `expiration` tag set to roughly 24 hours after publishing, and
- is marked as a story with [NIP-32](https://github.com/nostr-protocol/nips/blob/master/32.md)
  labels in two namespaces — ours and the shared community value used for
  cross-client interop:

```json
["L", "nostrblue.story"]
["l", "story", "nostrblue.story"]
["L", "mialuna.story"]
["l", "story", "mialuna.story"]
["expiration", "<unix seconds ~24h out>"]
```

Clients that do not know the labels simply see a normal expiring media
event. Relays may keep events past their expiration (NIP-40 is best
effort), so readers also drop stories older than 24 hours.

## Text stickers

A story may carry up to 8 `story-text` tags: pieces of text laid over the
media (Instagram-style text stickers). The texts travel as **data, not
pixels**, so `#hashtags` inside them stay tappable; their hashtags are
additionally published as `t` tags. Each tag holds a compact JSON object:

```json
["story-text", "{\"t\":\"Sunday #sea\",\"x\":0.5,\"y\":0.4,\"s\":1,\"r\":0,\"c\":\"ffffff\",\"f\":\"bold\",\"b\":\"solid\"}"]
```

| field | meaning |
|---|---|
| `t` | the text, at most 200 characters |
| `x`, `y` | centre of the text as a fraction (0–1) of the media's width/height |
| `s` | size; `1` = 6.2% of the media's width (range 0.4–5) |
| `r` | rotation in radians |
| `c` | colour as `rrggbb` |
| `f` | font: `classic`, `bold`, `serif`, `mono`, `italic` |
| `b` | background: `none`, `solid` (pill in the text colour), `veil` (dark) |

Positions are fractions of the media rectangle (not the screen), so a
sticker lands on the same spot of the picture at any screen size. Readers
must treat every value as untrusted input: numbers are clamped, unknown
fonts and backgrounds fall back to the defaults, and a tag that is not
valid JSON or has no text is ignored.

## Fetching

Stories of the last 24 hours are requested with a single-filter REQ per
author chunk: `kinds [20, 22]`, `#L` over both label values, `since` 24
hours ago, bounded `limit`. Gossip routing includes each author's NIP-65
write relays, so stories are found where their authors publish them.

## Privacy

Who watched a story never leaves the viewer's device: the watched list is
local state used only to grey out rings and resume at the first unseen
story. nostr.blue publishes no view receipts and sends none.
