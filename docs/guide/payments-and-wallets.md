# Payments, Wallets & Multi-Asset Architecture Guide

Authoritative guide for `nostr.blue`'s unified BIP-39 Funding Key, multi-asset payment coordinator, Cashu eCash, NWC/Lightning, Scruple (`XSL` / `℈`) dual-layer wallet, Bitcoin Cash (`BCH`) BIP-44 L1 wallet & NBIP-05 tipping, `market-spec` multi-asset Marketplace settlement, and Google Play (`playstore`) build isolation.

---

## 1. Unified 24-Word Post-Quantum BIP-39 Funding Key

`nostr.blue` stores **one per-account BIP-39 Funds Recovery Phrase** (`funds_mnemonic`) in platform secure storage (`crates/core/src/stores/onboarding_keys.rs`, re-exported at `src/stores/onboarding.rs`), completely separate from the user's Nostr identity (`nsec` / NIP-49 `ncryptsec` Cloud Backup).

- **Default schema (`FUNDS_SCHEMA_V3 = 3`)**: New funding phrases generate **24 words (256-bit entropy)** so post-quantum wallets (SQIsign Round-3 Level 1, BLAKE3 eCash seeds) and classical wallets share a single high-entropy recovery phrase.
- **Backward compatibility**: Imported legacy 12-word phrases (`FUNDS_SCHEMA_V2 = 2`) remain valid for Cashu, Bitcoin Cash (`m/44'/145'/0'`), and Mostro P2P. Upgrading 12 words → 24 words automatically archives the prior 12-word phrase in `legacy_bch_mnemonics` (per-account secure storage + encrypted `UserPrefsBlob`) so `/bchwallet` offers a 1-click sweep of any funds remaining on the old phrase. Attempting to initialize the Scruple wallet on a 12-word phrase enters `ScrupleWalletStatus::Needs24WordUpgrade` and offers either upgrading the unified phrase to 24 words or provisioning an isolated 24-word standalone Scruple recovery phrase (preserving any active Mostro trade identity by default).
- **Schema-monotonic sync**: `UserPrefsBlob` (encrypted NIP-78 `kind 30078`) never downgrades a device's `funds_schema_version` (`max(local, remote)`).
- **Deterministic non-overlapping derivation registry (`crates/protocol/src/wallet_keys.rs`)**:
  - Cashu NUT-13 seed: `BIP-39 seed (NUT-13)` (`mnemonic.to_seed("")`)
  - Cashu NIP-60/61 P2PK receiving key: `m/44'/1237'/17375'/0/0` (`wallet_keys::derive_nostr_hd_key`, zero `nostr/nip06` dep)
  - Mostro P2P trade/order keys: `m/44'/1237'/38383'/0/{index}` (`wallet_keys::derive_nostr_hd_key`, zero `nostr/nip06` dep)
  - Bitcoin Cash L1 HD (BIP-44 P2PKH): `m/44'/145'/0'/{0|1}/{index}` (external receive `0`, internal change `1`)
  - Scruple On-Chain L1 HD (SQIsign): `scruple-hd-v1` (even = receive, odd = change)
  - Scruple SIP-0002 eCash HD + P2PK: `scruple-ecash-hd-v1` (account 2 P2PK)

> **Rule**: Never change or reuse an active derivation path. New self-custodial assets must claim a distinct non-overlapping domain/SLIP-44 path in `crates/protocol/src/wallet_keys.rs`.

---

## 2. Multi-Asset Payment Coordinator, Lazy Sidecars & Modular Rails

`crates/core/src/services/payments/` defines the asset-neutral types (`asset.rs`, `coordinator.rs` with `PaymentCoordinatorBackend`, `lightning_dispatch.rs`, `lightning_rails.rs`) plus `btc_price`, `lnurl`, and `yadio`; `crates/wallets-ui/src/services/payments/rails/` owns the self-custodial wallet rails (`cashu`, `spark`, `scruple_ecash`, `scruple_onchain`, `bch_onchain` — 100% excluded from `playstore`); and `src/services/payments/` orchestrates them alongside Play-Store-safe rails (`lightning`, `payto`, `pay_later`) wired at boot via `src/lifecycle_wiring.rs`. Bitcoin satoshis and altcoin minor units are separated strictly at the type level so assets are never mixed or silently converted.

