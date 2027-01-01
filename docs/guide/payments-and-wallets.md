# Payments, Wallets & Multi-Asset Architecture Guide

Authoritative guide for `nostr.blue`'s unified `/wallet` multi-currency hub, 24-word BIP-39 Funding Key, multi-asset `PaymentCoordinator`, grouped Bitcoin providers (**Dual On-Chain BTC L1 [BIP-84 Native SegWit default + NIP-BC Taproot]**, **Spark Lightning**, **Cashu eCash**, **NWC NIP-47**, **CLINK Offers & Debits**), **NIP-B1 BOLT12 Offers & Zaps**, **NIP-BC On-Chain Zaps**, Quick-Zap / `NONZAP`, Bitcoin Cash (`BCH`) BIP-44 L1 wallet & NBIP-05 tipping, Scruple (`XSL` / `℈`) dual-layer post-quantum wallet, `market-spec` Marketplace settlement, and Google Play (`playstore`) build isolation.

> **Developer & Agent API Reference**: Looking for exact Rust types, module paths, crate/feature matrices, and copy-paste adoption recipes? Open [`docs/guide/wallet-api-reference.md`](wallet-api-reference.md).

---

## 1. Unified `/wallet` Multi-Currency Hub (FOSS Builds)

`/wallet` (`Route::WalletHub { asset, wallet, tab, uri }`, compiled strictly on FOSS builds where `any(feature = "cashu", feature = "scruple", feature = "bch", feature = "btc", feature = "spark")`) unifies every supported currency and Bitcoin transfer rail inside one persistent, lazy-loaded workspace (`crates/wallets-ui/src/routes/wallet_hub/`, deferred in `wasm-split` `module = "wallets"`):

- **Persistent Header & Currency Switcher**: Single `52px` frosted sticky bar (`has_custom_mobile_header`) with **Privacy Eye** (`hide_wallet_balances` across all heroes/lists), **Universal QR Scanner** (`UniversalWalletQrModal` + animated Cashu `ur:bytes` + smart clipboard paste + `zeroize` on drop for WIF keys), **Sync All**, **+ Add / Connect Wallet** (`AddWalletSheet`), and **Payments Settings** shortcut — above a fixed-Y currency switcher (`Overview` · `Bitcoin` · `Bitcoin Cash` · `Scruple`).
- **Portfolio Overview (`?asset=all`, default)**:
  - Sums fiat valuation strictly across FX-priced balance-bearing assets (**BTC** = `On-Chain BTC (Funding Key + NIP-BC) + Spark + Cashu + NWC`, plus **BCH** via `btc_price`), surfacing non-FX **Scruple** separately (`+ X XSL`) and labeling spend-only **CLINK Debits** as `"Spend-only · Remote balance"` (never inflating portfolio totals).
  - Paints frame-0 cached balances immediately from per-pubkey `CACHED_WALLET_BALANCES` (`wallet_balances_v1/{pubkey}`, never overwritten with `0` on transient sync failure) while engines hydrate lazily.
  - Exposes tap-to-cycle hero display (`Fiat → Sats → BTC`), pure-Tailwind proportional allocation bar, 24-word Funding Key Health pill, `UnifiedAttentionStrip` (DSProofs → unclaimed Spark deposits → stranded/unsent tips → sync warnings), optional `wallet_hub_default_view = "last"` & `wallet_hub_hide_empty` toggles, grouped asset cards, and `UnifiedActivityFeed` with slide-over `TxReceiptSheet`.
