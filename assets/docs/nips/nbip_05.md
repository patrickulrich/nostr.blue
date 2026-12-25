<!-- NBIP-05: Bitcoin Cash On-Chain Tips, CashAddr Discovery & Verification (kinds 9323, 10133, 30078, 9735); canonical source in nostr.blue (2026-12-25). -->
# NBIP-05: Bitcoin Cash On-Chain Tips & CashAddr Discovery

`NBIP` `optional` `extends: NIP-A3, NIP-57, NIP-78`

**Nostr Blue Improvement Possibility 05** defines a self-custodial, trust-minimized convention for discovering Bitcoin Cash (`BCH`) receiving addresses on Nostr, publishing verifiable on-chain tip receipts (`kind 9323`), binding tips to their Nostr target via `OP_RETURN`, and maintaining safe bidirectional interoperability with legacy Bitcoin Cash Nostr tipping conventions.

## 1. Receiving Address Discovery

Clients resolve a recipient's mainnet Bitcoin Cash CashAddr in precedence order:

1. **Canonical [NIP-A3](A3.md) (`kind 10133`)**: `["payto", "bitcoincash", "bitcoincash:q..."]` (also accepting the `bch` alias).
2. **Legacy Application Data (`kind 30078`)**: replaceable event with `["d", "bchnostr/bch-address"]` and CashAddr content.
3. **Profile Metadata (`kind 0`)**: custom JSON key `bch_address` (typically bare CashAddr payload `q...` without the `bitcoincash:` prefix; normalized with prefix upon read).

### Address Validation Rules

- All addresses MUST pass full 40-bit CashAddr polymod checksum validation on mainnet (`bitcoincash:`).
- P2PKH (`q...`), P2SH20 (`p...`), P2SH32 (`p...`, CHIP-2022-05), and token-aware (`z...`, `r...`) payloads are supported.
- Wrong-chain prefixes (`ecash:`, `bchtest:`), Bitcoin SegWit (`bc1...`), and legacy Base58 (`1...`/`3...`) MUST be rejected to prevent cross-chain loss of funds.

## 2. Canonical Tip Receipt (`kind 9323`)

After broadcasting a Bitcoin Cash mainnet transaction paying a recipient's published CashAddr, the tipper publishes a regular `kind 9323` event:

```json
{
  "kind": 9323,
  "content": "Great article!",
  "tags": [
    ["txid", "<64-char-lowercase-hex-txid>"],
    ["vout", "0"],
    ["amount", "10000"],
    ["unit", "sat"],
    ["address", "bitcoincash:q..."],
    ["p", "<recipient-pubkey-hex>"],
    ["e", "<target-event-id-hex>", "<optional-relay-hint>"],
    ["a", "<optional-addressable-coordinate>"],
    ["k", "<optional-target-kind>"],
    ["alt", "Bitcoin Cash on-chain tip"]
  ]
}
```

- `amount` is ALWAYS expressed in **whole satoshis** (`1 BCH = 100,000,000 sats`), never millisatoshis.
- When tipping an addressable event (such as a `kind 30023` long-form article or `kind 30311` live stream), publishers SHOULD include BOTH `e` (the specific event ID) and `a` (the replaceable coordinate).
- Anonymous tips MAY be signed with an ephemeral keypair.

## 3. On-Chain `OP_RETURN` Context Binding (`NBT1`)

To prevent third parties from replaying an unrelated on-chain transaction as a tip for another note, senders SHOULD include a 26-byte zero-value `OP_RETURN` output (`0x6a 0x18 <24 bytes>`):

```text
payload[0..4]  = "NBT1"
payload[4..24] = BLAKE3("nostrblue-bch-tip-v1" || recipient_pubkey_32B || u32_le(len(e)) || e || u32_le(len(a)) || a)[0..20]
```

## 4. Trust-Minimized On-Chain Verification & Deduplication

Untrusted Nostr receipt tags (including `amount`) MUST NEVER be credited directly:

1. Fetch raw transaction bytes (`blockchain.transaction.get [txid, false]`) from a Bitcoin Cash Fulcrum Electrum server verified against the post-fork block `792,772` header checkpoint (`000000000000000002b678c471841c3e404ec7ae9ca9c32026fe27eb6e3a1ed1`).
2. Verify `reverse(SHA256d(raw_tx)) == txid`, parse exact integer satoshis (never floating-point JSON), and locate outputs paying the recipient's published CashAddr `scriptPubKey` (`>= 546 sats`).
3. Reject transactions with an active Double-Spend Proof (`blockchain.transaction.dsproof.get`); for confirmed transactions in commerce flows, verify the SPV Merkle proof (`blockchain.transaction.get_merkle`).
4. Credit the **actual verified on-chain satoshis** received by the recipient (not the untrusted `amount` tag, which may differ when third-party wallets deduct a sender fee).
5. Deduplicate receipts strictly by `(txid, vout)` and bind each verified `(txid, vout)` to a single target event (`NBT1` `OP_RETURN` match takes priority over earliest receipt timestamp).

## 5. Legacy Ecosystem Interoperability

For compatibility with existing Bitcoin Cash Nostr clients:

- **Incoming legacy `kind 9735` receipts**: Events with `kind == 9735`, NO `bolt11` tag, and `["t", "bch-tip"]` are parsed as BCH tip receipts (`content` JSON `{ "amount_sats": N, "txid": "<hex>" }` and whole-satoshi `["amount", "<sats>"]`), verified on-chain identically to `kind 9323`, and deduplicated by `(txid, vout)` with zero Lightning zap tally contamination.
- **Optional legacy writes**: Senders MAY dual-publish a best-effort legacy `kind 9735` `#bch-tip` receipt alongside `kind 9323` and sync their published CashAddr across `kind 10133`, `kind 30078` (`d = "bchnostr/bch-address"`), and `kind 0` (`bch_address`, preserving all unrelated metadata fields).
- **CashTokens safety (CHIP-2022-02)**: Wallets MUST quarantine any UTXO carrying CashTokens (`token_data` in Electrum responses or `scriptPubKey` prefix byte `0xef`) from ordinary BCH coin selection and sweeping so tokens/NFTs are never burned.