**Web Worker sidecar boundary (all 4 self-custodial wallets)**: Because browser NIP-07 extensions (`window.nostr`) cannot run inside Web Workers, on Web WASM (`target_arch = "wasm32"`) the **main thread** (`crates/wallets-ui`) handles Nostr event signing, NIP-44 encryption, NIP-60/61/NBIP-05/tip relay subscriptions, pure-Rust `nostrblue-protocol` offline codecs (`bolt12`, `cashu_req`, `cashu_ur`, `cashu_types`, `bch_tips`, `bch_uri`, `scruple_tips`), and reactive Dioxus signals, while each wallet's heavy cryptography, mint/Electrum/Spark network clients, and Worker-scoped IndexedDB run lazily inside a dedicated Web Worker (`public/{cashu,scruple,spark,bch}-worker.js` + `public/{cashu,scruple,spark,bch}-sdk/` built from `crates/{cashu,scruple,spark,bch}-wasm`). Native builds (`desktop`, `mobile`) link `nostrblue-cashu-engine`, `nostrblue-scruple`, `nostrblue-spark`, and `nostrblue-bch` in-process via `*_native` features.

```text
crates/core/src/services/payments/      # asset.rs, coordinator.rs, lightning_dispatch.rs, lightning_rails.rs, btc_price.rs, lnurl.rs, yadio.rs
crates/wallets-ui/src/services/payments/rails/  # (excluded from `playstore`)
├── cashu.rs             # Direct Cashu P2PK (NUT-11/60/61) & Cashu -> Lightning melt
├── spark.rs             # Self-custodial Spark Bitcoin Lightning
├── scruple_ecash.rs     # Scruple SIP-0002 eCash (P2PK or bearer scashA... token)
├── scruple_onchain.rs   # Scruple L1 On-Chain SQIsign payment (min 5,000 grains dust floor)
└── bch_onchain.rs       # Bitcoin Cash L1 BIP-44 P2PKH payment (546 sat dust floor)
src/services/payments/
├── coordinator.rs       # Thin orchestrator: evaluate_available_rails() & pay_via_rail()
└── rails/               # payto.rs (NIP-A3), pay_later.rs (Kind-16), plus re-exports
```

### Core Safety Invariants
1. **No cross-asset arithmetic**: `PaymentTarget` carries an explicit `asset: PaymentAsset` (`BtcSats`, `ScrupleGrains`, or `BchSats`). `evaluate_available_rails(&target)` filters enabled rails strictly to the matching asset (plus NIP-A3 `payto` and optional `pay_later`).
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
- **`crates/scruple-wasm/` + `src/js/scruple-worker.js`**: unified lazy-loaded Web Worker bundling the full `nostrblue-scruple` SDK (`sqisign`, `fips204`, `scruple-cash-core`, HD/L1/eCash logic) alongside the Winterfell FRI STARK prover into `public/scruple-sdk/` (`./scripts/build-scruple-wasm.sh`) so zero Scruple/post-quantum crypto enters the main `nostrblue` WASM bundle. Native targets (`scruple_native`) call `nostrblue-scruple` in-process and prove on a background thread via `NativeStarkProver`.
- **`crates/wallets-ui/src/stores/scruple/`** (re-exported at `src/stores/scruple/`): Dioxus `GlobalStore` (`SCRUPLE_WALLET`), `GlobalEntityStore` (`SCRUPLE_TIP_CONFIG_CACHE`), single-flight operation gate, platform HTTP/Tor transport (with optional per-federation CORS proxy URL on Web WASM for mints lacking CORS headers), background sync/tip-claim monitors, and logout/account-switch cleanup.
- **`crates/wallets-ui/src/routes/scruple_wallet.rs` + `crates/wallets-ui/src/components/scruple/`**: `/scruplewallet?:tab` unified balance hero with `eCash`, `On-Chain L1`, `Bridge`, and `Tips` tabs.

---

## 4. Nostr Scruple Tips (`kind:10022` & `kind:9322`)

Documented in the in-app Community NIP registry (`community-scruple-tips` at `assets/docs/nips/community_scruple_tips.md`):

- **`kind:10022` (Replaceable Tip Configuration)**: advertises the recipient's active 83-byte SQIsign receiving key (`pubkey`), historical rotated keys (`pubkey_prev`), accepted SIP-0002 federations (`mint` tags), and preferred tip relays (`relay` tags).
- **`kind:9322` (Scruple Tip Event)**: carries a P2PK-locked `scashA...` token bound to recipient/event context.
- **Feed Aggregation & Notifications**: `services::aggregation` fetches `kind:9322` alongside `kind:9735` Lightning zaps, verifies tokens offline via `parse_tip_event` (never trusting unverified tags), deduplicates by note commitment `cm`, and tracks `scruple_tips` / `scruple_tip_grains` separately from `zap_sats` (zero mixing of sats and grains). `NoteCard` renders a compact teal Scruple tally chip only when `scruple_tip_grains > 0`.
- **Inline Token Cards**: `ContentToken::ScrupleToken` renders `scashA...` tokens across notes/DMs with offline amount/lock inspection on all builds and 1-click claim when `feature = "scruple"` is enabled.
- **Multi-Asset `ZapModal`**: surfaces a `℈ Scruple` tab beside `⚡ Lightning` whenever the recipient publishes `kind:10022` or a NIP-A3 `"scruple"` L1 target.

