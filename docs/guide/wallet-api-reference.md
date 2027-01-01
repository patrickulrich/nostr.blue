# Wallet & Payment Infrastructure API Reference

Agent-ready technical reference for adopting, integrating, or extending `nostr.blue`'s multi-currency wallets, unified `/wallet` hub, Dual On-Chain Bitcoin L1 (BIP-84 SegWit + NIP-BC Taproot), NIP-B1 BOLT12 Offers & Zaps, CLINK (`noffer1…` / `ndebit1…` / `nmanage1…`), NWC (`NIP-47`), Spark Lightning, Cashu eCash (`NIP-60/61`), Bitcoin Cash (`BCH`), Scruple (`XSL`), and multi-rail `PaymentCoordinator`.

> **Conceptual overview & security architecture**: See [`docs/guide/payments-and-wallets.md`](payments-and-wallets.md) for the 24-word Funding Key design, Web Worker sidecar architecture, Marketplace settlement flow, and Google Play (`playstore`) compliance contract.

---

## 1. Quick Decision Matrix ("Which API Should My Feature Call?")

| Goal | Crate to Import | Primary Rust API / Component | Required `#[cfg]` Gate |
|---|---|---|---|
| **Execute a payment from any vertical (`shop`, `ai-chat`, `audio`, `mostro-ui`, `src/`) without depending on `wallets-ui`** | `nostrblue_core` | `services::payments::coordinator::{PaymentTarget, evaluate_available_rails, pay_via_rail, CoordinatorPayOutcome}` | None (runtime backend filters unsupported rails automatically) |
| **Display a multi-rail invoice payment UI (Lightning QR + instant rails + NWC + CLINK)** | `nostrblue_shared_ui` | `LightningInvoicePanel` | None (FOSS-only rails excluded automatically on `playstore`) |
| **Classify any pasted/scanned QR string, payment URI, BIP-321 URI, CLINK pointer, Cashu/Scruple/BCH payload, or `npub`** | `nostrblue_protocol` | `wallet_uri::{classify_universal_input, UniversalWalletInput}` | None (compiles on all builds, including `playstore`) |
| **Parse / encode CLINK pointers (`noffer1…`, `ndebit1…`, `nmanage1…`) or kind `21001`–`21003` wire JSON** | `nostrblue_protocol` | `clink::{ClinkPointerParser, ClinkPointer, NOffer, NDebit, NManage, OfferRequest, OfferResponse, DebitRequest, DebitResponse, ManageRequest, ManageResponse}` | None (compiles on all builds, including `playstore`) |
| **Validate a BOLT11 invoice (signature, mainnet, expiry, exact satoshis)** | `nostrblue_core` | `utils::bolt11::{validate_invoice, InvoiceExpectation}` | None |
| **Parse/verify NIP-B1 BOLT12 Offers (`10058`), Zap Intents (`9737`), `lnp1` Proofs (`9736`), or NIP-BC Taproot (`bc1p`), BIP-352 (`sp1`), `kind:8333` & SPV** | `nostrblue_protocol` | `nips::nip_b1::{Bolt12ProofVerifier, ...}`, `nips::nip_bc::{TaprootAddress, ...}` | None (offline verification/codecs compile on all builds, including `playstore`) |
| **Fetch/publish user NIP-B1 `kind:10058` BOLT12 Offer Lists or invoke BTC L1 / Cashu BOLT12 ports from core/root** | `nostrblue_core` | `stores::bolt12_store::*`, `lifecycle::{BtcOnChainPort, CashuBolt12PayPort}` | None (`BtcOnChainPort`/`CashuBolt12PayPort` return unsupported when wallets chunk is compiled out) |
| **Request an invoice from a CLINK Offer (`kind:21001`), verify it, or pay/budget via a saved CLINK Debit (`kind:21002`)** | `nostrblue_core` | `stores::clink_store::{request_offer_invoice, validate_offer_invoice, pay_invoice_via_clink_debit, request_clink_budget, resolve_profile_clink_offer}` | `#[cfg(any(feature = "cashu", feature = "scruple", feature = "bch", feature = "btc", feature = "spark"))]` |
| **Run a listen-first ephemeral Nostr RPC (disposable client, auto Tor/SOCKS5, SSRF guard, zero DB persistence)** | `nostrblue_core` | `stores::nostr_client::ephemeral::{ephemeral_request_response, EphemeralRpcError}` | None |
| **Connect or invoke Nostr Wallet Connect (`NIP-47`)** | `nostrblue_core` | `stores::nwc_store::{connect_nwc, disconnect_nwc, pay_invoice_verified, make_invoice, lookup_invoice, list_transactions, refresh_balance, NWC_STATUS, NWC_BALANCE, NWC_INFO}` | None (supported on both FOSS & `playstore`) |
| **Read frame-0 cached wallet balances across currencies** | `nostrblue_core` | `stores::wallet_balance_cache::{CACHED_WALLET_BALANCES, CachedWalletBalancesStoreExt, load_for_current_account}` | None |
| **Deep-link from any vertical crate into `/wallet` (with optional asset, BTC sub-wallet, tab, or payment URI)** | `nostrblue_core` | `route_paths::wallet_hub(asset, wallet, tab, uri)` | Wrap UI trigger in `#[cfg(any(feature = "cashu", feature = "scruple", feature = "bch", feature = "spark"))]` |
| **Publish `kind:0` profile metadata with extra tags (e.g. `["clink_offer", "noffer1…"]`)** | `nostrblue_core` | `stores::nostr_client::profile::publish_metadata_with_extra_tags(metadata, extra_tags)` | None |
| **Render an inline `noffer1…` card in rich text without statically importing `wallets-ui`** | `nostrblue_shared_ui` | `embed_registry::render_clink_offer_card(bech32)` (registered at boot by `wallets_ui::init()`) | None (fallback chip renders on all builds) |
| **Embed a full wallet workspace or shared wallet modal (`PreSendReviewModal`, `TxReceiptSheet`, `WalletAmountInput`, `ClinkOfferPaySheet`)** | `nostrblue_wallets_ui` | `components::{btc,spark,cashu,nwc,clink,bch,scruple}::*WalletWorkspace` (`BtcOnChainWorkspace`), `components::wallet_shared::*`, `components::clink::ClinkOfferPaySheet` | Only inside `crates/wallets-ui` or behind `src/routes/wallets_split.rs` (`module = "wallets"`) |

