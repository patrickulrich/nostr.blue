# NIP-32: Labeling

nostr.blue uses NIP-32 labels to mark **stories** (see NKBIP-05): 24-hour
expiring picture and video posts carry

```json
["L", "nostrblue.story"]
["l", "story", "nostrblue.story"]
```

plus the shared community label value `mialuna.story` in the same two
shapes, so every story-capable client recognizes the event. Stories are
fetched with a `#L` filter over both label values, which relays index like
any other single-letter tag.

Labels are never used to filter anything the user did not opt into: they
only identify a post as a story for the stories rail and viewer.