---

## 5. Bitcoin Cash (`BCH`) Self-Custodial Wallet & NBIP-05 Tipping

Bitcoin Cash (`/bchwallet`) is an **opt-in**, self-custodial BIP-44 L1 wallet (`m/44'/145'/0'/{0|1}/{i}`) rooted in the unified Funding Key (gated behind `Terms::BchWallet`, excluded from `playstore`):

### Crate Layering
- **`crates/protocol/src/nips/{bch_tips.rs,bch_uri.rs}`** (compiled into **all** builds, including `playstore`): zero-wallet-dependency CashAddr 40-bit polymod codec/validator (P2PKH / P2SH20 / P2SH32 / token-aware, rejecting `ecash:` and Base58), lossless integer sat/BCH formatting, BIP-21 `bitcoincash:` URI parser/formatter, Base58Check WIF & local CashStamp QR URL classifier, and NBIP-05 `kind:9323` + legacy `kind:9735` `#bch-tip` / `kind:30078` / `kind:0` codecs.
- **`crates/bch/` (`nostrblue-bch`, `bch_native`) + `crates/bch-wasm/` (`public/bch-sdk/` + `src/js/bch-worker.js`)**: cross-platform async wallet engine (in-process on native Desktop/FOSS Android; lazy Web Worker on Web WASM so `nostrblue-bch` never enters main WASM) providing:
  - Standard BIP-44 (`m/44'/145'/0'/{0|1}/{i}`) derivation, BIP-143 `SIGHASH_ALL | SIGHASH_FORKID` (`0x41`) + Low-S DER ECDSA signing, and lossless raw-tx hex parsing (`u64` satoshis, never `f64`).
  - Defense-in-depth CashTokens quarantine (`token_data` AND `scriptPubKey[0] == 0xef`), write-ahead pending spend locks + synthetic 0-conf change materialization for rapid chained sends, byte-accurate multi-input fees, `Send Max`, 1-click UTXO consolidation, and compressed/uncompressed WIF + external mnemonic (`coin 145'` & legacy `coin 0'`) sweepers.
  - Electrum Cash / Fulcrum JSON-RPC 1.4/1.5 client with post-fork block `792,772` SHA256d checkpoint verification, 0-conf DSProof detection, SPV Merkle inclusion verification, and ChaCha20-Poly1305 AEAD (`NBB1`) encrypted local persistence.
- **`crates/wallets-ui/src/stores/bch/`** (re-exported at `src/stores/bch/`): field-granular Dioxus `GlobalStore` (`BCH_WALLET`), `GlobalEntityStore` (`BCH_ADDRESS_CACHE`), persistent multiplexed Fulcrum WSS transport (`web_sys::WebSocket` on WASM, `tokio-tungstenite` + Tor/SOCKS5h on native), 3-layer CashAddr discovery & interop publishing (`kind:10133` + toggleable legacy `kind:30078` & safe read-modify-write `kind:0.bch_address`), fail-closed Fulcrum tip verifier deduplicated strictly by `(txid, vout)`, and legacy encrypted `kind:30078` tip-wallet sweeper with tombstone protection.
- **`crates/wallets-ui/src/routes/bch_wallet.rs` + `crates/wallets-ui/src/components/bch/`**: `/bchwallet?:tab` balance hero, in-flight broadcast recovery strip, and `Home` / `Transfer` / `Activity` / `Settings` tabs plus local camera QR scanner.
- **NBIP-05 Specification (`assets/docs/nips/nbip_05.md`)**: canonical `kind:9323` tip receipts + best-effort silent legacy `kind:9735` `#bch-tip` interop, deduplicated by `(txid, vout)` without contaminating Lightning `zap_amount_sats` or `user_zapped`, verifying actual on-chain paid satoshis (supporting external fee-taking clients) and rejecting spoofed or DSProof-flagged tips fail-closed.

---

## 6. Multi-Asset Marketplace Settlement (`market-spec`)