---

## 2. Four-Layer Crate, Sidecar & Feature-Flag Matrix

```text
Layer 1: crates/protocol (nostrblue-protocol) — 0 Dioxus, 0 async, 0 wallet signing
         Compiles on ALL targets (web, desktop, mobile, playstore)
         ├── wallet_keys.rs            # Derivation paths, rail_ids::*, PAYMENT_RAIL_CATALOG, BIP-39 helpers
         ├── wallet_uri.rs             # UniversalWalletInput, Bip321Uri, classify_universal_input()
         ├── nips/clink.rs             # CLINK Bech32 TLV codec & kind 21001/21002/21003 wire DTOs
         ├── nips/{nip_b1,nip_bc}.rs   # NIP-B1 BOLT12 offers/zaps & lnp1 Merkle/BIP-340 verifier; NIP-BC kind:8333, BIP-341 Taproot, BIP-352, SPV
         ├── nips/{spark,bch,scruple}_uri.rs, nips/{bch,scruple}_tips.rs, nips/{bolt12,cashu_req,cashu_ur}.rs
         └── parsing/content_parser.rs # ContentToken::{CashuToken, ScrupleToken, ClinkOffer}

Layer 2: crates/core (nostrblue-core) — Nostr runtime, stores & zero-wallet-dep payment ports
         ├── services/payments/{asset,coordinator,lightning_dispatch,lightning_rails,btc_price,lnurl,yadio}.rs
         ├── stores/nostr_client/{ephemeral,profile}.rs
         ├── stores/{nwc_store,bolt12_store,clink_store[FOSS],wallet_balance_cache,onboarding_keys,profiles}.rs
         ├── lifecycle.rs              # BtcOnChainPort, CashuBolt12PayPort, CashuEcashPort, PaymentCoordinatorPort
         ├── stores/ui/settings_store.rs # PaymentPreferences (hide_wallet_balances, onchain_btc_wallet_mode, quick_zap_*, wallet_hub_*)
         ├── utils/bolt11.rs             # validate_invoice(), InvoiceExpectation
         └── route_paths.rs              # wallet_hub(), spark_wallet(), cashu_wallet(), bch_wallet(), scruple_wallet()

Layer 3: crates/shared-ui (nostrblue-shared-ui) — Reusable Nostr UI widgets (0 wallet engine deps)
         ├── components/{lightning_invoice_panel,qr_code,qr_scanner}.rs
         └── embed_registry.rs         # Runtime render slots for Cashu/Scruple/CLINK inline cards

Layer 4: crates/wallets-ui (nostrblue-wallets-ui) — 100% excluded from `playstore`; lazy `module="wallets"` on Web
         ├── routes/wallet_hub/        # /wallet hub (mod, portfolio, btc_hub, move_panel, activity, qr_modal, add_wallet_sheet)
         │                             # Legacy /sparkwallet, /cashuwallet, /bchwallet, /scruplewallet redirect here via src/routes/redirects.rs
         ├── components/wallet_shared/ # WalletAmountInput, WalletContactPicker, PreSendReviewModal, TxReceiptSheet
         ├── components/{btc,spark,cashu,nwc,clink,bch,scruple}/ # Embeddable *WalletWorkspace (`BtcOnChainWorkspace`) + CLINK modals/cards
         ├── stores/{btc,spark,cashu,bch,scruple}/ # Dioxus stores talking to lazy Workers (web) or native crates (*_native)
         └── services/payments/rails/  # Self-custodial rail executors (`btc_onchain`, `cashu`, `spark`, `bch_onchain`, `scruple_*`)

Sidecars (Web WASM only, loaded lazily on first wallet use):
         crates/{cashu,btc,spark,bch,scruple,qr}-wasm -> public/{cashu,btc,spark,bch,scruple,qr}-sdk/ + public/*-worker.js
Native Engines (`desktop` / `mobile` only, compiled out on `playstore`):
         crates/{cashu-engine,btc,spark,bch,scruple} via {cashu,btc,spark,bch,scruple}_native features
```

