<!-- External Draft: NIP-AC Ephemeral Gift-Wrapped WebRTC Audio & Video Calls (kinds 21059, 25050-25055); local archive for nostr.blue (2026-12-31). -->
# NIP-AC: WebRTC Audio & Video Calls (External Draft)

`draft` `optional`

**NIP-AC** defines real-time peer-to-peer and mesh group WebRTC audio/video call signaling over Nostr using ephemeral NIP-44 gift wraps (`kind 21059`) and signed inner signaling events (`kinds 25050–25055`).

## Outer Transport (`kind 21059`)

Unlike asynchronous [NIP-59](59.md) / [NIP-17](17.md) gift wraps (which add an intermediate `kind 13` seal and multi-day timestamp randomization), real-time call signaling uses a lightweight direct ephemeral wrap:

- **`kind`**: `21059` (ephemeral; relays MUST NOT persist long-term)
- **`pubkey`**: Fresh random single-use ephemeral keypair per message
- **`created_at`**: Real-time UNIX timestamp (no multi-day jitter)
- **`tags`**: Strictly `[["p", "<recipient-hex-pubkey>"]]` (no `expiration` tag)
- **`content`**: [NIP-44](44.md) v2 ciphertext of the JSON-serialized signed inner signaling event (`kinds 25050–25055`), encrypted from the ephemeral secret key to the recipient's public key.

Clients SHOULD cap accepted ciphertext length (e.g., `128 KiB`), verify both the outer `kind 21059` Schnorr signature and the decrypted inner event signature, and enforce a strict freshness window (`<= 20 seconds` age/skew plus a startup replay cutoff).

## Inner Signaling Kinds (`25050–25055`)

All inner events are signed by the caller's real Nostr identity key with real-time `created_at` and carry `["call-id", "<session-id>"]` plus `["p", "<peer-hex-pubkey>"]` recipient tags:

| Kind | Signal | Required Tags / Content |
|---|---|---|
| `25050` | **Call Offer** | `call-id`, `["call-type", "voice" \| "video"]`, `p` recipient(s), optional `group-id`, optional `alt`; `content` = WebRTC SDP offer |
| `25051` | **Call Answer** | `call-id`, `p` caller; `content` = WebRTC SDP answer |
| `25052` | **ICE Candidate** | `call-id`, `p` peer; `content` = JSON `{"candidate": "...", "sdpMid": "...", "sdpMLineIndex": 0}` |
| `25053` | **Call Hangup** | `call-id`, `p` peer(s), optional `["reason", "..."]`; empty `content` |
| `25054` | **Call Reject** | `call-id`, `p` caller, optional `["reason", "busy" \| "declined"]`; empty `content` |
| `25055` | **Call Renegotiate** | `call-id`, `p` peer; `content` = updated WebRTC SDP offer or answer (e.g. toggling video or screen share mid-call) |

## Session & Concurrency Rules

1. **Two-Layer ICE Buffering**: Clients MUST buffer inbound `kind 25052` candidates globally per `(call-id, sender_pubkey)` while ringing (before the user accepts) and per peer connection until `setRemoteDescription()` resolves.
2. **Deterministic Tie-Breakers**:
   - **Initial callee-to-callee group mesh**: Between two non-initiator participants in a group call, the **lexicographically lower** hex pubkey sends the mesh `kind 25050` offer.
   - **Mid-call `kind 25055` renegotiation glare**: If both peers send `kind 25055` simultaneously, the **lexicographically higher** hex pubkey wins; the lower pubkey performs `setLocalDescription({ type: "rollback" })` before applying the winner's offer.
3. **Timeouts & Multi-Device Sync**: Ringing sessions time out after `60s` (with a `65s` hard watchdog); `Connecting` sessions time out after `30s`. Answering or rejecting from one device notifies sibling devices so ringing cancels cleanly; an already-active client auto-responds with `kind 25054` (`reason: "busy"`).
4. **Relay Routing & Privacy**: Route `kind 21059` wraps to each recipient's [NIP-17](17.md) DM inbox relays (`kind 10050`), falling back to [NIP-65](65.md) read relays (`kind 10002`). When a proxy or Tor transport is active, clients SHOULD warn that direct P2P ICE reveals peer IP addresses unless `iceTransportPolicy: "relay"` (TURN-only) is configured.
