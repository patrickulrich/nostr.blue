<!-- NIP-41 (External Draft): Editable Short Notes (kind 1010). Origin draft PR: https://github.com/vitorpamplona/nips/blob/09da0dd779db90f41a557f199cc483be6f4916c5/41.md -->
# NIP-41: Editable Short Notes (External Draft)

`draft` `optional`

This external draft specification defines **kind `1010`**, an edit event that publishes a revised body for an existing short text note (`kind 1`) authored by the same public key.

> **Upstream Status:** NIP-41 is an open community draft proposal rather than a merged specification in `nostr-protocol/nips`. See the origin draft at [vitorpamplona/nips (`41.md`)](https://github.com/vitorpamplona/nips/blob/09da0dd779db90f41a557f199cc483be6f4916c5/41.md).

## Event Format (`kind 1010`)

A note edit is a regular event signed by the **same `pubkey`** as the original `kind 1` note.

- **`kind`**: `1010`
- **`content`**: The full replacement text of the note (not a diff).
- **Required tags**:
  - `["e", "<original-event-id>", "<relay-hint>"]` — references the original `kind 1` event being edited.
- **Recommended tags**:
  - `["alt", "Content Change Event"]` — human-readable fallback description ([NIP-31](31.md)).
  - `["summary", "<edit-summary>"]` — optional brief explanation of what changed.
  - `["p", "<pubkey>"]` — mentioned pubkeys extracted from the updated content (plus optional notified participant).
  - `["emoji", "<shortcode>", "<url>"]` — custom emoji tags referenced in the updated content ([NIP-30](30.md)).

### Example Event

```json
{
  "kind": 1010,
  "pubkey": "<original-author-pubkey>",
  "created_at": 1734567890,
  "tags": [
    ["e", "<original-kind-1-event-id>", "wss://relay.example.com"],
    ["alt", "Content Change Event"],
    ["summary", "Fix typo in link"]
  ],
  "content": "Updated note text with corrected link."
}
```

## Client Rules

1. **Author Verification:** Clients **MUST** ignore any `kind 1010` event whose `pubkey` does not match the `pubkey` of the referenced `kind 1` event.
2. **Latest Wins:** When multiple valid `kind 1010` edits exist for the same original note, display the edit with the highest `created_at` timestamp (preserving revision history for inspection where appropriate).
3. **Immutable Reactions & Replies:** Replies, reactions, reposts, and zaps continue to reference the original `kind 1` event ID so thread continuity is preserved across edits.
4. **Relay Routing:** Clients SHOULD include a relay hint from the original note (or the author's [NIP-65](65.md) write relays) in the `e` tag.