- **Grouped Bitcoin Hub (`?asset=btc`)**:
  - Groups all Bitcoin transfer providers under one top-level currency (`All BTC` · `On-Chain` · `Spark` · `Cashu` · `NWC` · `CLINK` · `Move`).
  - **Quick Bitcoin Send**: `WalletContactPicker` (autocomplete across cached Nostr contacts resolving `clink_offer`, `bolt12_offer`, `lud16`, and deterministic NIP-BC Taproot addresses) + universal destination input (`noffer1…`, `lno1…`, `lnbc1…`, `user@domain`, `lnurl1…`, `bitcoin:` BIP-321, `bc1q…`/`bc1p…`, `sp1…`, `cashuB…`, `creqA…`).
  - **Quick Bitcoin Receive**: Single QR card with a beneath-QR transfer-type switcher (`On-Chain` [obeys active Funding Key SegWit / NIP-BC mode, defaulting to a fresh unused BIP-84 `bc1q…`] · `Spark` · `Cashu` · `NWC` · `CLINK Offer`).
  - **Internal BTC Move (`?asset=btc&wallet=move`)**: Crash-safe 1-flow transfer across `NIP-BC Taproot → Funding Key SegWit` (1-click sweep), `On-Chain ↔ Spark / Cashu`, `Spark ↔ Cashu ↔ NWC`, and `CLINK Debit → Spark/Cashu/NWC`. Destination Cashu deposits use `cashu::create_mint_quote` (persisted in `PENDING_MINT_QUOTES` + NIP-60 kind `7374` before paying), validate the generated BOLT11 via `validate_invoice`, require `PreSendReviewModal`, and lock retry without fallback on `Ambiguous`.
- **Legacy Standalone Route Redirects**: Former standalone routes (`/cashuwallet`, `/sparkwallet?:tab`, `/bchwallet?:tab`, `/scruplewallet?:tab&:uri`) are retired into query-preserving redirects in `src/routes/redirects.rs` targeting `/wallet?asset=...&wallet=...&tab=...&uri=...`, and legacy sidebar/Fast Pass IDs (`"wallet"`, `"cashu"`, `"spark_wallet"`, `"bch_wallet"`, `"scruple_wallet"`) automatically migrate to `SidebarItem::WalletHub` (`"wallet_hub"`).
- **Cross-Platform Deep Links**: `/open?:uri` (`ProtocolOpen`, wired to PWA `web+nostr:`, Android intents, and Linux Desktop single-instance forwarding) automatically redirects CLINK (`noffer1…`/`ndebit1…`) payloads to `/wallet?uri=…`, which classifies them via `nostrblue_protocol::wallet_uri::classify_universal_input`.

---

## 2. Unified 24-Word Post-Quantum BIP-39 Funding Key

`nostr.blue` stores **one per-account BIP-39 Funds Recovery Phrase** (`funds_mnemonic`) in platform secure storage (`crates/core/src/stores/onboarding_keys.rs`, re-exported at `src/stores/onboarding.rs`), completely separate from the user's Nostr identity (`nsec` / NIP-49 `ncryptsec` Cloud Backup).

- **Default schema (`FUNDS_SCHEMA_V3 = 3`)**: New funding phrases generate **24 words (256-bit entropy)** so post-quantum wallets (SQIsign Round-3 Level 1, BLAKE3 eCash seeds) and classical wallets share a single high-entropy recovery phrase.
- **Backward compatibility**: Imported legacy 12-word phrases (`FUNDS_SCHEMA_V2 = 2`) remain valid for BTC L1 (`m/84'/0'/0'`), Cashu, Spark, Bitcoin Cash (`m/44'/145'/0'`), and Mostro P2P. Upgrading 12 words → 24 words automatically archives the prior 12-word phrase in `legacy_bch_mnemonics` and `legacy_btc_mnemonics` (per-account secure storage + encrypted `UserPrefsBlob`) so both BCH and BTC L1 can sweep remaining funds. Attempting to initialize Scruple on a 12-word phrase enters `ScrupleWalletStatus::Needs24WordUpgrade` and offers either upgrading the unified phrase or provisioning a standalone 24-word Scruple phrase.
- **Schema-monotonic sync**: `UserPrefsBlob` (encrypted NIP-78 `kind 30078`) never downgrades a device's `funds_schema_version` (`max(local, remote)`).
- **Deterministic non-overlapping derivation registry (`crates/protocol/src/wallet_keys.rs`)**:
  - Bitcoin L1 Funding Key Native SegWit v0 (BIP-84 P2WPKH, `bc1q…`): `m/84'/0'/0'/{0|1}/{index}` (external receive `0`, internal change `1`; **intentionally excludes Taproot / BIP-86** so unspent Funding Key pubkeys remain HASH160-hidden)
  - Cashu NUT-13 seed: `BIP-39 seed (NUT-13)` (`mnemonic.to_seed("")`)
  - Cashu NIP-60/61 P2PK receiving key: `m/44'/1237'/17375'/0/0` (`wallet_keys::derive_nostr_hd_key`, zero `nostr/nip06` dep)
  - Mostro P2P trade/order keys: `m/44'/1237'/38383'/0/{index}` (`wallet_keys::derive_nostr_hd_key`)
  - Spark Bitcoin Lightning HD: `m/8797555'/1'/...` (or standalone imported mnemonic)
  - Bitcoin Cash L1 HD (BIP-44 P2PKH): `m/44'/145'/0'/{0|1}/{index}` (external receive `0`, internal change `1`)
  - Scruple On-Chain L1 HD (SQIsign): `scruple-hd-v1` (even = receive, odd = change)
  - Scruple SIP-0002 eCash HD + P2PK: `scruple-ecash-hd-v1` (account 2 P2PK)

