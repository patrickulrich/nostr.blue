<!-- External Draft: NIP-B1 BOLT12 Offers & Zaps (kinds 10058, 9737, 9736); local archive for nostr.blue (2026-12-31). -->
# NIP-B1: BOLT12 Offers & Zaps (External Draft)

`draft` `optional`

**NIP-B1** enables Nostr users to publish reusable BOLT12 Lightning offers (`kind 10058`) and exchange cryptographically self-verifying BOLT12 zaps (`kind 9737` intent + `kind 9736` proof) without relying on a centralized HTTP LNURL callback server or trusted third-party receipt signer.

## Event Kinds

### 1. BOLT12 Offer List (`kind 10058`)

Replaceable event listing the user's mainnet BOLT12 offers (`lno1…`):

```json
{
  "kind": 10058,
  "tags": [
    ["offer", "lno1..."]
  ],
  "content": ""
}
```

Clients SHOULD validate each `lno1…` string (unchecksummed BOLT12 Bech32, canonical ascending BigSize TLV stream, mainnet chain support, non-expired `offer_absolute_expiry`) and preserve unknown tags on replaceable updates.

### 2. BOLT12 Zap Intent (`kind 9737`)

Signed event constructed by the payer prior to paying the recipient's BOLT12 offer (not broadcast standalone; embedded as JSON inside the `kind 9736` `description` tag):

- `["p", "<recipient-hex-pubkey>"]` — required recipient
- `["amount", "<millisatoshis>"]` — required exact payment amount in millisatoshis
- `["offer", "<lno1...>"]` — required target BOLT12 offer
- Optional `["e", "<event-id>"]`, `["a", "<kind:pubkey:d>"]`, `["k", "<kind>"]` target tags
- `content` — optional payer zap comment

When requesting the BOLT12 invoice from the offer, the payer sets `invreq_payer_note` (TLV 89) to `nostr:nipB1:<kind-9737-event-id>` so the resulting invoice and payer proof bind directly to the signed intent.

### 3. BOLT12 Zap Proof (`kind 9736`)

Public regular event published after payment settlement, carrying a selective-disclosure BOLT12 payer proof (`lnp1…`, per `lightning/bolts#1346`):

- `["p", "<recipient-hex-pubkey>"]` — MUST match embedded `kind 9737`
- `["amount", "<millisatoshis>"]` — MUST match embedded `kind 9737` and proof `invoice_amount` (TLV 170)
- `["offer", "<lno1...>"]` — MUST match embedded `kind 9737`
- `["proof", "<lnp1...>"]` — required BOLT12 payer proof
- `["description", "<serialized-kind-9737-json>"]` — required embedded signed intent
- Optional `["P", "<payer-hex-pubkey>"]` (omitted for anonymous zaps) and copied `e`/`a`/`k` target tags

## Fail-Closed Verification Rules

Before crediting a `kind 9736` event toward zap totals or notifications, clients MUST verify all of the following:

1. Decode `lnp1…` (unchecksummed Bech32, canonical TLV stream) and extract `proof_preimage` (TLV 243), `invoice_payment_hash` (TLV 168), `invoice_amount` (TLV 170), `invoice_node_id` (TLV 176), `invreq_payer_id` (TLV 88), `invreq_payer_note` (TLV 89), `signature` (TLV 240), `proof_signature` (TLV 241), and Merkle selective-disclosure fields (`proof_missing_hashes` TLV 245, `proof_leaf_hashes` TLV 247, `proof_omitted_tlvs` TLV 249).
2. Confirm `SHA256(proof_preimage) == invoice_payment_hash`.
3. Reconstruct the BOLT12 invoice Merkle root over `LnLeaf`, `LnNonce`, and sorted `LnBranch` nodes using minimal-renumbering omitted TLV validation, and verify BIP-340 Schnorr `signature` (TLV 240, domain `"lightninginvoicesignature"`) against `invoice_node_id`.
4. Compute the payer-proof Merkle root over all non-signature disclosed + proof TLVs and verify BIP-340 Schnorr `proof_signature` (TLV 241, domain `"lightningpayer_proofproof_signature"`) against `invreq_payer_id`.
5. Verify the embedded `kind 9737` signature, `invreq_payer_note == "nostr:nipB1:<intent_id>"`, strict equality of outer `p`/`amount`/`offer`/`e`/`a`/`k` tags with the intent and proof amount, and deduplicate strictly by `invoice_payment_hash`.