### Feature Compilation Matrix

| Feature / Profile | `protocol` codecs | `nwc_store` & `PaymentCoordinator` | `clink_store` & `CLINK_DEBIT` | `wallets-ui` & `/wallet` | Native engines (`*_native`) | Web Worker sidecars | `external_payment_uris` |
|---|---|---|---|---|---|---|---|
| `web` (default + `full`) | Yes | Yes | Yes | Yes | No | Yes (lazy) | Yes |
| `web` + `wasm_split` (prod) | Yes (`main`) | Yes (`main`) | Yes (`main` store / lazy UI) | Yes (deferred `module="wallets"`) | No | Yes (lazy) | Yes |
| `desktop` | Yes | Yes | Yes | Yes | Yes | No | Yes |
| `mobile` (FOSS APK) | Yes | Yes | Yes | Yes | Yes | No | Yes |
| `playstore` (Google Play AAB) | Yes (read-only) | Yes | **Compiled out** | **Compiled out** | **Compiled out** | No | **Compiled out** |

> **WASM-Split Boundary Rule**: Never statically import `nostrblue_wallets_ui` from `main.rs`, `Layout`, `AppWatchers`, `lifecycle_wiring.rs`, `user_prefs`, or `account_reset.rs`. Route through `src/routes/wallets_split.rs` (`define_vertical_loader!` + `LazyVerticalBoundary`) and register runtime ports/hooks in `crates/wallets-ui/src/lib.rs::init()`.

---

## 3. Complete Public Rust API Catalog

### 3.1 `nostrblue_protocol::wallet_keys`

- **`PaymentAssetKind`**: `BtcSats`, `ScrupleGrains`, `BchSats`
- **`rail_ids` constants**:
  - `BTC_ONCHAIN_FUNDING = "btc_onchain_funding"` *(FOSS-only BIP-84 Native SegWit default)*
  - `BTC_ONCHAIN_NIPBC = "btc_onchain_nipbc"` *(FOSS-only NIP-BC BIP-341 Taproot)*
  - `SPARK = "spark"`
  - `CASHU_DIRECT = "cashu_direct"`
  - `CASHU_LIGHTNING = "cashu_lightning"`
  - `NWC = "nwc"`
  - `CLINK_DEBIT = "clink_debit"` *(FOSS-only spend rail)*
  - `WEBLN = "webln"`
  - `EXTERNAL_QR = "external_qr"`
  - `SCRUPLE_ECASH = "scruple_ecash"`
  - `SCRUPLE_ONCHAIN = "scruple_onchain"`
  - `BCH_ONCHAIN = "bch_onchain"`
  - `NIP_A3_PAYTO = "nip_a3_payto"`
  - `PAY_LATER = "pay_later"`