- **Listings & Shipping**: Kind `30402` products and Kind `30406` shipping options support `BCH`, `bch-sat`, `XSL`, and `grains` alongside `sats`, `BTC`, and fiat currencies.
- **Cart & Checkout Partitioning**: `CART_TOTAL_SATS`, `CART_TOTAL_GRAINS`, and `CART_TOTAL_BCH_SATS` are tracked independently. Checkout partitions strictly by `(merchant_pubkey, PaymentAsset)` — mixed multi-currency carts prompt the buyer to check out one currency batch at a time without ever cross-converting crypto assets. Fiat-priced listings can optionally settle in BCH using a locked live `BCH_PRICES` quote when the merchant publishes a CashAddr.
- **Kind-16 Type-2 Multi-Option Payment Requests**: `ShopOrder.payment_options` preserves all `["payment", ...]` tags (e.g., `["payment", "bch", "onchain", "bitcoincash:q..."]`, `["payment", "scruple", "ecash", "<fed_id>:<sqisign_pk>"]`, and `["payment", "scruple", "onchain", "<xsl1p...>"]`).
- **Kind-17 4-Element Receipts**: BCH receipts emit `["payment", "bch", "onchain", "<txid>"]` and `["amount", "<sats>", "bch-sat"]`; Scruple receipts emit `["payment", "scruple", "ecash"|"onchain", "<scashA...|txid>"]` and `["amount", "<grains>", "grains"]`.
- **Merchant Settlement**: Seller order details offer 1-click **"Send My BCH Payment Address (Fresh HD Receive)"**, 1-click **"Verify BCH Payment on Fulcrum"** (with red DSProof danger banner, shortfall detection, and SPV Merkle confirmation badge), plus 1-click Scruple payment options, eCash claiming, and L1 verification.

---

## 7. Build Variant & Google Play (`playstore`) Boundaries

| Capability | `web` / `desktop` / `mobile` (FOSS APK) | `playstore` (Google Play AAB) |
|---|---|---|
| Cashu (`cashu` / `cashu_native`) | Enabled (`crates/cashu-engine` native / lazy `crates/cashu-wasm` on Web) | **Compiled out** (zero `nostrblue-cashu-engine`, `cdk`, `cdk-common`, `cdk-redb`) |
| Spark Lightning (`spark` / `spark_native`) | Enabled (opt-in, `/sparkwallet`) | **Compiled out** (zero `nostrblue-spark` or `/sparkwallet`) |
| Bitcoin Cash (`bch` / `bch_native`) | Enabled (opt-in) | **Compiled out** (zero `nostrblue-bch`, `/bchwallet`, or Fulcrum signing) |
| Scruple (`scruple` / `scruple_native`) | Enabled (opt-in) | **Compiled out** (zero `nostrblue-scruple`, `scruple-cash-*`, `winterfell`, `sqisign`, `fips204`) |
| Mostro P2P (`mostro`) | Enabled | **Compiled out** |
| External payment URI `href`s (`external_payment_uris`) | Enabled (`lightning:`, `bitcoin:`, `bitcoincash:`, `cashu:`, `payto:`, `scruple:`, `scash:`, `scruple-ecash:`, `spark:`) | **Compiled out** (NWC + QR/Copy only; enforced by `tests/source_hygiene.rs` Rule 15 & `scripts/verify-android-variants.sh`) |
| Offline feed/token/order display | Full | Read-only offline parsing (`nostrblue-protocol`), dynamic CashAddr/L1 QR/Copy + manual txid, Profile CashAddr editing, Pay Later |

---

## 8. Extending with Future Coins or Rails

1. Claim a non-overlapping derivation path and `PaymentRailSpec` in `crates/protocol/src/wallet_keys.rs`.
2. Add a variant to `PaymentAsset` (`src/services/payments/asset.rs`) if introducing a new settlement asset, keeping totals strictly segregated.
3. Isolate wallet/signing cryptography in a dedicated workspace crate behind an opt-in Cargo feature that stays **OFF** on `playstore` (add forbidden crate checks to `scripts/verify-android-variants.sh`).
4. Implement a rail module in `src/services/payments/rails/<rail>.rs` and dispatch it in `coordinator.rs`, preserving `Ambiguous` no-auto-retry safety and pre-send validation.
5. Gate any new external OS URI scheme behind `#[cfg(feature = "external_payment_uris")]` and register the scheme in `tests/source_hygiene.rs` (Rule 15) and `android/flavors/mobile/manifest-queries.xml`.
