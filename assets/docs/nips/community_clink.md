<!-- Community Spec: CLINK (Common Lightning Interface for Nostr Keys) (kinds 21001, 21002, 21003); local archive for nostr.blue (2026-12-31). -->
# CLINK: Common Lightning Interface for Nostr Keys

`community` `optional`

**CLINK** replaces centralized HTTP LNURL callbacks and shared-secret wallet connection strings with [NIP-44](44.md)-encrypted ephemeral Nostr RPC events (`kinds 21001–21003`) and compact Bech32 TLV pointers (`noffer1…`, `ndebit1…`, `nmanage1…`).

## Bech32 TLV Pointers

CLINK pointers use standard **Bech32** (strictly rejecting Bech32m) and are isolated from [NIP-19](19.md) entity parsing:

| Prefix | Role | TLV Fields |
|---|---|---|
| `noffer1…` | **Offer** (receive/pay) | `0`: 32-byte service pubkey, `1`: relay URL(s), `2`: pointer ID, `3`: `price_type` (required: `0` Fixed, `1` Variable, `2` Spontaneous), `4`: optional unsigned 4-byte BE price, `5`: optional currency |
| `ndebit1…` | **Debit** (spend/budget) | `0`: 32-byte wallet service pubkey, `1`: relay URL(s), `2`: pointer ID, `3`: optional 32-byte single-use session `k1` |
| `nmanage1…` | **Manage** (offer CRUD) | `0`: 32-byte service pubkey, `1`: relay URL(s), `2`: pointer ID |

## Ephemeral RPC Event Kinds

All CLINK RPC requests and responses are ephemeral events carrying `["p", "<counterparty-hex-pubkey>"]`, `["clink_version", "1"]`, and [NIP-44](44.md)-encrypted JSON `content`:

- **`kind 21001` (CLINK Offer)**: Payers send `OfferRequest` using a **fresh throwaway keypair** per request (for payer privacy and zero signer prompts) to retrieve a BOLT11 invoice (`OfferResponse`). Clients validate the returned BOLT11 (signature, mainnet, expiry margin, whole-satoshi amount, `price_type` rules), follow `code: 3` (`ExpiredOrMoved`) `latest` pointers at most once, and require explicit user confirmation on `Variable` offers.
- **`kind 21002` (CLINK Debit)**: Account owners authorize invoice payments (`pay_invoice`) or one-time/recurring budgets (`day` / `week` / `month`) signed by their persistent Nostr identity key (zero shared secrets). Single-use `k1` session pointers MUST be locked against replay before publish, and post-publish timeouts MUST map strictly to an `Ambiguous` outcome (never auto-retried).
- **`kind 21003` (CLINK Manage)**: Authenticated offer creation, listing, and management RPCs.

## Profile Discovery

Users advertise their receiving `noffer1…` via:

1. `kind 0` profile JSON `"clink_offer"` field paired with a `["clink_offer", "noffer1…"]` tag, and/or
2. [NIP-05](05.md) `/.well-known/nostr.json` fallback (only trusted when `names[local_name]` matches the profile's hex pubkey).