> **Rule**: Never change or reuse an active derivation path. New self-custodial assets must claim a distinct non-overlapping domain/SLIP-44 path in `crates/protocol/src/wallet_keys.rs`.

---

## 3. Multi-Asset Payment Coordinator, Lazy Sidecars & Modular Rails

`crates/core/src/services/payments/` defines the asset-neutral types (`asset.rs`, `coordinator.rs` with `PaymentCoordinatorBackend`, `lightning_dispatch.rs`, `lightning_rails.rs`) plus `btc_price`, `lnurl`, and `yadio`; `crates/wallets-ui/src/services/payments/rails/` owns the self-custodial wallet rails (`btc_onchain`, `cashu`, `spark`, `scruple_ecash`, `scruple_onchain`, `bch_onchain` — 100% excluded from `playstore`); and `src/services/payments/` orchestrates them alongside `lightning` (NWC incl. BOLT12, FOSS-only CLINK Debit, WebLN, External QR), `payto`, and `pay_later` wired at boot via `src/lifecycle_wiring.rs`.

**Web Worker sidecar boundary (all 5 self-custodial wallets)**: Because browser NIP-07 extensions (`window.nostr`) cannot run inside Web Workers, on Web WASM (`target_arch = "wasm32"`) the **main thread** (`crates/wallets-ui`) handles Nostr event signing, NIP-44 encryption, NIP-60/61/NIP-B1/NIP-BC/NBIP-05/tip relay subscriptions, pure-Rust `nostrblue-protocol` offline codecs (`clink`, `wallet_uri`, `bolt12`, `nip_b1`, `nip_bc`, `cashu_req`, `cashu_ur`, `cashu_types`, `bch_tips`, `bch_uri`, `spark_uri`, `scruple_tips`, `scruple_uri`), and reactive Dioxus signals, while each wallet's heavy cryptography, mint/Electrum/Esplora/Spark network clients, and Worker-scoped IndexedDB run lazily inside a dedicated Web Worker (`public/{cashu,btc,scruple,spark,bch}-worker.js` + `public/{cashu,btc,scruple,spark,bch}-sdk/` built from `crates/{cashu,btc,scruple,spark,bch}-wasm`). Native builds (`desktop`, `mobile`) link `nostrblue-cashu-engine`, `nostrblue-btc`, `nostrblue-scruple`, `nostrblue-spark`, and `nostrblue-bch` in-process via `*_native` features.