- **`PAYMENT_RAIL_CATALOG: &[PaymentRailSpec]`**: canonical metadata (`id`, `label`, `short_label`, `asset`, `uses_funding_key`, `derivation_path`, `supports_send`, `supports_receive`).
- **`derivation_paths`**: immutable non-overlapping path constants for BTC L1 Funding Key BIP-84 SegWit (`BTC_BIP84_PATH = "m/84'/0'/0'/{0|1}/{index}"`, zero Taproot/BIP-86), Cashu NUT-13, Cashu NIP-60/61 P2PK (`m/44'/1237'/17375'/0/0`), Mostro (`m/44'/1237'/38383'/0/{i}`), Spark (`m/8797555'/1'/...`), BCH (`m/44'/145'/0'/{0|1}/{i}`), Scruple L1 (`scruple-hd-v1`), and Scruple eCash (`scruple-ecash-hd-v1`).
- **`derive_nostr_hd_key(mnemonic, path) -> Result<Keys, String>`** and **`generate_funding_mnemonic_24() -> Result<String, String>`**.

### 3.2 `nostrblue_protocol::wallet_uri`

```rust
pub fn classify_universal_input(raw: &str) -> Result<UniversalWalletInput, String>
pub fn parse_bip321_uri(raw: &str) -> Option<Bip321Uri>
pub fn parse_btc_decimal_to_sats(raw: &str) -> Option<u64>
```

**Strict classification precedence** (eliminating cross-currency collisions):
1. `UniversalWalletInput::NwcConnectUri { uri }` (`nostr+walletconnect://…`)
2. `UniversalWalletInput::Clink(ClinkPointer)` (`noffer1…` / `ndebit1…` / `nmanage1…`, bare or `nostr:`/`lightning:` prefixed)
3. `UniversalWalletInput::Scruple(ParsedScrupleInput)` (`scashA…`, `scruple:`, `scash:`, `scruple-ecash:`, `xsl1…`, ScruplePay URL)
4. `UniversalWalletInput::Cashu(ParsedCashuInput)` (`Token { raw_token }`, `PaymentRequest { raw_request }`, `UrFragment { raw_ur }`)
5. `UniversalWalletInput::BitcoinCash(ParsedBchInput)` (`PaymentRequest { .. }`, `WifPrivateKey { wif, compressed, from_stamp_qr }`)
6. `UniversalWalletInput::BitcoinUnified(Bip321Uri)` (`bitcoin:<addr>?lightning=…&lno=…`)
7. `UniversalWalletInput::Spark(ParsedSparkInput)` (`sp1…` / `spark1…` / `spark:…`)
8. `UniversalWalletInput::Lightning(ParsedLightningInput)` (`Bolt11 { invoice }`, `LightningAddress { address }`, `Lnurl { lnurl }`, `Bolt12Offer { offer }`)
9. `UniversalWalletInput::BitcoinOnchain { raw, address, amount_sats, label, message }` (`bc1…` / `1…` / `3…` / plain `bitcoin:`)
10. `UniversalWalletInput::NostrRecipient { pubkey_hex, raw }` (`npub1…` / `nprofile1…`)

### 3.3 `nostrblue_protocol::clink` (`crates/protocol/src/nips/clink.rs`)

- **Constants**: `CLINK_KIND_OFFER = 21001`, `CLINK_KIND_DEBIT = 21002`, `CLINK_KIND_MANAGE = 21003`, `CLINK_VERSION_TAG = "clink_version"`, `CLINK_VERSION_CURRENT = "1"`, `CLINK_OFFER_MAX_DESCRIPTION_CHARS = 100`.
- **Bech32 TLV Pointers** (standard `Bech32`, strictly isolated from `Nip19`):
  - `NOffer { pubkey, relays, pointer, price_type: OfferPriceType, price_sats: Option<u64>, currency }` — `NOffer::encode(&self) -> Result<String, String>` (always writes TLV 3 `price_type`, unsigned 4-byte BE TLV 4 `price`).
  - `NDebit { pubkey, relays, pointer, k1 }` — `NDebit::is_session(&self) -> bool`, `NDebit::encode(&self) -> Result<String, String>`. Rejects malformed `k1` (`len != 32`).
  - `NManage { pubkey, relays, pointer }` — `NManage::encode(&self) -> Result<String, String>`.
  - `ClinkPointerParser::{parse, parse_offer, parse_debit, parse_manage, extract_all_offers}`.
- **Wire JSON DTOs**:
  - Offers (`21001`): `OfferRequest::for_offer(&NOffer, amount_sats, description, zap_request)`, `OfferResponse` (`bolt11`, `code`, `error`, `range`, `latest`), `OfferErrorCode` (`1..5`), `OfferReceipt` (`res`, `preimage`).
  - Debits (`21002`): `DebitRequest::pay_invoice(&NDebit, bolt11, amount_sats, description)`, `DebitRequest::request_budget(&NDebit, amount_sats, frequency: Option<DebitFrequency>, description)`, `DebitFrequency { number, unit: BudgetUnit::{Day, Week, Month} }`, `DebitResponse` (`res`, `preimage`, `code`, `error`, `range`, `retry_after`, `delta`, `is_ok()`, `failure_detail()`), `DebitErrorCode` (`1..6`).
  - Manage (`21003`): `ManageRequest`, `ManageResponse` (handles single-object and array responses), `OfferData`.
