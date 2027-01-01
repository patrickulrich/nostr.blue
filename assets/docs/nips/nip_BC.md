<!-- External Draft: NIP-BC Bitcoin On-Chain Zaps & Deterministic Taproot Addressing (kind 8333); local archive for nostr.blue (2026-12-31). -->
# NIP-BC: Bitcoin On-Chain Zaps (External Draft)

`draft` `optional`

**NIP-BC** defines deterministic Bitcoin Layer-1 Taproot receiving addresses derived directly from Nostr x-only public keys (BIP-341) and public on-chain zap announcements (`kind 8333`) verifiable against Bitcoin transactions without trusted intermediaries.

## Deterministic Nostr-Key Taproot Address (BIP-341)

Every Nostr x-only secp256k1 public key `P` maps deterministically to a key-path-only mainnet Taproot output key `Q`:

```text
Q = lift_x(P) + tagged_hash("TapTweak", P) * G
scriptPubKey = OP_1 PUSHBYTES_32 <x(Q)>   (0x51 0x20 || Q)
address      = bech32m_encode_v1("bc", Q) (bc1p…)
```

- Any sender can pay a Nostr user on-chain using only their `npub` without prior interaction.
- Spending outputs sent to `Q` requires tweaking the corresponding Nostr private key with `TapTweak(P)` (either via local signing or BIP-174 PSBT delegation such as [NIP-55](55.md) `sign_psbt`).
- Because reusing a single Taproot address links incoming zaps on-chain, wallets SHOULD support sweeping received NIP-BC outputs into a rotating BIP-84 Native SegWit (`bc1q…`) wallet and support sending to BIP-352 Silent Payment (`sp1…`) addresses and BIP-321 `bitcoin:` URIs.

## On-Chain Zap Announcement (`kind 8333`)

Regular event published by the sender after broadcasting a Bitcoin L1 transaction paying the recipient's deterministic Taproot address:

```json
{
  "kind": 8333,
  "tags": [
    ["i", "bitcoin:tx:<64-char-lowercase-txid>"],
    ["p", "<recipient-hex-pubkey>"],
    ["e", "<optional-target-event-id>"],
    ["a", "<optional-target-coordinate>"],
    ["k", "<optional-target-kind>"]
  ],
  "content": "Optional zap message"
}
```

- `["i", "bitcoin:tx:<txid>"]` ([NIP-73](73.md) external transaction identifier) is required.
- `["p", "<recipient-hex-pubkey>"]` is required; self-zaps (`event.pubkey == recipient`) MUST be rejected during verification.
- Multi-recipient zap splits create multiple outputs in a single Bitcoin transaction (respecting script-aware dust floors: `294` sat P2WPKH, `330` sat P2TR/P2WSH/Silent Payments, `546` sat P2PKH/P2SH) and publish one `kind 8333` per target recipient.

## Fail-Closed Verification Rules

Clients verifying `kind 8333` against an Esplora backend or SPV Merkle proof MUST:

1. Validate the event signature, reject self-zaps (`event.pubkey == p`), and extract the 64-hex `txid` from `i`.
2. Fetch the transaction and confirm the returned `txid` matches verbatim.
3. Compute `recipient_script = OP_1 <tweak(recipient_pk)>` and `sender_script = OP_1 <tweak(event.pubkey)>`.
4. Sum **only** outputs whose `scriptPubKey == recipient_script` while strictly excluding any output matching `sender_script`; discard if the sum is `0`.
5. Distinguish unconfirmed (`0`-conf mempool) transactions from confirmed transactions (real block depth `tip - height + 1`), excluding unconfirmed amounts from confirmed zap totals and deduplicating strictly by `(txid, target)`.