```text
crates/core/src/services/payments/      # asset.rs, coordinator.rs, lightning_dispatch.rs, lightning_rails.rs (NWC, CLINK Debit, WebLN, QR), btc_price.rs, lnurl.rs, yadio.rs
crates/wallets-ui/src/services/payments/rails/  # (excluded from `playstore`)
├── btc_onchain.rs       # Dual BTC L1 (`btc_onchain_funding` BIP-84 SegWit default + `btc_onchain_nipbc` Taproot)
├── cashu.rs             # Direct Cashu P2PK (NUT-11/60/61) & Cashu -> Lightning melt (BOLT11 + NUT-25 BOLT12)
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
2. **Strict BOLT11 validation**: Lightning payments validate signature, network, expiry margin, and exact satoshi amount via `utils::bolt11::validate_invoice` before execution.
3. **`Ambiguous` never auto-retries**: Uncertain transport outcomes (`CoordinatorPayOutcome::Ambiguous`, `NwcPayOutcome::Ambiguous`, `ClinkDebitPayOutcome::Ambiguous`) halt without retrying or falling back to another wallet, preventing double spends.
4. **Forward-compatible rail preferences**: `PaymentPreferences.enabled_rails` and `spend_priority` persist rail IDs as strings (`Vec<String>`) in encrypted NIP-78 `UserPrefsBlob` and filter via `is_rail_supported_in_build()` only at evaluation/render time, preserving user choices across `playstore` and full builds.

---

## 4. Bitcoin Transfer Providers (`On-Chain BTC L1`, `Spark`, `Cashu`, `NWC`, `CLINK`) & Zaps

### 4.0 Dual On-Chain Bitcoin L1 Wallet & NIP-BC (`crates/btc`, `crates/btc-wasm`, `/wallet?asset=btc&wallet=onchain`)
- **Opt-in self-custodial Bitcoin L1 engine** (gated behind `Terms::BtcOnChainWallet`, zero GPL deps, excluded from `playstore`; runs in lazy `/btc-worker.js` on Web WASM and in-process on native via `btc_native`).
- **Two switchable modes (`onchain_btc_wallet_mode` in NIP-78 `UserPrefsBlob`, defaulting to `FundingKey`)**:
  1. **Funding Key · Native SegWit (`bc1q…`, DEFAULT)**: Pure BIP-84 P2WPKH (`m/84'/0'/0'/{0|1}/{index}`, **no Taproot / no BIP-86** so unspent pubkeys stay HASH160-hidden), automatic single-use receive/change rotation, BIP-143 Low-S DER signing across every Nostr signer (`nsec`, NIP-07, NIP-46, NIP-55), spent-address reuse warnings, and `legacy_btc_mnemonics` sweep on 12→24-word upgrade. Sends standard BTC, **BIP-352 Silent Payments (`sp1…`)**, and outbound **NIP-BC On-Chain Zaps (`kind:8333`)**.
  2. **NIP-BC · Nostr-Key Taproot (`bc1p…`, SWITCHABLE)**: Deterministic BIP-341 Taproot (`Q = lift_x(P) + TapTweak(P)·G`) receiving all incoming NIP-BC On-Chain Zaps (`kind:8333`), with direct local key-path Schnorr signing (`nsec`), **Android NIP-55 `sign_psbt` delegation**, watch-only hardened BIP-174 PSBT export/import (enforcing witness UTXO + non-empty witness/scriptSig + exact `txid` binding on merge), and a **1-click Sweep (`NIP-BC Taproot → Funding Key SegWit`)**.
- **UTXO safety & privacy**: Write-ahead spend locks, 0-conf change materialization, RBF (`nSequence = 0xfffffffd`) / CPFP, fee-spike preview guard (`FEE_ABOVE_PREVIEW`), script-aware dust floors (`294` P2WPKH / `330` P2TR-P2WSH-SilentPayments / `546` P2PKH-P2SH), custom/`.onion` Esplora failover via SOCKS5h, and anti-correlation gating (never polling Esplora on boot without opt-in).
- **NIP-BC `kind:8333` verification (`OnchainZapVerifier`)**: Pure-Rust offline parsing/Taproot derivation in `crates/protocol/src/nips/nip_bc.rs` (all builds); opt-in proxy-gated Esplora verification excluding self-zaps and sender outputs, distinguishing 0-conf pending vs confirmed depth, and deduplicating by `(txid, target)` in `services::aggregation`.

