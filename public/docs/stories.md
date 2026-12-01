# Stories

Stories are picture and video posts that expire 24 hours after they are
published. They appear in a rail at the top of the photos page, not in the
photo grids or video feeds, and the list of stories you have watched stays
on your device.

A story is an ordinary Nostr event: a client that does not know the labels
sees a normal expiring picture or video. The convention is documented here
until a broader standard emerges.

## Wire format

A story is one of:

- kind `20` (NIP-68 picture), or
- kind `22` (NIP-71 short-form portrait video),

with:

- a NIP-40 `expiration` tag about 24 hours out;
- NIP-32 labels marking it a story, written in two namespaces so that
  stories from every client that implements the convention are found:
  - `["L", "nostrblue.story"]` and `["l", "story", "nostrblue.story"]`
  - `["L", "mialuna.story"]` and `["l", "story", "mialuna.story"]`
- a NIP-92 `imeta` tag describing the media:
  - `url` — required, `https` only;
  - `m` — the MIME type (`image/*` for kind 20, `video/*` for kind 22);
  - `x` — the SHA-256 of the media bytes;
  - `dim` — the pixel size as `WxH`. Expected, and required for exact
    sticker placement: stickers are positioned as fractions of the picture,
    so a reader without `dim` has to measure the media before it can place
    them;
- up to eight `["story-text", "<json>"]` tags, one per text sticker (below).

The `imeta` URL is not repeated in `content`. `content` holds the caption;
a client that requires the media URL in `content` will ignore the `imeta`.

### Labels

Both label namespaces are written. Readers query `#L` over both values so
that stories from other clients are included.

### Text stickers

A story may carry up to eight `story-text` tags. Each holds a compact JSON
object:

```json
["story-text", "{\"t\":\"Sunday #sea\",\"x\":0.5,\"y\":0.4,\"s\":1,\"r\":0,\"c\":\"ffffff\",\"f\":\"bold\",\"b\":\"solid\"}"]
```

| Field | Meaning |
|---|---|
| `t` | the text, at most 200 characters |
| `x`, `y` | the centre of the sticker, as a fraction (0–1) of the media's width and height |
| `s` | the size; `1` is 6.2 % of the media's width (0.4–5.0) |
| `r` | the rotation in radians |
| `c` | the colour as `rrggbb` |
| `f` | the font: `classic`, `bold`, `serif`, `mono`, `italic` |
| `b` | the background: `none`, `solid`, `veil` |

The texts travel as data, not pixels, so `#hashtags` inside them stay
tappable; those hashtags are also published as `t` tags.

### Other tags

- `t` — every hashtag of the caption and of the stickers.
- `title` — the first line of the caption without its hashtags.
- `alt` — a short description (`24-hour story photo` or `24-hour story
  video`), per NIP-31.

## Reader rules

- Drop a story whose `created_at` is more than 24 hours ago, and one whose
  `expiration` has passed, even if a relay still stores it.
- Treat every field as untrusted: numbers are clamped (`x`/`y` to 0–1, `s`
  to 0.4–5.0, `r` to ±2π), unknown fonts and backgrounds fall back to the
  defaults, and a `story-text` tag that is not valid JSON or has no text is
  ignored.
- Load media over `https` only: a story whose media URL is not `https`, or
  whose host is not a public address, is dropped.
- A story with a NIP-36 `content-warning` tag is shown blurred and does not
  play until the viewer reveals it, and is not marked watched before that.
- A story appears in the stories rail and in search results, never in the
  photo grids or video feeds; feeds page past it.

## Standards source

The shared label value `mialuna.story`, the `story-text` format and the 24-hour convention follow the origin client's compatibility document: <https://github.com/Lwb89dev/mialuna/blob/main/docs/nostr-compatibility.md>.
