# Bundled Protocol Specifications (`assets/docs/nips/`)

This directory holds the local offline snapshots of every protocol specification listed in `SUPPORTED_SPECS` ([`crates/protocol/src/nips_registry/registry.rs`](../../../crates/protocol/src/nips_registry/registry.rs)) and rendered on `/nips/<route_id>`.

## How Bundling Works

- All `.md` files here (except this `README.md`) are shipped as external Dioxus bundled assets via `static NIPS_DOCS_DIR: Asset = asset!("/assets/docs/nips");` in [`src/utils/nips_registry/registry.rs`](../../../src/utils/nips_registry/registry.rs) — keeping ~1 MiB of documentation out of the compiled WASM binary while working offline on Web, Desktop, and Android.
- `test_all_notes_files_exist_and_are_synced_on_disk` enforces a strict 1:1 invariant between every `SupportedSpec::notes_file` and the `.md` files in this directory (no missing files, no orphaned files).

## Naming Convention

| Prefix | Family | Upstream Origin |
|---|---|---|
| `nip_<ID>.md` | Official Nostr NIPs (+ drafts `41`, `101e`, `AC`, `B1`, `BC`, `OA`) | `https://github.com/nostr-protocol/nips` (`master`) |
| `nbip_<ID>.md` | **NBIPs** (*Nostr Blue Improvement Possibilities*) | `https://github.com/patrickulrich/nostr.blue` (`assets/docs/nips/`) |
| `community_<slug>.md` | External community specs (`SpecType::Community`) | Live `kind 30817` `naddr` events or upstream community repos |
| `nut_<ID>.md` | Cashu NUTs (`11`/`12`/`14` synced from `legacy/`) | `https://github.com/cashubtc/nuts` (`main`) |
| `bud_<ID>.md` | Blossom BUDs | `https://github.com/hzrd149/blossom` (`master/buds/`) |
| `nkbip_<ID>.md` | NKBIPs (`01`/`02`/`03`/`04`/`06`/`08`) | Live Nostr `kind 30817` / `30818` events by Silberengel |
| `dip_<ID>.md` | Damus Improvement Proposals | `https://github.com/damus-io/dips` (`master`) |
| `market_spec.md` | Open Markets NIP-99 Marketplace Spec | `https://github.com/GammaMarkets/market-spec` (`main`) |

> **Archival Reference Specs:** Unsupported/future NKBIPs (**NKBIP-05** JWT and **NKBIP-07** Hierarchical Blossom Piece Indexes) are archived separately under [`docs/specs/nkbip/`](../../../docs/specs/nkbip/) so they stay preserved in git without bloating `SUPPORTED_SPECS` or the runtime asset bundle.

## Refreshing Local Snapshots

Run `./scripts/sync-specs.sh` to refresh official NIPs, BUDs, NUTs, Market Spec, and community repo snapshots against their upstream repositories (pass `--local-root <dir>` to pull from local clones instead of cloning from GitHub), then run:

```bash
cargo test -p nostrblue-protocol -- nips_registry
cargo test --no-default-features --features desktop -- test_all_notes_files_exist_and_are_synced_on_disk
```

For Nostr-native specs (NKBIPs, NBIPs, and `kind 30817` Community specs), keep the provenance HTML comment on line 1 (`<!-- <SPEC>: ... event <id> (kind <k>, d=<d>); fetched YYYY-MM-DD -->`).