### 4.1 Spark Bitcoin Lightning (`crates/spark`, `crates/spark-wasm`, `/wallet?asset=btc&wallet=spark`)
- Opt-in self-custodial Bitcoin L2 Lightning wallet (`breez-sdk-spark`, gated behind `Terms::SparkWallet`, excluded from `playstore`).
- Runs inside lazy `/spark-worker.js` on Web WASM (with 60s RPC timeout) and in-process on native (`spark_native`).
- Supports BOLT11, Lightning Addresses (including hosted Spark Lightning Address claim & `kind:0.lud16` sync), LNURL, static Spark Bech32m (`sp1…`/`spark1…`), and L1 deposits/cooperative exits. Updates `CACHED_WALLET_BALANCES` on every verified refresh.

### 4.2 Cashu eCash (`crates/cashu-engine`, `crates/cashu-wasm`, `/wallet?asset=btc&wallet=cashu`)
- Multi-mint NIP-60/61 eCash wallet backed by CDK `0.18.9` (`cdk-redb` on native; lazy `/cashu-worker.js` IndexedDB sidecar on Web; excluded from `playstore`).
- Modern 4-tab `CashuWalletWorkspace` inside `/wallet?asset=btc&wallet=cashu` (Home, Send & Receive, Activity, Settings), including Nutzap inbox, mint health, proof optimization, NUT-27 mint backup/restore, NUT-09 deterministic proof recovery, and crash-safe `PENDING_MINT_QUOTES` + kind `7374` quote persistence.

### 4.3 Nostr Wallet Connect (`NIP-47`, `crates/core/src/stores/nwc_store.rs`, `/wallet?asset=btc&wallet=nwc`)
- First-class `NwcWalletWorkspace` inside `/wallet` (FOSS) plus connection management in `/settings/payments` (all builds including `playstore`).
- Stores remote `nostr+walletconnect://` URI in `platform::secure_storage` (preserving `nwc_uri_v1/{pk}` on transient reconnect failures), enforces a 3-tier fail-closed error policy mapping uncertain timeouts strictly to `Ambiguous`, populates `NWC_INFO` (`alias`, `network`, supported NIP-47 `methods` incl. BOLT12 `pay` capability) and `CACHED_WALLET_BALANCES`, and supports BOLT11/BOLT12 Send (with `PreSendReviewModal` + `Ambiguous` retry lock), Receive (`make_invoice` + QR + `use_stale_guard` `lookup_invoice` settlement poll), and Activity (`list_transactions` with `All | Zaps | Payments` filter + `TxReceiptSheet`).

### 4.4 CLINK — Common Lightning Interface for Nostr Keys (`kind:21001` / `21002` / `21003`)
CLINK replaces centralized HTTP LNURL callbacks and shared-secret remote wallet strings with NIP-44 encrypted ephemeral Nostr events:

