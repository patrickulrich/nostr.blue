# Payments, Wallets & Multi-Asset Architecture Guide

Authoritative guide for `nostr.blue`'s unified BIP-39 Funding Key, multi-asset payment coordinator, Cashu eCash, NWC/Lightning, Scruple (`XSL` / `℈`) dual-layer wallet, Nostr Scruple Tips, `market-spec` multi-asset Marketplace settlement, and Google Play (`playstore`) build isolation.

---

## 1. Unified 24-Word Post-Quantum BIP-39 Funding Key

`nostr.blue` stores **one per-account BIP-39 Funds Recovery Phrase** (`funds_mnemonic`) in platform secure storage (`src/stores/onboarding.rs`), completely separate from the user's Nostr identity (`nsec`) and separate from the 12-word NIP-06 Cloud Backup phrase (`cloud_backup`).

- **Default schema (`FUNDS_SCHEMA_V3 = 3`)**: New funding phrases generate **24 words (256-bit entropy)** so post-quantum wallets (SQIsign Round-3 Level 1, BLAKE3 eCash seeds) and classical wallets share a single high-entropy recovery phrase.
- **Backward compatibility**: Imported legacy 12-word phrases (`FUNDS_SCHEMA_V2 = 2`) remain valid for Cashu and Mostro P2P. Attempting to initialize the Scruple wallet on a 12-word phrase enters `ScrupleWalletStatus::Needs24WordUpgrade` and offers either upgrading the unified phrase to 24 words or provisioning an isolated 24-word standalone Scruple recovery phrase (preserving any active Mostro trade identity by default).
- **Schema-monotonic sync**: `UserPrefsBlob` (encrypted NIP-78 `kind 30078`) never downgrades a device's `funds_schema_version` (`max(local, remote)`).
- **Deterministic non-overlapping derivation registry (`crates/protocol/src/wallet_keys.rs`)**:
  - Cashu NUT-13 seed: `BIP-39 seed (NUT-13)` (`mnemonic.to_seed("")`)
  - Cashu NIP-60/61 P2PK receiving key: `m/44'/1237'/17375'/0/0`
  - Mostro P2P trade/order keys: `m/44'/1237'/38383'/0/{index}`
  - Scruple On-Chain L1 HD (SQIsign): `scruple-hd-v1` (even = receive, odd = change)
  - Scruple SIP-0002 eCash HD + P2PK: `scruple-ecash-hd-v1` (account 2 P2PK)

> **Rule**: Never change or reuse an active derivation path. New self-custodial assets must claim a distinct non-overlapping domain/SLIP-44 path in `crates/protocol/src/wallet_keys.rs`.

---

## 2. Multi-Asset Payment Coordinator & Modular Rails

`src/services/payments/` separates assets strictly at the type level so Bitcoin satoshis and altcoin minor units are never mixed or silently converted:

```text
src/services/payments/
├── asset.rs                 # PaymentAsset { BtcSats, ScrupleGrains }, lossless AssetAmount
├── coordinator.rs           # Thin orchestrator: evaluate_available_rails() & pay_via_rail()
└── rails/
    ├── mod.rs
    ├── lightning.rs         # NWC (NIP-47 pay_invoice_verified), WebLN, External QR/Copy
    ├── cashu.rs             # Direct Cashu P2PK (NUT-11/60/61) & Cashu -> Lightning melt
    ├── scruple_ecash.rs     # Scruple SIP-0002 eCash (P2PK or bearer scashA... token)
    ├── scruple_onchain.rs   # Scruple L1 On-Chain SQIsign payment (min 5,000 grains dust floor)
    ├── payto.rs             # Multi-asset NIP-A3 payto targets (kind 10133)
    └── pay_later.rs         # Marketplace Pay Later / Request Invoice (Kind-16 Type-1)
```