- **Profile discovery parsers**: `parse_kind0_clink_offer(event_content, tags) -> Option<String>`, `parse_nip05_clink_offer(well_known_json, local_name) -> Option<String>`.

### 3.4 `nostrblue_core::services::payments`

- **`asset`**: `PaymentAsset::{BtcSats, ScrupleGrains, BchSats}`, `AssetAmount::{sats, grains, bch_sats, format_exact}`, `GRAINS_PER_XSL`.
- **`coordinator`**:
  - `PaymentTarget`: strictly typed per-asset amount fields (`amount_sats`, `amount_grains`, `amount_bch_sats`), `bolt11`, recipient addresses/pubkeys/mints/federations, `allow_pay_later`, `allowed_currencies`.
  - `evaluate_available_rails(&PaymentTarget) -> Vec<AvailableRailOption>` (filters to matching `PaymentAsset`, ordered by user `spend_priority`).
  - `pay_via_rail(rail_id: &str, target: &PaymentTarget, selected_mint: Option<String>) -> CoordinatorPayOutcome` (`Paid`, `Ambiguous`, `Failed { before_publish, reason }`).
  - `register_payment_coordinator_backend(Arc<dyn PaymentCoordinatorBackend>)` (called once at boot).
- **`lightning_rails`**: shared BTC rail evaluators & executors (`evaluate_nwc`, `pay_nwc`, `evaluate_webln`, `pay_webln`, `evaluate_external_qr`, and FOSS-gated `evaluate_clink_debit` / `pay_clink_debit`).
- **`btc_price`**: `ensure_prices_fresh()`, `get_btc_price(currency)`, `get_bch_price(currency)`, `sats_to_fiat(sats, currency)`, `fiat_to_sats(fiat, currency)`, `bch_sats_to_fiat(sats, currency)`, `fiat_to_bch_sats(fiat, currency)`.

### 3.5 `nostrblue_core::stores::clink_store` *(FOSS-only)*

- **State**:
  - `CLINK_DEBITS: GlobalStore<ClinkDebitsStore>` (`pub entries`, `pub active_id`, `pub loaded_pubkey`, `pub consumed_k1s`) — persisted per-pubkey in `platform::storage` (`clink_debits_v1/{pubkey}`).
  - `NIP05_CLINK_OFFER_CACHE: GlobalEntityStore<String, Option<String>>` — bounded LRU cache (`trim_nip05_offer_cache`).
- **Connection management**: `load_for_current_account()`, `reset_clink_memory()`, `has_active_debit()`, `active_debit_entry()`, `active_debit_entry_tracked()`, `add_debit_connection(raw_pointer, alias)`, `remove_debit_connection(id)`, `set_active_debit(id)`, `rename_debit_connection(id, new_alias)`.
- **Offers (`kind:21001`, throwaway ephemeral keys)**:
  - `validate_offer_invoice(offer, requested_sats, bolt11) -> OfferInvoiceCheck` (`ExactMatch`, `NeedsApproval { sats }`, `Invalid(String)`). Enforces signature, mainnet, 60s expiry margin, non-zero whole satoshis (`msats % 1000 == 0`), and `OfferPriceType` semantics.
  - `request_offer_invoice(offer, amount_sats, description, zap_request) -> OfferRequestOutcome` (`Invoice { bolt11, validated, resolved_offer, offer_service_pubkey }`, `Error(String)`). Follows `code: 3` (`ExpiredOrMoved`) `latest` replacement at most once.
- **Debits (`kind:21002`, persistent account `BlueSigner`)**:
  - `pay_invoice_via_clink_debit(entry_or_pointer, bolt11, amount_sats, description) -> ClinkDebitPayOutcome` (`Paid { preimage }`, `Ambiguous(String)`, `Failed { before_publish, reason }`). Enforces single-use `k1` replay lock before publishing and maps post-publish timeout strictly to `Ambiguous`.
  - `request_clink_budget(entry, amount_sats, frequency, description) -> Result<String, String>`.