- **Pure-Rust Codec (`crates/protocol/src/nips/clink.rs`, ALL builds)**: Isolated from NIP-19; strictly enforces standard `Bech32` (rejecting Bech32m) for `noffer1…`, `ndebit1…`, and `nmanage1…`; encodes unsigned 4-byte BE offer prices and always emits TLV 3 (`price_type`); rejects malformed `k1` (`len != 32`); ships wire DTOs for Offers (`21001`), Debits (`21002`), and Manage (`21003`).
- **Ephemeral RPC Transport (`crates/core/src/stores/nostr_client/ephemeral.rs`)**: `ephemeral_request_response` creates a disposable `ephemeral_client` (inheriting `EphemeralAdmissionPolicy` SSRF protection + native Tor/SOCKS5 proxy), connects, opens `ReqWatcher` **before** publishing (`save_into_database(false)`), verifies reply `kind`, `pubkey == service_pubkey`, `e`/`p` tags, and signature before NIP-44 decryption, and shuts down cleanly on every exit path.
- **CLINK Offers (`noffer1…`, `kind:21001`)**:
  - Uses throwaway `Keys::generate()` per request for payer privacy and zero signer prompts.
  - `OfferInvoiceCheck` validates signature, mainnet, 60s expiry margin, non-zero whole satoshis (`msats % 1000 == 0`), exact sat match for `Fixed`/`Spontaneous`, mandatory `PreSendReviewModal` approval for `Variable`, and follows `code: 3` (`ExpiredOrMoved`) `latest` replacement at most once.
  - Payable by **any** BTC rail via `ClinkOfferPaySheet` (with bare-`noffer` QR fallback) from `/wallet`, Universal QR, inline note cards (`ContentToken::ClinkOffer` via `embed_registry` + lazy split fallback), or profile headers (`kind:0` JSON + `["clink_offer", ...]` tag dual-write and NIP-05 `.well-known/nostr.json` fallback verifying `names[name] == pubkey_hex`). Records `payment_hash → recipient_pubkey` for receipt attribution.
- **CLINK Debits (`ndebit1…`, `kind:21002`, FOSS-only)**:
  - Registers as spend-only `rail_ids::CLINK_DEBIT` in `PaymentCoordinator`, `ZapModal`, `LightningInvoicePanel`, `SettingsPayments`, and `ClinkDebitWorkspace`.
  - Authorizes payments and one-time or recurring budgets (`day` / `week` / `month`) via the user's persistent account `BlueSigner` (zero shared secrets).
  - Enforces single-use `k1` session pointer replay protection and maps post-publish timeout strictly to `Ambiguous`.

### 4.5 NIP-B1 BOLT12 Offers & Zaps (`kind:10058` / `9737` / `9736`), Quick-Zap & `NONZAP`
- **NIP-B1 (`crates/protocol/src/nips/nip_b1.rs`, `crates/core/src/stores/bolt12_store.rs`)**: Replaceable user BOLT12 offer lists (`10058`), signed zap intents (`9737` bound via `invreq_payer_note = "nostr:nipB1:<id>"`), and fail-closed `kind:9736` payer-proof (`lnp1…`) Merkle + BIP-340 Schnorr verification (`lightning/bolts#1346`, deduplicated strictly by `invoice_payment_hash`). Executes via NWC `"pay"` across all builds (including `playstore`) and via Cashu NUT-25 plain BOLT12 `NonZap` in `ZapModal` (FOSS).
- **Quick-Zap & `NONZAP`**: Persisted `zap_preset_amounts`, `default_zap_visibility` (`Public | Private | Anonymous | NonZap`), and `quick_zap_enabled` in encrypted NIP-78 `UserPrefsBlob`, enabling 1-tap Quick-Zap on `NoteCard`/`PhotoCard`/`ThreadedComment` (unified `has_any_payment_rail` button visibility across `lud16`/splits/Nutzaps/NIP-A3/CLINK/BOLT12/NIP-BC/BCH/Scruple) and zero-Nostr-trace `NONZAP` payments defaulting in private DMs.

---

## 5. Scruple (`XSL` / `℈`) Dual-Layer Wallet & Nostr Tips (`kind:10022` / `9322`)

Scruple is `nostr.blue`'s first supported altcoin (`1 XSL = 100,000,000 grains`) and is **strictly opt-in** (gated behind `Terms::ScrupleWallet`, excluded from `playstore`).

