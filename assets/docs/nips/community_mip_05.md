<!-- Community Spec: MIP-05 Marmot Push Notifications (marmot-push-v2, kinds 446-449); local archive for nostr.blue (2026-12-31). Origin: https://github.com/marmot-protocol/marmot -->
# MIP-05: Marmot Push Notifications (`marmot-push-v2`)

`community` `active` `extends: NIP-EE`

**MIP-05** defines privacy-preserving, post-quantum push notifications (`marmot-push-v2`) for [NIP-EE](EE.md) / Marmot RFC 9420 MLS encrypted group chats (`kinds 446–449`).

## MLS Capability Advertisement (`0xF2E3`)

- Support for `marmot-push-v2` is advertised via custom MLS extension code point **`0xF2E3`** (`PUSH_NOTIFICATIONS_V2_CAPABILITY`) strictly inside **`LeafNode.capabilities.extensions`**.
- `0xF2E3` MUST NEVER be placed into `GroupContext` or `RequiredCapabilities` so mixed-capability groups continue operating seamlessly.

## Post-Quantum Encrypted Token Format (`EncryptedTokenV2`)

Member push tokens are encrypted to the group's configured push server using **HPKE Base Mode** with **`XWingDraft06` (`0x647a`, ML-KEM-768 + X25519) / `HKDF-SHA384` / `ChaCha20Poly1305`**:

- **Server key ID (8 bytes)**: `SHA-256("marmot-push-server-key-v2" || 0x647a_u16_be || server_kem_pk[1216])[..8]`
- **HPKE `info` (62 bytes)**: `"marmot-push-token-v2" || 0x647a_u16_be || server_pubkey[32] || server_key_id[8]`
- **Fixed padded plaintext (`1,024` bytes)**: `platform_byte[1]` (APNs / FCM) `|| token_len[2]` `|| raw_token` `|| padding`
- **Fixed-size chunk (`2,170` bytes)**: `kem_id[2] || server_key_id[8] || enc[1120] || ciphertext_and_tag[1040]`

## Event Kinds (`446–449`)

| Kind | Scope | Role |
|---|---|---|
| `446` | Anonymous [NIP-59](59.md) trigger | Trigger rumor tagged `[["v", "marmot-push-v2"]]` carrying base64-encoded **`8 + 1` CSPRNG-padded batches** (up to 8 real `2,170 B` chunks + 1 random `2,170 B` padding chunk = `19,530 B`) addressed to the push server with fuzzed timestamps |
| `447` | MLS-internal gossip | Signed push token list / announcement (`SignWithLabel("MarmotPushRecordV2", ...)` via the sender's MLS leaf key — zero Nostr signer prompts) |
| `448` | MLS-internal gossip | Signed request asking peers to share their current encrypted push tokens |
| `449` | MLS-internal gossip | Signed removal notice revoking a device's previously announced push token |

## Security Invariants

1. **Anti-Downgrade**: Legacy `marmot-push-v1` tokens are strictly forbidden inside post-quantum (`0x0020`) or `0x8011` groups.
2. **Confirmation Gate**: Token gossip (`447–449`) MUST NOT be emitted for groups in `pending_confirmation` state.
3. **Zero Nostr Metadata Leak**: Because `kind 446` triggers are anonymous gift wraps containing fixed-size padded HPKE chunks, neither relays nor push servers can correlate group membership, sender identity, or message counts.