- **Discovery & Receipt Correlation**:
  - `resolve_profile_clink_offer(pubkey_hex, kind0_offer, nip05) -> Option<String>` (prefers verified `kind:0`, falls back to `.well-known/nostr.json` verifying `names[name] == pubkey_hex` before trusting `clink_offer`).
  - `record_clink_offer_payee(payment_hash, recipient_pubkey, offer_service_pubkey)` & `lookup_clink_offer_payee(payment_hash)`.

### 3.6 `nostrblue_core::stores::{nwc_store, wallet_balance_cache, nostr_client::ephemeral}`

- **`nwc_store`**: `NWC_STATUS`, `NWC_BALANCE`, `NWC_INFO: GlobalSignal<Option<NwcWalletInfo>>`, `connect_nwc(uri, remember)`, `disconnect_nwc(clear_saved)`, `refresh_balance()`, `pay_invoice_verified(bolt11) -> NwcPayOutcome`, `pay_bolt12_offer(...)` (via NWC `"pay"` capability), `make_invoice(amount_msats, description, expiry_secs)`, `lookup_invoice(bolt11, payment_hash)`, `list_transactions(limit, offset, unpaid)`. Preserves `nwc_uri_v1/{pk}` on transient failures and maps post-send ambiguity strictly to `Ambiguous`.
- **`bolt12_store`**: `fetch_bolt12_offers(pubkey)` / `publish_bolt12_offers(offers)` managing replaceable NIP-B1 `kind:10058` offer lists with lossless unknown-tag preservation.
- **`wallet_balance_cache`**: `CACHED_WALLET_BALANCES: GlobalStore<CachedWalletBalances>`, `load_for_current_account()`, `update_btc_onchain_{funding,nipbc}_sats(u64)`, `update_{spark,cashu,nwc,bch}_sats(u64)`, `clear_nwc_sats()`, `update_scruple_{ecash,l1}_grains(u64)`, `reset_wallet_balance_cache_memory()`. Never zeroes cached balances on transient sync failures.
- **`utils::nips::nipa3` & `stores::payto_targets_cache`**: `upsert_payment_target(payto_type, address)` (safe read-modify-write across local DB, DISCOVERY indexers, and outbox relays with `publish_event_to_indexers` broadcast — shared by Spark `lightning`, BCH `bitcoincash`, and Scruple `scruple`), `merge_payment_target()`, `fetch_targets()` / `refresh_targets()`.
- **`stores::scruple::tips` *(FOSS-only)***: `publish_my_l1_payto_address()`, `publish_my_tip_config()`, `publish_my_scruple_profile(publish_nipa3_l1, publish_ecash_10022, l1_override)` (strictly `kind:10133` + `kind:10022`, zero `kind:0` writes), `get_own_nipa3_scruple_address_tracked()`, `refresh_own_scruple_profile_status()`.
- **`nostr_client::ephemeral`**: `ephemeral_request_response(relays, request_event, response_filter, timeout, context, on_event) -> Result<T, EphemeralRpcError>` — creates a disposable `ephemeral_client` with `EphemeralAdmissionPolicy` + Tor/SOCKS5 proxy, connects, opens `ReqWatcher` **before** publishing (`save_into_database(false)`), awaits the first verified predicate match, and shuts down cleanly on every exit path.

### 3.7 `nostrblue_wallets_ui` Embeddable Components *(FOSS-only)*

- **Hub Route**: `routes::wallet_hub::WalletHub { asset, wallet, tab, uri }` (mounted at `/wallet?:asset&:wallet&:tab&:uri` via `src/routes/wallets_split.rs`).
- **Embeddable Workspaces** (mounted inside `/wallet`, with retired `/sparkwallet`, `/cashuwallet`, `/bchwallet`, `/scruplewallet` redirecting with query params preserved):
  - `components::btc::BtcOnChainWorkspace` (default Funding Key BIP-84 Native SegWit `bc1q…` ↔ NIP-BC Taproot `bc1p…` mode switcher, 1-click sweep, UTXO coin control, RBF/fee controls, BIP-352 Silent Payment send, PSBT import/export)
  - `components::spark::SparkWalletWorkspace { initial_tab, external_prefill, on_tab_change }`
  - `components::cashu::CashuWalletWorkspace { initial_tab, external_prefill, on_tab_change }`
  - `components::nwc::NwcWalletWorkspace { initial_tab, external_prefill, on_tab_change }`
  - `components::clink::ClinkDebitWorkspace { external_prefill }`
  - `components::bch::BchWalletWorkspace { initial_tab, external_prefill, on_tab_change }`
  - `components::scruple::ScrupleWalletWorkspace { initial_tab, uri, external_prefill, on_tab_change }`