- **`crates/protocol/src/nips/{scruple_tips,scruple_uri}.rs`** (all builds): Bech32m L1 address validation (`xsl1p…`/`xsl1z…`), lossless `grains`/`XSL` formatting, `kind:10022`/`9322` codecs, and offline SIP-0002 `TokenV1` (`scashA…`) decoding with context-binding & commitment (`cm`) verification.
- **`crates/scruple/` (`scruple_native`) + `crates/scruple-wasm/` (`public/scruple-sdk/` + `src/js/scruple-worker.js`)**: SIP-0002 post-quantum federated eCash (Winterfell FRI STARK proofs, ML-DSA-65 BFT verification, `scruple-ecash-hd-v1` recovery, P2PK SQIsign locks), SQIsign L1 HD wallet (`scruple-hd-v1`, Electrum HTTP JSON-RPC, FSS-RBF, UTXO coin control, DSProof monitoring), 1-click L1 ↔ eCash Bridge, and XChaCha20-Poly1305 encrypted persistence.
- **`crates/wallets-ui/src/{stores/scruple/,components/scruple/workspace.rs}`**: `SCRUPLE_WALLET` `GlobalStore`, `ScrupleWalletWorkspace` (embedded in `/wallet?asset=xsl`, with `/scruplewallet?:tab&:uri` redirecting cleanly and warming up `scruple::prover::warmup()` only when mounted), Spark-parity inline Nostr profile publishing (`publish_my_scruple_profile` writing canonical NIP-A3 `kind:10133` `["payto", "scruple", "xsl1p..."]` via `nipa3::upsert_payment_target` and replaceable `kind:10022` eCash tip config without touching `kind:0`), feed aggregation (`kind:9322` verified offline via `parse_tip_event`, kept strictly separate from `zap_sats`), inline `scashA…` token cards, and multi-asset `ZapModal` tab.

---

## 6. Bitcoin Cash (`BCH`) Self-Custodial Wallet & NBIP-05 Tipping

Bitcoin Cash (`/wallet?asset=bch`, with `/bchwallet` redirecting) is an **opt-in**, self-custodial BIP-44 L1 wallet (`m/44'/145'/0'/{0|1}/{i}`) rooted in the unified Funding Key (gated behind `Terms::BchWallet`, excluded from `playstore`):

- **`crates/protocol/src/nips/{bch_tips,bch_uri}.rs`** (all builds): CashAddr 40-bit polymod codec/validator (rejecting `ecash:` and Base58), lossless sat/BCH formatting, BIP-21 `bitcoincash:` parser, Base58Check WIF & CashStamp QR classifier, and NBIP-05 `kind:9323` + legacy `kind:9735` `#bch-tip` / `kind:30078` / `kind:0` codecs.
- **`crates/bch/` (`bch_native`) + `crates/bch-wasm/` (`public/bch-sdk/` + `src/js/bch-worker.js`)**: BIP-44 derivation, BIP-143 `SIGHASH_ALL | SIGHASH_FORKID` (`0x41`) + Low-S DER signing, CashTokens quarantine (`token_data` AND `scriptPubKey[0] == 0xef`), write-ahead pending spend locks + 0-conf change materialization, `Send Max`, UTXO consolidation, WIF/mnemonic sweepers, Fulcrum JSON-RPC 1.4/1.5 with block `792,772` SHA256d checkpoint, 0-conf DSProofs, SPV Merkle verification, and ChaCha20-Poly1305 (`NBB1`) encrypted persistence.
- **`crates/wallets-ui/src/{stores/bch/,components/bch/workspace.rs}`**: `BCH_WALLET` `GlobalStore`, multiplexed Fulcrum WSS (with native Tor/SOCKS5h), 3-layer CashAddr discovery & Spark-parity inline Nostr publishing (canonical NIP-A3 `kind:10133` via `nipa3::upsert_payment_target` + optional legacy `kind:30078` `d="bchnostr/bch-address"` & safe read-modify-write `kind:0.bch_address`), fail-closed NBIP-05 tip verifier deduplicated by `(txid, vout)`, and shared `BchWalletWorkspace`.

---

## 7. Multi-Asset Marketplace Settlement (`market-spec`)

