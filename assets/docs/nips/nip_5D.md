NIP-5D
======

Interactive Nostr Applets (napplets)
------------------------------------

`draft` `optional`

NIP-5D extends NIP-5A static websites (`kind 15128` root, `kind 35128` named, `kind 5128` versioned) with interactive, content-addressed web applets hosted on Blossom and signed by Nostr authors:

- `kind 15129` — Root napplet manifest (replaceable per pubkey)
- `kind 35129` — Named napplet manifest (addressable via `d` tag)
- `kind 5129` — Immutable versioned napplet manifest (referenced by event ID)

## Manifest Tags

In addition to NIP-5A `path`, `server`, `relays`, `title`, `description`, `source`, and `x` aggregate hash tags, NIP-5D applets declare their host bridge capability requirements:

- `["R", "<capability>"]` — Required host capability (e.g. `getPublicKey`, `signEvent`, `signEvent:30762`, `nip44.encrypt`, `nip44.decrypt`, `relays.read`, `relays.write`, `value`).
- `["O", "<capability>"]` — Optional host capability.
- `["a", "<kind>:<pubkey>:<d>"]` / `["A", ...]` — Parent/fork lineage references.
- `["icon", "/favicon.svg"]` — Explicit icon path inside the manifest (falling back to conventional `/favicon.svg`, `/favicon.png`, `/icon.png`, `/favicon.ico`).

## Host Bridge & Security Model

Clients execute NIP-5D applets inside a sandboxed host environment (distinct origin per site, zero ambient credentials, zero access to host storage or DOM) and expose a brokered RPC surface (`window.napplet` and `window.nostr`, excluding deprecated NIP-04):

1. All files are verified against their declared SHA-256 hash before serving or caching.
2. Capability requests require explicit user consent (Allow Once, Allow for Site, or Deny) with rate-limiting cooldowns on denial.
3. Payment requests (`value`) always prompt per transaction and never auto-approve.
