<!-- External Draft: NIP-OA Owner-to-Agent Delegation & AUTH Attestation (kinds 31871, 22242); local archive for nostr.blue (2026-12-22). -->
# NIP-OA: Owner-to-Agent Delegation & AUTH Proof

`draft` `optional` `extends: NIP-42`

**NIP-OA** defines a lightweight, relay-verifiable mechanism for a human Nostr identity (the **Owner**) to delegate scoped authority to an automated keypair (an **Agent**) and for that agent to prove delegation during [NIP-42](42.md) relay authentication (`kind 22242`).

## Delegation Attestation (`kind 31871`)

An Owner grants authority to an Agent by publishing a verifiable attestation event referencing the agent's public key and an optional expiration timestamp ([NIP-40](40.md)):

| Tag | Required | Format | Description |
|---|---|---|---|
| `d` | Yes | `["d", "<delegation-id>"]` | Unique addressable identifier for the delegation grant. |
| `p` | Yes | `["p", "<agent-pubkey-hex>"]` | Delegated agent's public key. |
| `L` | Yes | `["L", "nip-oa"]` | Namespace label identifying Owner-to-Agent delegation. |
| `l` | Yes | `["l", "agent-delegation", "nip-oa"]` | Delegation grant marker. |
| `scope` | No | `["scope", "<capability>"]` | Repeatable capability scope (e.g., `"relay-auth"`, `"publish"`, `"read"`). |
| `expiration` | No | `["expiration", "<unix-seconds>"]` | Optional expiry timestamp after which the delegation is invalid. |
| `status` | No | `["status", "valid" \| "revoked"]` | Replacement status allowing owners to revoke active delegations. |

## Relay Authentication Extension (`kind 22242`)

When an Agent responds to a relay's [NIP-42](42.md) `AUTH` challenge, it appends delegation proof tags to the standard `kind 22242` authentication event:

```json
{
  "kind": 22242,
  "tags": [
    ["relay", "wss://relay.example.com/"],
    ["challenge", "<relay-challenge>"],
    ["delegation_owner", "<owner-pubkey-hex>"],
    ["delegation_proof", "<31871-attestation-event-id-or-a-tag>"]
  ],
  "content": ""
}
```

### Verification Rules

1. The relay verifies the standard [NIP-42](42.md) signature, `relay`, `challenge`, and timestamp window.
2. If `delegation_owner` and `delegation_proof` tags are present, the relay resolves the referenced `kind 31871` event authored by `delegation_owner`.
3. The relay confirms the attestation targets the authenticating agent's pubkey, is not expired (`expiration`), and has not been superseded by a `revoked` replacement.
4. `nostr.blue` supports creating, viewing, revoking, and attaching active Owner-to-Agent delegation proofs automatically in its NIP-42 AUTH coordinator (`src/stores/relay/nip42.rs`) and `/attestations` workspace.