- **Listings & Shipping**: Kind `30402` products and Kind `30406` shipping options support `BCH`, `bch-sat`, `XSL`, and `grains` alongside `sats`, `BTC`, and fiat currencies.
- **Cart & Checkout Partitioning**: `CART_TOTAL_SATS`, `CART_TOTAL_GRAINS`, and `CART_TOTAL_BCH_SATS` are tracked independently. Checkout partitions strictly by `(merchant_pubkey, PaymentAsset)` without cross-converting crypto assets.
- **Kind-16 Type-2 Payment Requests & Kind-17 Receipts**: Preserves all `["payment", ...]` tags (`bch/onchain`, `scruple/ecash`, `scruple/onchain`, Lightning) and emits 4-element Kind-17 receipts with merchant 1-click Fulcrum / Scruple claim & verification actions.

---

## 8. Build Variant & Google Play (`playstore`) Boundaries

| Capability | `web` / `desktop` / `mobile` (FOSS APK) | `playstore` (Google Play AAB) |
|---|---|---|
| Unified `/wallet` Hub (`Route::WalletHub`, `SidebarItem::WalletHub`) | Enabled (`crates/wallets-ui`, lazy `module="wallets"` on Web) | **Compiled out** (zero `nostrblue-wallets-ui`; `/settings/payments` remains) |
| CLINK Debits (`clink_store`, `rail_ids::CLINK_DEBIT`, `ClinkOfferPaySheet`) | Enabled (Offers `21001` + Debits `21002` + budgets + profile/feed pay) | **Compiled out** (read-only offline `noffer1…` display & Copy only via `nostrblue-protocol`) |
| NWC (`NIP-47`) | Enabled (first-class `/wallet` workspace + `/settings/payments`) | Enabled (non-custodial remote connector in `/settings/payments` + zaps/checkout) |
| Dual BTC L1 On-Chain (`btc` / `btc_native`) | Enabled opt-in (`crates/btc` native / lazy `crates/btc-wasm` on Web, BIP-84 SegWit + NIP-BC Taproot) | **Compiled out** (zero `nostrblue-btc`; read-only offline `nip_bc` `kind:8333`/Taproot display & verification only) |
| NIP-B1 BOLT12 Zaps (`10058`/`9737`/`9736`) | Enabled (NWC `"pay"` + Cashu NUT-25 plain `NonZap` + pure-Rust `lnp1` verifier) | Enabled via NWC `"pay"` + read-only `lnp1` verification (zero self-custodial Cashu NUT-25) |
| Cashu (`cashu` / `cashu_native`) | Enabled (`crates/cashu-engine` native / lazy `crates/cashu-wasm` on Web) | **Compiled out** (zero `nostrblue-cashu-engine`, `cdk`, `cdk-common`, `cdk-redb`) |
| Spark Lightning (`spark` / `spark_native`) | Enabled (opt-in, `/wallet?asset=btc&wallet=spark`) | **Compiled out** (zero `nostrblue-spark`) |
| Bitcoin Cash (`bch` / `bch_native`) | Enabled (opt-in, `/wallet?asset=bch`) | **Compiled out** (zero `nostrblue-bch` or Fulcrum signing) |
| Scruple (`scruple` / `scruple_native`) | Enabled (opt-in, `/wallet?asset=xsl`) | **Compiled out** (zero `nostrblue-scruple`, `scruple-cash-*`, `winterfell`, `sqisign`, `fips204`) |
| Mostro P2P (`mostro`) | Enabled | **Compiled out** |
| External payment URI `href`s (`external_payment_uris`) | Enabled (`lightning:`, `bitcoin:`, `bitcoincash:`, `cashu:`, `payto:`, `scruple:`, `scash:`, `scruple-ecash:`, `spark:`) | **Compiled out** (NWC + QR/Copy only; enforced by `tests/source_hygiene.rs` Rule 15 & `scripts/verify-android-variants.sh`) |
| Offline feed/token/order display | Full | Read-only offline parsing (`nostrblue-protocol`), dynamic QR/Copy + manual txid, Profile CashAddr/`clink_offer` editing, Pay Later |

---

## 9. Extending with Future Coins or Rails

See [`docs/guide/wallet-api-reference.md`](wallet-api-reference.md) (§4, Recipe D & Recipe E) for the complete 6-step playbook and mandatory engineering/hygiene checklist.