- **Shared Hub Primitives (`components::wallet_shared`)**:
  - `WalletAmountInput { asset: AmountAsset, amount_native: Signal<Option<u64>>, max_native, label, disabled, min_hint, max_hint }`
  - `WalletContactPicker { require_btc_route, on_select: EventHandler<WalletContactCandidate> }`
  - `PreSendReviewModal { open, details: Option<PreSendReviewDetails>, submitting, on_close, on_confirm }`
  - `TxReceiptSheet { open, receipt: Option<TxReceiptDetails>, on_close }`
  - Helpers: `is_balance_hidden()`, `mask_if_hidden()`, `format_btc_fiat_reactive()`, `format_bch_fiat_reactive()`, `format_relative_timestamp()`, `truncate_middle()`.
- **CLINK Modals & Cards (`components::clink`)**: `ClinkOfferPaySheet`, `AddClinkDebitModal`, `ClinkBudgetModal`, `ClinkOfferCard`.

---

## 4. Five Copy-Paste Agent Adoption Recipes

### Recipe A: Pay From Any Vertical Crate Without Importing `wallets-ui`

Use `nostrblue_core::services::payments::coordinator` directly (works in `shop`, `ai-chat`, `audio`, `code`, `mostro-ui`, or root `src/`):

```rust
use nostrblue_core::services::payments::asset::PaymentAsset;
use nostrblue_core::services::payments::coordinator::{
    evaluate_available_rails, pay_via_rail, CoordinatorPayOutcome, PaymentTarget,
};

let target = PaymentTarget {
    asset: PaymentAsset::BtcSats,
    amount_sats: 1_000,
    bolt11: Some(bolt11_invoice),
    recipient_pubkey: Some(recipient_hex),
    ..Default::default()
};

let options = evaluate_available_rails(&target);
if let Some(best) = options.iter().find(|o| o.readiness.is_ready()) {
    match pay_via_rail(&best.rail_id, &target, best.selected_mint.clone()).await {
        CoordinatorPayOutcome::Paid { proof, rail_id, .. } => {
            // Record settlement proof (preimage / token / txid)
        }
        CoordinatorPayOutcome::Ambiguous { reason, .. } => {
            // CRITICAL: NEVER auto-retry or switch rails! Lock retry UI and show `reason`.
        }
        CoordinatorPayOutcome::Failed { before_publish, reason, .. } => {
            // Safe to surface error; user may pick another rail if `before_publish == true`.
        }
    }
}
```

### Recipe B: Resolve & Pay a CLINK Offer (`noffer1…`) Safely

```rust
#[cfg(any(feature = "cashu", feature = "scruple", feature = "bch", feature = "spark"))]
{
    use nostrblue_core::stores::clink_store::{
        record_clink_offer_payee, request_offer_invoice, OfferInvoiceCheck, OfferRequestOutcome,
    };
    use nostrblue_protocol::clink::ClinkPointerParser;

    let offer = ClinkPointerParser::parse_offer(&raw_bech32)
        .ok_or("Invalid CLINK offer")?;
    match request_offer_invoice(&offer, Some(210), Some("Thanks!".into()), None).await {
        OfferRequestOutcome::Invoice {
            bolt11,
            validated,
            offer_service_pubkey,
            ..
        } => {
            match validated {
                OfferInvoiceCheck::ExactMatch { sats } | OfferInvoiceCheck::NeedsApproval { sats } => {
                    // For Variable offers (`NeedsApproval`), ALWAYS require explicit user
                    // confirmation in `PreSendReviewModal` showing `sats` before paying!
                    // After payment settles, record payment_hash -> recipient_pubkey for receipts:
                    // record_clink_offer_payee(&payment_hash, &recipient_pk, &offer_service_pubkey);
                }
                OfferInvoiceCheck::Invalid(err) => return Err(err),
            }
        }
        OfferRequestOutcome::Error(err) => return Err(err),
    }
}
```

### Recipe C: Deep-Link Any Payment Payload Into `/wallet`

From any vertical crate (which cannot reference root `Route`):

```rust
#[cfg(any(feature = "cashu", feature = "scruple", feature = "bch", feature = "spark"))]
{
    let nav = use_navigator();
    // Open Portfolio Overview:
    let _ = nav.push(nostrblue_core::route_paths::wallet_hub(None, None, None, None));
    // Open Bitcoin -> CLINK sub-wallet:
    let _ = nav.push(nostrblue_core::route_paths::wallet_hub(
        Some("btc"), Some("clink"), None, None,
    ));
    // Route any scanned/pasted URI (BOLT11, BIP-321, noffer1..., ndebit1..., cashuB..., bitcoincash:, scashA...):
    let _ = nav.push(nostrblue_core::route_paths::wallet_hub(
        None, None, None, Some(&raw_uri),
    ));
}
```