### Core Safety Invariants
1. **No cross-asset arithmetic**: `PaymentTarget` carries an explicit `asset: PaymentAsset` (`BtcSats` or `ScrupleGrains`). `evaluate_available_rails(&target)` filters enabled rails strictly to the matching asset (plus NIP-A3 `payto` and optional `pay_later`).
2. **Strict BOLT11 validation**: Lightning payments validate mainnet/network, expiry margin, and exact satoshi amount via `utils::bolt11::validate_invoice` before execution.
3. **`Ambiguous` never auto-retries**: Uncertain transport outcomes (`CoordinatorPayOutcome::Ambiguous`) halt without retrying or falling back to another wallet, preventing double spends.
4. **Forward-compatible rail preferences**: `PaymentPreferences.enabled_rails` and `spend_priority` persist rail IDs as strings (`Vec<String>`) in encrypted NIP-78 `UserPrefsBlob` and filter via `is_rail_supported_in_build()` only at evaluation/render time, preserving user choices across `playstore` and full builds.

---

## 3. Scruple (`XSL` / `℈`) Dual-Layer Wallet Architecture

Scruple is `nostr.blue`'s first supported altcoin (`1 XSL = 100,000,000 grains`) and is **strictly opt-in** (not in the default 8 primary sidebar slots, not in default Fast Pass, `auto_load = false` by default, gated behind an explicit non-custodial disclaimer modal `Terms::ScrupleWallet`).

### Crate Layering
- **`crates/protocol/src/nips/scruple_tips.rs`** (compiled into **all** builds, including `playstore`): zero-wallet-dependency Bech32m L1 address validation (`xsl1p...` / `xsl1z...`), lossless `grains`/`XSL` formatting, `kind:10022` / `kind:9322` parsing and builders, and offline SIP-0002 `TokenV1` (`scashA...`) decoding with context-binding & commitment (`cm`) verification.
- **`crates/scruple/` (`nostrblue-scruple`, feature `scruple`)**: cross-platform async wallet engine (Web WASM + Desktop + FOSS Android) providing:
  - **SIP-0002 Post-Quantum Federated eCash**: Winterfell STARK balance proofs, ML-DSA-65 BFT mint verification, deterministic `scruple-ecash-hd-v1` note recovery, P2PK SQIsign locks, soft balance caps, and pending-operation crash recovery.
  - **Scruple On-Chain L1 HD Wallet**: `scruple-hd-v1` SQIsign signing, `scruple-electrum` HTTP JSON-RPC client, FSS-RBF fee bumping, UTXO coin control (freeze/unfreeze), double-spend proof monitoring, and merchant txid verification (`verify_payment_to_address`).
  - **1-Click L1 ↔ eCash Bridge**: deposit (mint quote + L1 broadcast) and withdraw (eCash melt → L1 address with `Batched` or `Immediate` speed).
  - **Encrypted Storage Envelope**: XChaCha20-Poly1305 AEAD encrypted blobs scoped per account (`scruple_ecash_v1::<pk>`, `scruple_l1_v1::<pk>`).
- **`crates/scruple-prover-wasm/` + `src/js/scruple-prover-worker.js`**: lazy-loaded Web Worker STARK prover built separately into `public/scruple-prover/` (`./scripts/build-scruple-prover.sh`) so Winterfell prover code stays completely out of the main `nostrblue` WASM bundle. Native targets (`scruple_native`) prove directly on a background thread via `NativeStarkProver`.
- **`src/stores/scruple/`**: Dioxus `GlobalStore` (`SCRUPLE_WALLET`), `GlobalEntityStore` (`SCRUPLE_TIP_CONFIG_CACHE`), single-flight operation gate, platform HTTP/Tor transport (with optional per-federation CORS proxy URL on Web WASM for mints lacking CORS headers), background sync/tip-claim monitors, and logout/account-switch cleanup.
- **`src/routes/scruple_wallet.rs` + `src/components/scruple/`**: `/scruplewallet?:tab` unified balance hero with `eCash`, `On-Chain L1`, `Bridge`, and `Tips` tabs.

---

## 4. Nostr Scruple Tips (`kind:10022` & `kind:9322`)

Documented in the in-app Community NIP registry (`community-scruple-tips` at `assets/docs/nips/community_scruple_tips.md`):

- **`kind:10022` (Replaceable Tip Configuration)**: advertises the recipient's active 83-byte SQIsign receiving key (`pubkey`), historical rotated keys (`pubkey_prev`), accepted SIP-0002 federations (`mint` tags), and preferred tip relays (`relay` tags).
- **`kind:9322` (Scruple Tip Event)**: carries a P2PK-locked `scashA...` token bound to recipient/event context.
- **Feed Aggregation & Notifications**: `services::aggregation` fetches `kind:9322` alongside `kind:9735` Lightning zaps, verifies tokens offline via `parse_tip_event` (never trusting unverified tags), deduplicates by note commitment `cm`, and tracks `scruple_tips` / `scruple_tip_grains` separately from `zap_sats` (zero mixing of sats and grains). `NoteCard` renders a compact teal Scruple tally chip only when `scruple_tip_grains > 0`.
- **Inline Token Cards**: `ContentToken::ScrupleToken` renders `scashA...` tokens across notes/DMs with offline amount/lock inspection on all builds and 1-click claim when `feature = "scruple"` is enabled.
- **Multi-Asset `ZapModal`**: surfaces a `℈ Scruple` tab beside `⚡ Lightning` whenever the recipient publishes `kind:10022` or a NIP-A3 `"scruple"` L1 target.

---

## 5. Multi-Asset Marketplace Settlement (`market-spec`)

- **Listings & Shipping**: Kind `30402` products and Kind `30406` shipping options support `XSL` and `grains` alongside `sats`, `BTC`, and fiat currencies.
- **Cart & Checkout Partitioning**: `CART_TOTAL_SATS` and `CART_TOTAL_GRAINS` are tracked independently. Checkout partitions strictly by `(merchant_pubkey, PaymentAsset)` — mixed Bitcoin + Scruple carts prompt the buyer to check out one currency batch at a time without ever converting BTC ↔ XSL.
- **Kind-16 Type-2 Multi-Option Payment Requests**: `ShopOrder.payment_options` preserves all `["payment", ...]` tags (e.g., simultaneous `["payment", "scruple", "ecash", "<fed_id>:<sqisign_pk>"]` and `["payment", "scruple", "onchain", "<xsl1p...>"]`).
- **Kind-17 4-Element Receipts**: Scruple receipts emit `["payment", "scruple", "ecash"|"onchain", "<scashA...|txid>"]` and `["amount", "<grains>", "grains"]`.
- **Merchant Settlement**: Seller order details offer 1-click **"Send My Scruple Payment Options (eCash + L1)"**, 1-click **"Claim Scruple eCash Token"**, and 1-click **"Verify L1 Payment on Electrum"**.

---

## 6. Build Variant & Google Play (`playstore`) Boundaries

| Capability | `web` / `desktop` / `mobile` (FOSS APK) | `playstore` (Google Play AAB) |
|---|---|---|
| Cashu (`cashu` / `cashu_native`) | Enabled | **Compiled out** |
| Scruple (`scruple` / `scruple_native`) | Enabled (opt-in) | **Compiled out** (zero `nostrblue-scruple`, `scruple-cash-*`, `winterfell`, `sqisign`, `fips204`) |
| Mostro P2P (`mostro`) | Enabled | **Compiled out** |
| External payment URI `href`s (`external_payment_uris`) | Enabled (`lightning:`, `bitcoin:`, `cashu:`, `payto:`, `scruple:`, `scash:`) | **Compiled out** (NWC + QR/Copy only; enforced by `tests/source_hygiene.rs` Rule 15 & `scripts/verify-android-variants.sh`) |
| Offline feed/token/order display | Full | Read-only offline parsing (`nostrblue-protocol`), NIP-A3 L1 QR/Copy + manual txid, Pay Later |

---

## 7. Extending with Future Coins or Rails

1. Claim a non-overlapping derivation path and `PaymentRailSpec` in `crates/protocol/src/wallet_keys.rs`.
2. Add a variant to `PaymentAsset` (`src/services/payments/asset.rs`) if introducing a new settlement asset, keeping totals strictly segregated.
3. Isolate wallet/signing cryptography in a dedicated workspace crate behind an opt-in Cargo feature that stays **OFF** on `playstore` (add forbidden crate checks to `scripts/verify-android-variants.sh`).
4. Implement a rail module in `src/services/payments/rails/<rail>.rs` and dispatch it in `coordinator.rs`, preserving `Ambiguous` no-auto-retry safety and pre-send validation.
5. Gate any new external OS URI scheme behind `#[cfg(feature = "external_payment_uris")]` and register the scheme in `tests/source_hygiene.rs` (Rule 15) and `android/flavors/mobile/manifest-queries.xml`.