### Recipe D: Adding a New Bitcoin Rail or Settlement Currency

1. **Protocol (`crates/protocol`)**: Claim an immutable derivation path in `wallet_keys::derivation_paths`, add `rail_ids::<NEW_RAIL>` + `PAYMENT_RAIL_CATALOG` entry, and add pure-Rust URI/token parsing in `wallet_uri.rs` (zero Dioxus/network deps).
2. **Engine (`crates/<coin>` + `crates/<coin>-wasm`)**: Put heavy crypto/network SDK behind a Cargo feature OFF on `playstore`, plus a lazy Web Worker sidecar (`src/js/<coin>-worker.js` → `public/<coin>-sdk/`). Add forbidden crate guards to `scripts/verify-android-variants.sh`.
3. **Core (`crates/core`)**: If adding a new currency, add a `PaymentAsset` variant (never mix units across assets) and a balance cache field in `wallet_balance_cache.rs` (every field `pub` on `#[derive(Store)]`). Wire `is_rail_supported_in_build()` in `settings_store.rs`.
4. **Coordinator & Surfaces**: Dispatch the rail in `src/services/payments/coordinator.rs`, `src/components/zap_modal.rs` (if BTC/tip-capable), `crates/shared-ui/src/components/lightning_invoice_panel.rs` (if instant BTC), and `src/routes/settings/settings_payments.rs`.
5. **Hub UI (`crates/wallets-ui`)**: Build an embeddable `*WalletWorkspace`, mount it in `routes/wallet_hub/{mod,btc_hub,portfolio,activity,add_wallet_sheet}.rs`, and respect `is_balance_hidden()` + `PreSendReviewModal` + `TxReceiptSheet`.
6. **Reset, Hygiene & Split**: Register every new `GlobalSignal`/`GlobalStore`/`GlobalEntityStore` in `src/stores/account_reset.rs` (`CLEARED_AT_LOGOUT` + pure-memory reset + per-pubkey key deletion), gate any OS URI schemes behind `#[cfg(feature = "external_payment_uris")]` (and add to `tests/source_hygiene.rs` Rule 15 & `android/flavors/mobile/manifest-queries.xml`), and verify `WASM_REQUIRE_SPLIT=1 ./scripts/check-wasm-size.sh`.

### Recipe E: Mandatory Engineering & Safety Pre-Flight Checklist

Before committing any wallet or payment change, verify EVERY rule below:
- **Zero raw `nostr-sdk` calls**: Never call `client.fetch_events`, `subscribe`, `stream_events`, `notifications`, or `send_event` outside `nostr_client` wrappers — use `ephemeral_request_response` for ephemeral RPCs.
- **`Ambiguous` never auto-retries**: Any timeout or disconnect after signing/publishing a payment MUST return `Ambiguous` and lock retry UI until the user inspects their wallet.
- **Strict BOLT11 & whole-sat validation**: Always validate via `utils::bolt11::validate_invoice` before displaying or paying.
- **Dioxus 0.8-readiness (`tests/source_hygiene.rs` Rule 18)**:
  - Import `dioxus::core::*` only — **never** `dioxus_core::*`.
  - Every field on any `pub struct` with `#[derive(Store)]` MUST be strictly `pub`.
  - Never use `onmount:` (use `onmounted:`) or removed 0.8 image/portal APIs.
- **WASM & reactivity hygiene**: Use `platform::timestamp::{now_secs, now_millis}`, `platform::timer::sleep_ms`, `platform::storage`, `use_stale_guard()`, `CompactSortExt`, `GlobalEntityStore` (never `HashMap` in `GlobalSignal`), `.peek()` in non-render async/click handlers, and never hold signal guards across `.await`.
- **RTL, Accessibility & Localization**: Use logical Tailwind spacing (`ms-*`/`me-*`/`ps-*`/`pe-*`/`start-*`/`end-*`), add `aria-label` on icon-only buttons and `role="tablist"`/`role="tab"`/`aria-selected` on switchers, and keep all 8 locale files (`i18n.rs` + `assets/locales/{ar,de,es,fr,it,ja,pt}.json`) in 100% key parity.
- **Play Store & naming hygiene**: Gate all `/wallet`, `clink_store`, `CLINK_DEBIT`, and self-custodial rails out of `playstore`, keep zero third-party client names in tracked code/docs, and run `./scripts/precommit.sh --full`.
