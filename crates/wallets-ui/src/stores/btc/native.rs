//! Native (`feature = "btc_native"`) in-process Dual Bitcoin L1 wallet engine backend
//! for Desktop and FOSS Android (`nostrblue-btc` + Tor/SOCKS5h-aware `ReqwestEsploraTransport`
//! + atomic `0o600` ChaCha20-Poly1305 encrypted file vault).

#![cfg(feature = "btc_native")]

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::LazyLock;

use bitcoin::consensus::encode as consensus_encode;
use bitcoin::Transaction;
use nostrblue_btc::{
    build_rbf_bump, build_send_plan, build_sweep_plan, combine_signed_psbt_with_expected,
    decode_psbt_any, derive_nostr_taproot_script_pubkey, finalize_psbt, inspect_and_verify_psbt,
    open_nipbc_vault_preserving_metadata, scan_and_sweep_legacy_mnemonic,
    sign_and_finalize_send_plan, sign_psbt, Bip84AddressBookState, Bip84Chain, Bip84WalletKeys,
    BroadcastOutcome, BtcError, BtcResult, BtcTxDirection, BtcUtxo, BtcVaultState, EsploraClient,
    EsploraTx, FeeRateEstimates, LegacyMnemonicSweepResult, NipBcSignerMode, NipBcTaprootKey,
    NipBcTaprootWatchOnly, OnchainZapVerification, PlannedOutput, PsbtVerifyPolicy,
    ReqwestEsploraTransport, SendPlanPreview, SendRecipient, SignedBtcTx, SpendLockTable,
    TxLookupStatus, UtxoDerivation, VerifiedOutputDerivation, WalletMode, DEFAULT_GAP_LIMIT,
};
use tokio::sync::Mutex;
use zeroize::Zeroizing;

use super::worker::{
    WireBip84AddressBookState, WireBip84Chain, WireBroadcastOutcome, WireBtcTxDirection,
    WireBtcTxHistoryEntry, WireBtcUtxo, WireBtcVaultState, WireBtcWorkerRequest,
    WireBtcWorkerResponse, WireFeeRateEstimates, WireLegacyMnemonicSweepResult,
    WireOnchainZapVerification, WirePlannedOutput, WireSendPlanPreview, WireSignedBtcTx,
    WireSpendLockEntry, WireSpendLockTable, WireUtxoDerivation, WireWalletMode,
    WireWorkerStateSnapshot,
};

const VAULT_DOMAIN_TAG: &str = "nostrblue-btc-vault-v1";

#[derive(Default)]
struct NativeBtcState {
    owner_pubkey: Option<String>,
    storage_key: Option<String>,
    vault_key_material: Option<Zeroizing<Vec<u8>>>,
    funding_keys: Option<Bip84WalletKeys>,
    nipbc_signer: Option<NipBcSignerMode>,
    vault: BtcVaultState,
}

static NATIVE_STATE: LazyLock<Mutex<NativeBtcState>> =
    LazyLock::new(|| Mutex::new(NativeBtcState::default()));
static STATE_GEN: AtomicU64 = AtomicU64::new(0);

fn sanitize_blob_key(key: &str) -> String {
    key.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn btc_vault_dir() -> PathBuf {
    crate::platform::storage::data_dir().join("btc")
}

fn blob_paths(key: &str) -> (PathBuf, PathBuf, PathBuf) {
    let dir = btc_vault_dir();
    let safe = sanitize_blob_key(key);
    (
        dir.join(format!("{safe}.enc")),
        dir.join(format!("{safe}.enc.tmp")),
        dir.join(format!("{safe}.enc.bak")),
    )
}

async fn load_blob_native(key: &str) -> BtcResult<Option<Vec<u8>>> {
    let key = key.to_string();
    tokio::task::spawn_blocking(move || {
        let (main, _, bak) = blob_paths(&key);
        if main.exists() {
            match std::fs::read(&main) {
                Ok(bytes) if !bytes.is_empty() => return Ok(Some(bytes)),
                Ok(_) => {}
                Err(e) => {
                    log::warn!("btc vault: read {} failed ({e}); trying .bak", main.display());
                }
            }
        }
        if bak.exists() {
            let bytes = std::fs::read(&bak)
                .map_err(|e| BtcError::Storage(format!("read backup {}: {e}", bak.display())))?;
            if !bytes.is_empty() {
                return Ok(Some(bytes));
            }
        }
        Ok(None)
    })
    .await
    .map_err(|e| BtcError::Storage(format!("btc vault load task failed: {e}")))?
}

async fn save_blob_native(key: &str, data: &[u8]) -> BtcResult<()> {
    let key = key.to_string();
    let data = data.to_vec();
    tokio::task::spawn_blocking(move || {
        let (main, tmp, bak) = blob_paths(&key);
        if let Some(parent) = main.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| BtcError::Storage(format!("create btc vault dir: {e}")))?;
        }
        std::fs::write(&tmp, &data)
            .map_err(|e| BtcError::Storage(format!("write tmp btc vault: {e}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        if main.exists() {
            let _ = std::fs::copy(&main, &bak);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&bak, std::fs::Permissions::from_mode(0o600));
            }
        }
        std::fs::rename(&tmp, &main)
            .map_err(|e| BtcError::Storage(format!("atomic rename btc vault: {e}")))?;
        Ok(())
    })
    .await
    .map_err(|e| BtcError::Storage(format!("btc vault save task failed: {e}")))?
}

async fn delete_blob_native(key: &str) -> BtcResult<()> {
    let key = key.to_string();
    tokio::task::spawn_blocking(move || {
        let (main, tmp, bak) = blob_paths(&key);
        for path in [main, tmp, bak] {
            if path.exists() {
                let _ = std::fs::remove_file(path);
            }
        }
        Ok(())
    })
    .await
    .map_err(|e| BtcError::Storage(format!("btc vault delete task failed: {e}")))?
}

/// Delete all encrypted BTC vault blobs whose filename starts with `base_prefix`.
pub async fn delete_prefix_native(base_prefix: &str) -> BtcResult<()> {
    let safe_prefix = sanitize_blob_key(base_prefix);
    tokio::task::spawn_blocking(move || {
        let dir = btc_vault_dir();
        if let Ok(entries) = std::fs::read_dir(&dir) {
            let exact_dot = format!("{safe_prefix}.");
            let scoped_prefix = format!("{safe_prefix}_");
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                if name_str.starts_with(&exact_dot) || name_str.starts_with(&scoped_prefix) {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        Ok(())
    })
    .await
    .map_err(|e| BtcError::Storage(format!("btc vault prefix purge failed: {e}")))?
}

async fn persist_vault_if_configured(holder: &NativeBtcState) -> BtcResult<()> {
    if let (Some(storage_key), Some(key_material)) =
        (&holder.storage_key, &holder.vault_key_material)
    {
        let sealed = holder.vault.seal(key_material.as_slice(), VAULT_DOMAIN_TAG)?;
        save_blob_native(storage_key, &sealed).await?;
    }
    Ok(())
}

fn active_owner_pubkey_hex() -> Option<String> {
    crate::stores::auth_store::mirrored_pubkey().map(|s| s.trim().to_ascii_lowercase())
}

fn build_esplora_client(
    custom_esplora_url: Option<String>,
) -> BtcResult<EsploraClient<ReqwestEsploraTransport>> {
    let http = crate::platform::http::http_client().map_err(BtcError::Transport)?;
    let transport = ReqwestEsploraTransport::new(http);
    EsploraClient::new(transport, custom_esplora_url)
}

/// Synchronously clear in-memory native BTC keys and vault state on logout / vault lock.
pub fn shutdown_sync() {
    let clear_gen = STATE_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    if let Ok(mut guard) = NATIVE_STATE.try_lock() {
        *guard = NativeBtcState::default();
    } else {
        crate::platform::spawn::spawn_cleanup_catch_unwind("btc_clear_native_state", async move {
            let mut guard = NATIVE_STATE.lock().await;
            if STATE_GEN.load(Ordering::SeqCst) == clear_gen {
                *guard = NativeBtcState::default();
            }
        });
    }
}

fn make_policy(
    holder: &NativeBtcState,
    max_fee_sats: Option<u64>,
    max_fee_rate_sat_vb: Option<f64>,
) -> PsbtVerifyPolicy {
    let mut policy = PsbtVerifyPolicy {
        next_change_index: holder.vault.funding_address_book.next_change_index,
        next_receive_index: holder.vault.funding_address_book.next_receive_index,
        ..PsbtVerifyPolicy::default()
    };
    if let Some(m) = max_fee_sats {
        policy.max_fee_sats = m;
    }
    if let Some(r) = max_fee_rate_sat_vb {
        policy.max_fee_rate_sat_vb = r;
    }
    policy
}

fn build_snapshot(holder: &NativeBtcState) -> Box<WireWorkerStateSnapshot> {
    let (funding_confirmed_sats, funding_unconfirmed_sats) = holder.vault.funding_balance_sats();
    let (nipbc_confirmed_sats, nipbc_unconfirmed_sats) = holder.vault.nipbc_balance_sats();
    let funding_receive_address = holder.funding_keys.as_ref().and_then(|fk| {
        let idx = holder.vault.funding_address_book.peek_fresh_receive_index();
        fk.derive_address(Bip84Chain::External, idx)
            .ok()
            .map(|d| d.address)
    });

    Box::new(WireWorkerStateSnapshot {
        funding_initialized: holder.funding_keys.is_some(),
        funding_master_fingerprint: holder
            .funding_keys
            .as_ref()
            .map(Bip84WalletKeys::master_fingerprint_hex),
        funding_account_xpub: holder
            .funding_keys
            .as_ref()
            .map(Bip84WalletKeys::account_xpub),
        funding_receive_address,
        funding_confirmed_sats,
        funding_unconfirmed_sats,
        nipbc_initialized: holder.nipbc_signer.is_some(),
        nipbc_can_sign_locally: holder
            .nipbc_signer
            .as_ref()
            .is_some_and(NipBcSignerMode::can_sign_locally),
        nipbc_address: holder
            .nipbc_signer
            .as_ref()
            .map(|s| s.watch_only().address().to_string())
            .or_else(|| holder.vault.nipbc_address.clone()),
        nipbc_confirmed_sats,
        nipbc_unconfirmed_sats,
        vault: vault_to_wire(&holder.vault),
    })
}

#[allow(clippy::too_many_arguments)]
async fn sign_and_broadcast_preview_locked(
    guard: &mut NativeBtcState,
    btc_preview: &SendPlanPreview,
    custom_esplora_url: Option<String>,
    max_fee_sats: Option<u64>,
    max_fee_rate_sat_vb: Option<f64>,
    replaces_txid: Option<&str>,
    is_self: bool,
) -> BtcResult<WireBtcWorkerResponse> {
    let policy = make_policy(guard, max_fee_sats, max_fee_rate_sat_vb);
    let signed = sign_and_finalize_send_plan(
        btc_preview,
        guard.funding_keys.as_ref(),
        guard
            .nipbc_signer
            .as_ref()
            .and_then(NipBcSignerMode::as_local_key),
        &policy,
    )?;

    let norm_replaced = replaces_txid
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let prev_replaced_lock = norm_replaced
        .as_deref()
        .and_then(|old| guard.vault.spend_locks.entries.get(old).cloned());

    let now = crate::platform::timestamp::now_secs();
    if let Some(ref old_txid) = norm_replaced {
        guard.vault.spend_locks.replace_tx_lock(
            old_txid,
            &signed.txid,
            signed.spent_outpoints.clone(),
            now,
        )?;
    } else {
        guard
            .vault
            .spend_locks
            .lock_outpoints(&signed.txid, signed.spent_outpoints.clone(), now)?;
    }
    if let Some(chg_idx) = btc_preview.change_index {
        guard
            .vault
            .funding_address_book
            .mark_used(Bip84Chain::Change, chg_idx);
    }
    persist_vault_if_configured(guard).await?;

    let endpoint_override = custom_esplora_url.or_else(|| guard.vault.custom_esplora_url.clone());
    let client = build_esplora_client(endpoint_override)?;

    match client.broadcast_tx(&signed.raw_hex, &signed.txid).await {
        Ok(outcome) => {
            if matches!(outcome, BroadcastOutcome::Ambiguous { .. }) {
                guard.vault.spend_locks.mark_ambiguous(&signed.txid);
            } else if let Some(ref old_txid) = norm_replaced {
                guard
                    .vault
                    .tx_history
                    .retain(|h| !(h.txid.eq_ignore_ascii_case(old_txid) && !h.confirmed));
            }
            guard.vault.record_local_broadcast_history(
                btc_preview.wallet_mode,
                &signed.txid,
                btc_preview.recipient_total_sats,
                signed.fee_sats,
                is_self,
                crate::platform::timestamp::now_secs(),
            );
            persist_vault_if_configured(guard).await?;
            Ok(WireBtcWorkerResponse::BroadcastResult {
                signed: signed_to_wire(&signed),
                outcome: broadcast_to_wire(&outcome),
                snapshot: build_snapshot(guard),
            })
        }
        Err(BtcError::BroadcastRejected(msg)) => {
            guard.vault.spend_locks.release_tx(&signed.txid);
            if let Some(prev) = prev_replaced_lock {
                guard
                    .vault
                    .spend_locks
                    .entries
                    .insert(prev.txid.clone(), prev);
            }
            persist_vault_if_configured(guard).await?;
            Err(BtcError::BroadcastRejected(msg))
        }
        Err(other) => {
            guard.vault.spend_locks.mark_ambiguous(&signed.txid);
            guard.vault.record_local_broadcast_history(
                btc_preview.wallet_mode,
                &signed.txid,
                btc_preview.recipient_total_sats,
                signed.fee_sats,
                is_self,
                crate::platform::timestamp::now_secs(),
            );
            persist_vault_if_configured(guard).await?;
            Err(other)
        }
    }
}

/// Dispatch one BTC L1 engine command directly via `nostrblue-btc` in-process.
pub async fn call(req: WireBtcWorkerRequest) -> Result<WireBtcWorkerResponse, String> {
    dispatch_native(req).await.map_err(|e| e.to_string())
}

async fn dispatch_native(req: WireBtcWorkerRequest) -> BtcResult<WireBtcWorkerResponse> {
    let call_gen = STATE_GEN.load(Ordering::SeqCst);

    // Owner-mismatch guard (except during WipeVault).
    if !matches!(req, WireBtcWorkerRequest::WipeVault { .. }) {
        let active_owner = active_owner_pubkey_hex();
        let mut guard = NATIVE_STATE.lock().await;
        if let Some(ref existing_owner) = guard.owner_pubkey
            && active_owner.as_deref() != Some(existing_owner.as_str())
        {
            log::warn!("BTC native engine owner mismatch; clearing stale in-memory state");
            *guard = NativeBtcState::default();
        }
    }

    match req {
        WireBtcWorkerRequest::InitFundingWallet {
            mnemonic,
            storage_key,
            custom_esplora_url,
        } => {
            let keys = Bip84WalletKeys::from_mnemonic(&mnemonic)?;
            let seed_vec = Zeroizing::new(keys.master_seed().to_vec());
            let loaded_vault = match load_blob_native(&storage_key).await? {
                Some(blob) => BtcVaultState::open(seed_vec.as_slice(), VAULT_DOMAIN_TAG, &blob)
                    .unwrap_or_default(),
                None => BtcVaultState::default(),
            };

            let mut guard = NATIVE_STATE.lock().await;
            if STATE_GEN.load(Ordering::SeqCst) != call_gen {
                return Err(BtcError::Storage(
                    "BTC wallet initialization superseded by logout or account switch".into(),
                ));
            }
            guard.owner_pubkey = active_owner_pubkey_hex();
            guard.storage_key = Some(storage_key);
            guard.vault_key_material = Some(seed_vec);
            guard.funding_keys = Some(keys);

            let existing_nipbc_pk = guard.vault.nipbc_pubkey_hex.clone();
            let existing_nipbc_addr = guard.vault.nipbc_address.clone();
            let existing_nipbc_utxos = guard.vault.nipbc_utxos.clone();
            guard.vault = loaded_vault;
            if guard.vault.nipbc_pubkey_hex.is_none() {
                guard.vault.nipbc_pubkey_hex = existing_nipbc_pk;
                guard.vault.nipbc_address = existing_nipbc_addr;
            }
            if guard.vault.nipbc_utxos.is_empty() && !existing_nipbc_utxos.is_empty() {
                guard.vault.nipbc_utxos = existing_nipbc_utxos;
            }
            if custom_esplora_url.is_some() {
                guard.vault.custom_esplora_url = custom_esplora_url;
            }
            guard.vault.apply_utxo_metadata();
            persist_vault_if_configured(&guard).await?;

            Ok(WireBtcWorkerResponse::State {
                snapshot: build_snapshot(&guard),
                fee_estimates: None,
            })
        }
        WireBtcWorkerRequest::InitNipbcWatchOnly {
            nostr_pubkey_hex,
            storage_key,
            custom_esplora_url,
        } => {
            let watch = NipBcTaprootWatchOnly::from_pubkey_hex(&nostr_pubkey_hex)?;
            let mut guard = NATIVE_STATE.lock().await;
            if STATE_GEN.load(Ordering::SeqCst) != call_gen {
                return Err(BtcError::Storage(
                    "NIP-BC initialization superseded by logout or account switch".into(),
                ));
            }
            guard.owner_pubkey = active_owner_pubkey_hex();
            if guard.storage_key.is_none()
                && let Some(sk) = storage_key
            {
                let existing_blob = load_blob_native(&sk).await.ok().flatten();
                let pub_bytes = watch.internal_pubkey.serialize();
                let outcome = open_nipbc_vault_preserving_metadata(
                    &pub_bytes,
                    None,
                    VAULT_DOMAIN_TAG,
                    existing_blob.as_deref(),
                );
                guard.vault = outcome.vault;
                if outcome.can_persist_to_slot {
                    guard.storage_key = Some(sk);
                    guard.vault_key_material = Some(outcome.canonical_key_material);
                } else {
                    log::warn!("BTC NIP-BC watch-only: preserving unreadable existing vault slot without overwriting");
                }
            }
            guard.vault.nipbc_pubkey_hex = Some(watch.internal_pubkey_hex());
            guard.vault.nipbc_address = Some(watch.address().to_string());
            if custom_esplora_url.is_some() {
                guard.vault.custom_esplora_url = custom_esplora_url;
            }
            guard.nipbc_signer = Some(NipBcSignerMode::WatchOnly(watch));
            guard.vault.apply_utxo_metadata();
            persist_vault_if_configured(&guard).await?;

            Ok(WireBtcWorkerResponse::State {
                snapshot: build_snapshot(&guard),
                fee_estimates: None,
            })
        }
        WireBtcWorkerRequest::InitNipbcSigning {
            nostr_secret_key_hex,
            storage_key,
            custom_esplora_url,
        } => {
            let key = NipBcTaprootKey::from_nostr_secret_hex(&nostr_secret_key_hex)?;
            let mut guard = NATIVE_STATE.lock().await;
            if STATE_GEN.load(Ordering::SeqCst) != call_gen {
                return Err(BtcError::Storage(
                    "NIP-BC signing initialization superseded by logout or account switch".into(),
                ));
            }
            guard.owner_pubkey = active_owner_pubkey_hex();
            if guard.storage_key.is_none()
                && let Some(sk) = storage_key
            {
                let existing_blob = load_blob_native(&sk).await.ok().flatten();
                let pub_bytes = key.internal_pubkey().serialize();
                let outcome = open_nipbc_vault_preserving_metadata(
                    &pub_bytes,
                    Some(key.internal_secret_bytes()),
                    VAULT_DOMAIN_TAG,
                    existing_blob.as_deref(),
                );
                guard.vault = outcome.vault;
                if outcome.can_persist_to_slot {
                    guard.storage_key = Some(sk);
                    guard.vault_key_material = Some(outcome.canonical_key_material);
                } else {
                    log::warn!("BTC NIP-BC signing: preserving unreadable existing vault slot without overwriting");
                }
            }
            guard.vault.nipbc_pubkey_hex = Some(key.watch_only().internal_pubkey_hex());
            guard.vault.nipbc_address = Some(key.address().to_string());
            if custom_esplora_url.is_some() {
                guard.vault.custom_esplora_url = custom_esplora_url;
            }
            guard.nipbc_signer = Some(NipBcSignerMode::LocalKey(key));
            guard.vault.apply_utxo_metadata();
            persist_vault_if_configured(&guard).await?;

            Ok(WireBtcWorkerResponse::State {
                snapshot: build_snapshot(&guard),
                fee_estimates: None,
            })
        }
        WireBtcWorkerRequest::SyncWallet {
            wallet_mode,
            custom_esplora_url,
            gap_limit,
        } => {
            let mut guard = NATIVE_STATE.lock().await;
            let state = &mut *guard;
            if custom_esplora_url.is_some() {
                state.vault.custom_esplora_url = custom_esplora_url;
            }
            let client = build_esplora_client(state.vault.custom_esplora_url.clone())?;
            let filter_mode: Option<WalletMode> = wallet_mode.map(wire_to_wallet_mode);
            let sync_funding =
                filter_mode.is_none() || filter_mode == Some(WalletMode::FundingKeySegwit);
            let sync_nipbc = filter_mode.is_none() || filter_mode == Some(WalletMode::NipBcTaproot);

            let mut all_seen_txs: Vec<EsploraTx> = Vec::new();

            if sync_funding && let Some(ref fk) = state.funding_keys {
                let disc = client
                    .discover_bip84_wallet(fk, gap_limit.unwrap_or(DEFAULT_GAP_LIMIT))
                    .await?;
                if STATE_GEN.load(Ordering::SeqCst) != call_gen {
                    return Err(BtcError::Transport("Sync superseded by logout".into()));
                }
                state.vault.funding_utxos = disc.utxos;
                state.vault.funding_address_book.next_receive_index = state
                    .vault
                    .funding_address_book
                    .next_receive_index
                    .max(disc.next_receive_index);
                state.vault.funding_address_book.next_change_index = state
                    .vault
                    .funding_address_book
                    .next_change_index
                    .max(disc.next_change_index);
                for pair in disc.used_indices {
                    state
                        .vault
                        .funding_address_book
                        .used_address_indices
                        .insert(pair);
                }
                for pair in disc.spent_indices {
                    state
                        .vault
                        .funding_address_book
                        .spent_address_indices
                        .insert(pair);
                }
                if disc.tip_height > state.vault.tip_height {
                    state.vault.tip_height = disc.tip_height;
                }

                // Collect owned BIP-84 scripts across discovered external & change ranges for history classification.
                let mut owned_scripts = HashSet::new();
                for idx in 0..state
                    .vault
                    .funding_address_book
                    .next_receive_index
                    .max(1)
                {
                    if let Ok(d) = fk.derive_address(Bip84Chain::External, idx) {
                        owned_scripts.insert(d.script_pubkey_hex.to_ascii_lowercase());
                    }
                }
                for idx in 0..state.vault.funding_address_book.next_change_index.max(1) {
                    if let Ok(d) = fk.derive_address(Bip84Chain::Change, idx) {
                        owned_scripts.insert(d.script_pubkey_hex.to_ascii_lowercase());
                    }
                }
                state.vault.merge_esplora_txs_into_history(
                    &disc.txs,
                    WalletMode::FundingKeySegwit,
                    &owned_scripts,
                );
                all_seen_txs.extend(disc.txs);
            }

            if sync_nipbc && let Some(ref signer) = state.nipbc_signer {
                let watch = signer.watch_only();
                let (utxos, txs, tip) = client.scan_nipbc_address(watch).await?;
                if STATE_GEN.load(Ordering::SeqCst) != call_gen {
                    return Err(BtcError::Transport("Sync superseded by logout".into()));
                }
                state.vault.nipbc_utxos = utxos;
                if tip > state.vault.tip_height {
                    state.vault.tip_height = tip;
                }
                let mut owned_scripts = HashSet::new();
                owned_scripts.insert(hex::encode(watch.script_pubkey().as_bytes()));
                state.vault.merge_esplora_txs_into_history(
                    &txs,
                    WalletMode::NipBcTaproot,
                    &owned_scripts,
                );
                all_seen_txs.extend(txs);
            }

            let seen_refs: Vec<&EsploraTx> = all_seen_txs.iter().collect();
            state.vault.reconcile_spend_locks(&seen_refs);

            let fee_estimates = client
                .fetch_fee_estimates()
                .await
                .ok()
                .map(fee_estimates_to_wire);
            state.vault.last_sync_secs = Some(crate::platform::timestamp::now_secs());
            state.vault.apply_utxo_metadata();
            persist_vault_if_configured(state).await?;

            Ok(WireBtcWorkerResponse::State {
                snapshot: build_snapshot(state),
                fee_estimates,
            })
        }
        WireBtcWorkerRequest::GetState => {
            let guard = NATIVE_STATE.lock().await;
            Ok(WireBtcWorkerResponse::State {
                snapshot: build_snapshot(&guard),
                fee_estimates: None,
            })
        }
        WireBtcWorkerRequest::NextReceiveAddress { allocate } => {
            let mut guard = NATIVE_STATE.lock().await;
            let idx = if allocate {
                guard.vault.funding_address_book.allocate_next_receive()
            } else {
                guard.vault.funding_address_book.peek_fresh_receive_index()
            };
            let fk = guard.funding_keys.as_ref().ok_or_else(|| {
                BtcError::InvalidArgument("Funding Key BTC wallet is not initialized".into())
            })?;
            let derived = fk.derive_address(Bip84Chain::External, idx)?;
            let reuse_warning = guard
                .vault
                .funding_address_book
                .check_reuse_warning(Bip84Chain::External, idx)
                .map(str::to_string);
            if allocate {
                persist_vault_if_configured(&guard).await?;
            }
            Ok(WireBtcWorkerResponse::Address {
                address: derived.address,
                index: idx,
                reuse_warning,
                snapshot: build_snapshot(&guard),
            })
        }
        WireBtcWorkerRequest::PreviewSend {
            wallet_mode,
            recipients,
            fee_rate_sat_vb,
            enable_rbf,
        }
        | WireBtcWorkerRequest::BuildUnsignedPsbt {
            wallet_mode,
            recipients,
            fee_rate_sat_vb,
            enable_rbf,
        } => {
            let guard = NATIVE_STATE.lock().await;
            let mode = wire_to_wallet_mode(wallet_mode);
            let utxos = match mode {
                WalletMode::FundingKeySegwit => &guard.vault.funding_utxos,
                WalletMode::NipBcTaproot => &guard.vault.nipbc_utxos,
            };
            let chg_idx = guard.vault.funding_address_book.peek_fresh_change_index();
            let btc_recipients: Vec<SendRecipient> = recipients
                .into_iter()
                .map(|r| SendRecipient {
                    address: r.address,
                    amount_sats: r.amount_sats,
                })
                .collect();
            let preview = build_send_plan(
                mode,
                utxos,
                &guard.vault.spend_locks,
                &btc_recipients,
                fee_rate_sat_vb,
                enable_rbf,
                chg_idx,
                guard.funding_keys.as_ref(),
                guard.nipbc_signer.as_ref().map(NipBcSignerMode::watch_only),
                guard
                    .nipbc_signer
                    .as_ref()
                    .and_then(NipBcSignerMode::as_local_key),
            )?;
            Ok(WireBtcWorkerResponse::Preview {
                preview: Box::new(preview_to_wire(&preview)),
            })
        }
        WireBtcWorkerRequest::SignAndBroadcast {
            preview,
            custom_esplora_url,
            max_fee_sats,
            max_fee_rate_sat_vb,
            replaces_txid,
        } => {
            let mut guard = NATIVE_STATE.lock().await;
            let btc_preview = wire_to_preview(&preview);
            sign_and_broadcast_preview_locked(
                &mut guard,
                &btc_preview,
                custom_esplora_url,
                max_fee_sats,
                max_fee_rate_sat_vb,
                replaces_txid.as_deref(),
                false,
            )
            .await
        }
        WireBtcWorkerRequest::ExecuteSweepNipbcToFunding {
            preview,
            custom_esplora_url,
            max_fee_sats,
            max_fee_rate_sat_vb,
        } => {
            let mut guard = NATIVE_STATE.lock().await;
            let btc_preview = wire_to_preview(&preview);
            sign_and_broadcast_preview_locked(
                &mut guard,
                &btc_preview,
                custom_esplora_url,
                max_fee_sats,
                max_fee_rate_sat_vb,
                None,
                true,
            )
            .await
        }
        WireBtcWorkerRequest::FinalizeAndBroadcastPsbt {
            psbt_input,
            sign_locally,
            expected_unsigned_psbt,
            replaces_txid,
            custom_esplora_url,
            max_fee_sats,
            max_fee_rate_sat_vb,
        } => {
            let mut guard = NATIVE_STATE.lock().await;
            let decoded = decode_psbt_any(&psbt_input)?;
            let mut psbt = if let Some(ref expected_str) = expected_unsigned_psbt {
                let expected = decode_psbt_any(expected_str)?;
                combine_signed_psbt_with_expected(&decoded, &expected)?
            } else {
                decoded
            };
            let policy = make_policy(&guard, max_fee_sats, max_fee_rate_sat_vb);
            let summary = if sign_locally {
                sign_psbt(
                    &mut psbt,
                    guard.funding_keys.as_ref(),
                    guard
                        .nipbc_signer
                        .as_ref()
                        .and_then(NipBcSignerMode::as_local_key),
                    &policy,
                )?
            } else {
                inspect_and_verify_psbt(
                    &mut psbt,
                    guard.funding_keys.as_ref(),
                    guard.nipbc_signer.as_ref().map(NipBcSignerMode::watch_only),
                    &policy,
                )?
            };

            let wallet_mode = if summary
                .inputs
                .iter()
                .any(|i| matches!(i.verified_derivation, Some(UtxoDerivation::NipBcTaproot)))
            {
                WalletMode::NipBcTaproot
            } else {
                WalletMode::FundingKeySegwit
            };

            let tx = finalize_psbt(&mut psbt)?;
            let txid = tx.compute_txid().to_string();
            let vbytes = tx.vsize().max(1);
            let raw_hex = consensus_encode::serialize_hex(&tx);
            let spent_outpoints: Vec<String> = summary
                .inputs
                .iter()
                .map(|i| format!("{}:{}", i.txid.to_ascii_lowercase(), i.vout))
                .collect();

            let norm_replaced = replaces_txid
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            let prev_replaced_lock = norm_replaced
                .as_deref()
                .and_then(|old| guard.vault.spend_locks.entries.get(old).cloned());

            let now = crate::platform::timestamp::now_secs();
            if let Some(ref old_txid) = norm_replaced {
                guard.vault.spend_locks.replace_tx_lock(
                    old_txid,
                    &txid,
                    spent_outpoints.clone(),
                    now,
                )?;
            } else {
                guard
                    .vault
                    .spend_locks
                    .lock_outpoints(&txid, spent_outpoints.clone(), now)?;
            }
            for out in &summary.outputs {
                if let Some(VerifiedOutputDerivation::Bip84 {
                    chain: Bip84Chain::Change,
                    index,
                }) = out.verified_derivation
                {
                    guard
                        .vault
                        .funding_address_book
                        .mark_used(Bip84Chain::Change, index);
                }
            }
            persist_vault_if_configured(&guard).await?;

            let endpoint_override =
                custom_esplora_url.or_else(|| guard.vault.custom_esplora_url.clone());
            let client = build_esplora_client(endpoint_override)?;
            let signed = SignedBtcTx {
                txid: txid.clone(),
                raw_hex: raw_hex.clone(),
                fee_sats: summary.fee_sats,
                vbytes,
                effective_fee_rate: (summary.fee_sats as f64) / (vbytes as f64),
                spent_outpoints,
            };

            match client.broadcast_tx(&raw_hex, &txid).await {
                Ok(outcome) => {
                    if matches!(outcome, BroadcastOutcome::Ambiguous { .. }) {
                        guard.vault.spend_locks.mark_ambiguous(&txid);
                    } else if let Some(ref old_txid) = norm_replaced {
                        guard.vault.tx_history.retain(|h| {
                            !(h.txid.eq_ignore_ascii_case(old_txid) && !h.confirmed)
                        });
                    }
                    let is_self = summary.external_spend_sats == 0;
                    guard.vault.record_local_broadcast_history(
                        wallet_mode,
                        &txid,
                        summary.external_spend_sats,
                        summary.fee_sats,
                        is_self,
                        crate::platform::timestamp::now_secs(),
                    );
                    persist_vault_if_configured(&guard).await?;
                    Ok(WireBtcWorkerResponse::BroadcastResult {
                        signed: signed_to_wire(&signed),
                        outcome: broadcast_to_wire(&outcome),
                        snapshot: build_snapshot(&guard),
                    })
                }
                Err(BtcError::BroadcastRejected(msg)) => {
                    guard.vault.spend_locks.release_tx(&txid);
                    if let Some(prev) = prev_replaced_lock {
                        guard
                            .vault
                            .spend_locks
                            .entries
                            .insert(prev.txid.clone(), prev);
                    }
                    persist_vault_if_configured(&guard).await?;
                    Err(BtcError::BroadcastRejected(msg))
                }
                Err(other) => {
                    guard.vault.spend_locks.mark_ambiguous(&txid);
                    persist_vault_if_configured(&guard).await?;
                    Err(other)
                }
            }
        }
        WireBtcWorkerRequest::PreviewSweepNipbcToFunding { fee_rate_sat_vb } => {
            let guard = NATIVE_STATE.lock().await;
            let fk = guard.funding_keys.as_ref().ok_or_else(|| {
                BtcError::InvalidArgument(
                    "Funding Key BTC wallet must be initialized to receive sweep".into(),
                )
            })?;
            let watch = guard
                .nipbc_signer
                .as_ref()
                .map(NipBcSignerMode::watch_only)
                .ok_or_else(|| {
                    BtcError::InvalidArgument("NIP-BC Taproot wallet is not initialized".into())
                })?;
            let dest_idx = guard.vault.funding_address_book.peek_fresh_receive_index();
            let dest_addr = fk.derive_address(Bip84Chain::External, dest_idx)?.address;
            let preview = build_sweep_plan(
                WalletMode::NipBcTaproot,
                &guard.vault.nipbc_utxos,
                &guard.vault.spend_locks,
                &dest_addr,
                fee_rate_sat_vb,
                Some(fk),
                Some(watch),
            )?;
            Ok(WireBtcWorkerResponse::Preview {
                preview: Box::new(preview_to_wire(&preview)),
            })
        }
        WireBtcWorkerRequest::BumpFeeRbf {
            original_tx_hex,
            original_inputs,
            wallet_mode,
            new_fee_rate_sat_vb,
            change_output_index,
            change_index,
            uses_silent_payment,
            sign_and_broadcast,
            custom_esplora_url,
        } => {
            let mut guard = NATIVE_STATE.lock().await;
            let mode = wire_to_wallet_mode(wallet_mode);
            let extra_utxos: Vec<BtcUtxo> = match mode {
                WalletMode::FundingKeySegwit => &guard.vault.funding_utxos,
                WalletMode::NipBcTaproot => &guard.vault.nipbc_utxos,
            }
            .iter()
            .filter(|u| !u.frozen && !guard.vault.spend_locks.is_locked(&u.outpoint_key()))
            .cloned()
            .collect();
            let fallback_change_index = (mode == WalletMode::FundingKeySegwit)
                .then(|| guard.vault.funding_address_book.peek_fresh_change_index());
            let btc_inputs: Vec<BtcUtxo> = original_inputs.iter().map(wire_to_utxo).collect();
            let preview = build_rbf_bump(
                &original_tx_hex,
                &btc_inputs,
                mode,
                new_fee_rate_sat_vb,
                change_output_index,
                change_index,
                fallback_change_index,
                uses_silent_payment,
                &extra_utxos,
                guard.funding_keys.as_ref(),
                guard.nipbc_signer.as_ref().map(NipBcSignerMode::watch_only),
            )?;
            if !sign_and_broadcast {
                return Ok(WireBtcWorkerResponse::Preview {
                    preview: Box::new(preview_to_wire(&preview)),
                });
            }
            let raw_orig = hex::decode(original_tx_hex.trim())
                .map_err(|e| BtcError::InvalidTransaction(format!("invalid original tx hex: {e}")))?;
            let orig_tx: Transaction = consensus_encode::deserialize(&raw_orig)
                .map_err(|e| BtcError::InvalidTransaction(format!("invalid original tx: {e}")))?;
            let orig_txid = orig_tx.compute_txid().to_string();
            let max_fee = Some(preview.fee_sats);
            sign_and_broadcast_preview_locked(
                &mut guard,
                &preview,
                custom_esplora_url,
                max_fee,
                None,
                Some(&orig_txid),
                false,
            )
            .await
        }
        WireBtcWorkerRequest::ReleaseSpendLock {
            txid,
            force,
            custom_esplora_url,
        } => {
            let mut guard = NATIVE_STATE.lock().await;
            let norm_txid = txid.trim().to_ascii_lowercase();
            let Some(entry) = guard.vault.spend_locks.entries.get(&norm_txid).cloned() else {
                return Ok(WireBtcWorkerResponse::State {
                    snapshot: build_snapshot(&guard),
                    fee_estimates: None,
                });
            };
            if !entry.ambiguous && !force {
                return Err(BtcError::UtxoLocked(
                    "Only ambiguous spend locks can be released manually; run Sync to reconcile normal pending transactions.".into(),
                ));
            }
            let endpoint_override =
                custom_esplora_url.or_else(|| guard.vault.custom_esplora_url.clone());
            let client = build_esplora_client(endpoint_override)?;
            let tx_status = client.check_tx_status(&norm_txid).await?;
            if STATE_GEN.load(Ordering::SeqCst) != call_gen {
                return Err(BtcError::Transport(
                    "Spend lock release superseded by logout".into(),
                ));
            }
            match tx_status {
                TxLookupStatus::Confirmed { .. } => {
                    guard.vault.spend_locks.release_tx(&norm_txid);
                    persist_vault_if_configured(&guard).await?;
                    Ok(WireBtcWorkerResponse::State {
                        snapshot: build_snapshot(&guard),
                        fee_estimates: None,
                    })
                }
                TxLookupStatus::InMempool => {
                    if let Some(lock_entry) = guard.vault.spend_locks.entries.get_mut(&norm_txid) {
                        lock_entry.ambiguous = false;
                    }
                    persist_vault_if_configured(&guard).await?;
                    Err(BtcError::UtxoLocked(
                        "Transaction is currently in the Bitcoin mempool (unconfirmed). Ambiguous flag cleared, but inputs stay locked until confirmed.".into(),
                    ))
                }
                TxLookupStatus::NotFound => {
                    let live_outpoints: HashSet<String> = guard
                        .vault
                        .funding_utxos
                        .iter()
                        .chain(guard.vault.nipbc_utxos.iter())
                        .map(BtcUtxo::outpoint_key)
                        .collect();
                    if !force
                        && !entry
                            .outpoints
                            .iter()
                            .all(|op| live_outpoints.contains(op))
                    {
                        return Err(BtcError::UtxoLocked(
                            "Transaction returned HTTP 404 on Esplora, but not all locked UTXOs appear unspent in the current snapshot. Run Sync first to verify UTXO status.".into(),
                        ));
                    }
                    guard.vault.spend_locks.release_tx(&norm_txid);
                    guard.vault.tx_history.retain(|h| {
                        !(h.txid.eq_ignore_ascii_case(&norm_txid) && !h.confirmed)
                    });
                    persist_vault_if_configured(&guard).await?;
                    Ok(WireBtcWorkerResponse::State {
                        snapshot: build_snapshot(&guard),
                        fee_estimates: None,
                    })
                }
            }
        }
        WireBtcWorkerRequest::ScanAndSweepLegacyMnemonic {
            mnemonic,
            fee_rate_sat_vb,
            execute,
            gap_limit,
            custom_esplora_url,
            max_fee_sats,
        } => {
            let mut guard = NATIVE_STATE.lock().await;
            let fk = guard.funding_keys.as_ref().ok_or_else(|| {
                BtcError::InvalidArgument(
                    "Active Funding Key BTC wallet must be initialized to receive a legacy sweep."
                        .into(),
                )
            })?;
            let dest_idx = guard.vault.funding_address_book.peek_fresh_receive_index();
            let dest_addr = fk.derive_address(Bip84Chain::External, dest_idx)?.address;
            let endpoint_override =
                custom_esplora_url.or_else(|| guard.vault.custom_esplora_url.clone());
            let client = build_esplora_client(endpoint_override)?;
            let result = scan_and_sweep_legacy_mnemonic(
                &client,
                &mnemonic,
                &dest_addr,
                fee_rate_sat_vb,
                gap_limit.unwrap_or(DEFAULT_GAP_LIMIT),
                execute,
                max_fee_sats,
            )
            .await?;
            if STATE_GEN.load(Ordering::SeqCst) != call_gen {
                return Err(BtcError::Transport("Legacy sweep superseded by logout".into()));
            }
            if execute && let Some(ref signed) = result.signed {
                guard
                    .vault
                    .funding_address_book
                    .mark_used(Bip84Chain::External, dest_idx);
                guard.vault.record_local_incoming_history(
                    WalletMode::FundingKeySegwit,
                    &signed.txid,
                    result.sweepable_sats,
                    signed.fee_sats,
                    crate::platform::timestamp::now_secs(),
                );
                persist_vault_if_configured(&guard).await?;
            }
            Ok(WireBtcWorkerResponse::LegacySweepResult {
                result: Box::new(legacy_sweep_to_wire(&result)),
                snapshot: build_snapshot(&guard),
            })
        }
        WireBtcWorkerRequest::SetUtxoFrozen { outpoint, frozen } => {
            let mut guard = NATIVE_STATE.lock().await;
            guard.vault.set_utxo_frozen(&outpoint, frozen);
            persist_vault_if_configured(&guard).await?;
            Ok(WireBtcWorkerResponse::State {
                snapshot: build_snapshot(&guard),
                fee_estimates: None,
            })
        }
        WireBtcWorkerRequest::SetUtxoLabel { outpoint, label } => {
            let mut guard = NATIVE_STATE.lock().await;
            guard.vault.set_utxo_label(&outpoint, label);
            persist_vault_if_configured(&guard).await?;
            Ok(WireBtcWorkerResponse::State {
                snapshot: build_snapshot(&guard),
                fee_estimates: None,
            })
        }
        WireBtcWorkerRequest::VerifyOnchainZapTx {
            txid,
            recipient_pubkey_hex,
            min_sats,
            custom_esplora_url,
        } => {
            let spk = derive_nostr_taproot_script_pubkey(&recipient_pubkey_hex)?;
            let spk_hex = hex::encode(spk);
            let endpoint_override = if custom_esplora_url.is_some() {
                custom_esplora_url
            } else {
                let guard = NATIVE_STATE.lock().await;
                guard.vault.custom_esplora_url.clone()
            };
            let client = build_esplora_client(endpoint_override)?;
            let verification = client
                .verify_onchain_zap_tx(&txid, &spk_hex, min_sats)
                .await?;
            Ok(WireBtcWorkerResponse::ZapVerification {
                verification: verification_to_wire(&verification),
            })
        }
        WireBtcWorkerRequest::WipeVault {
            storage_key,
            storage_prefix,
        } => {
            let mut guard = NATIVE_STATE.lock().await;
            if let Some(prefix) = storage_prefix {
                delete_prefix_native(&prefix).await?;
            }
            if let Some(key) = storage_key.or_else(|| guard.storage_key.clone()) {
                delete_blob_native(&key).await?;
            }
            *guard = NativeBtcState::default();
            Ok(WireBtcWorkerResponse::Wiped)
        }
    }
}

// ─── Explicit compile-time-checked wire <-> nostrblue-btc conversions ────────

fn wire_to_wallet_mode(m: WireWalletMode) -> WalletMode {
    match m {
        WireWalletMode::FundingKeySegwit => WalletMode::FundingKeySegwit,
        WireWalletMode::NipBcTaproot => WalletMode::NipBcTaproot,
    }
}

fn wallet_mode_to_wire(m: WalletMode) -> WireWalletMode {
    match m {
        WalletMode::FundingKeySegwit => WireWalletMode::FundingKeySegwit,
        WalletMode::NipBcTaproot => WireWalletMode::NipBcTaproot,
    }
}

fn wire_to_chain(c: WireBip84Chain) -> Bip84Chain {
    match c {
        WireBip84Chain::External => Bip84Chain::External,
        WireBip84Chain::Change => Bip84Chain::Change,
    }
}

fn chain_to_wire(c: Bip84Chain) -> WireBip84Chain {
    match c {
        Bip84Chain::External => WireBip84Chain::External,
        Bip84Chain::Change => WireBip84Chain::Change,
    }
}

fn wire_to_derivation(d: &WireUtxoDerivation) -> UtxoDerivation {
    match d {
        WireUtxoDerivation::Bip84 { chain, index } => UtxoDerivation::Bip84 {
            chain: wire_to_chain(*chain),
            index: *index,
        },
        WireUtxoDerivation::NipBcTaproot => UtxoDerivation::NipBcTaproot,
    }
}

fn derivation_to_wire(d: &UtxoDerivation) -> WireUtxoDerivation {
    match d {
        UtxoDerivation::Bip84 { chain, index } => WireUtxoDerivation::Bip84 {
            chain: chain_to_wire(*chain),
            index: *index,
        },
        UtxoDerivation::NipBcTaproot => WireUtxoDerivation::NipBcTaproot,
    }
}

fn wire_to_utxo(u: &WireBtcUtxo) -> BtcUtxo {
    BtcUtxo {
        txid: u.txid.clone(),
        vout: u.vout,
        value_sats: u.value_sats,
        script_pubkey_hex: u.script_pubkey_hex.clone(),
        address: u.address.clone(),
        confirmed: u.confirmed,
        block_height: u.block_height,
        derivation: wire_to_derivation(&u.derivation),
        frozen: u.frozen,
        label: u.label.clone(),
    }
}

fn utxo_to_wire(u: &BtcUtxo) -> WireBtcUtxo {
    WireBtcUtxo {
        txid: u.txid.clone(),
        vout: u.vout,
        value_sats: u.value_sats,
        script_pubkey_hex: u.script_pubkey_hex.clone(),
        address: u.address.clone(),
        confirmed: u.confirmed,
        block_height: u.block_height,
        derivation: derivation_to_wire(&u.derivation),
        frozen: u.frozen,
        label: u.label.clone(),
    }
}

fn wire_to_preview(p: &WireSendPlanPreview) -> SendPlanPreview {
    SendPlanPreview {
        wallet_mode: wire_to_wallet_mode(p.wallet_mode),
        selected_inputs: p.selected_inputs.iter().map(wire_to_utxo).collect(),
        resolved_outputs: p
            .resolved_outputs
            .iter()
            .map(|o| PlannedOutput {
                original_target: o.original_target.clone(),
                resolved_address: o.resolved_address.clone(),
                script_pubkey_hex: o.script_pubkey_hex.clone(),
                amount_sats: o.amount_sats,
                is_silent_payment: o.is_silent_payment,
            })
            .collect(),
        total_input_sats: p.total_input_sats,
        recipient_total_sats: p.recipient_total_sats,
        change_sats: p.change_sats,
        change_address: p.change_address.clone(),
        change_index: p.change_index,
        fee_sats: p.fee_sats,
        vbytes: p.vbytes,
        effective_fee_rate: p.effective_fee_rate,
        absorbed_dust_sats: p.absorbed_dust_sats,
        is_rbf_enabled: p.is_rbf_enabled,
        uses_silent_payment: p.uses_silent_payment,
        unsigned_psbt_base64: p.unsigned_psbt_base64.clone(),
    }
}

fn preview_to_wire(p: &SendPlanPreview) -> WireSendPlanPreview {
    WireSendPlanPreview {
        wallet_mode: wallet_mode_to_wire(p.wallet_mode),
        selected_inputs: p.selected_inputs.iter().map(utxo_to_wire).collect(),
        resolved_outputs: p
            .resolved_outputs
            .iter()
            .map(|o| WirePlannedOutput {
                original_target: o.original_target.clone(),
                resolved_address: o.resolved_address.clone(),
                script_pubkey_hex: o.script_pubkey_hex.clone(),
                amount_sats: o.amount_sats,
                is_silent_payment: o.is_silent_payment,
            })
            .collect(),
        total_input_sats: p.total_input_sats,
        recipient_total_sats: p.recipient_total_sats,
        change_sats: p.change_sats,
        change_address: p.change_address.clone(),
        change_index: p.change_index,
        fee_sats: p.fee_sats,
        vbytes: p.vbytes,
        effective_fee_rate: p.effective_fee_rate,
        absorbed_dust_sats: p.absorbed_dust_sats,
        is_rbf_enabled: p.is_rbf_enabled,
        uses_silent_payment: p.uses_silent_payment,
        unsigned_psbt_base64: p.unsigned_psbt_base64.clone(),
    }
}

fn signed_to_wire(s: &SignedBtcTx) -> WireSignedBtcTx {
    WireSignedBtcTx {
        txid: s.txid.clone(),
        raw_hex: s.raw_hex.clone(),
        fee_sats: s.fee_sats,
        vbytes: s.vbytes,
        effective_fee_rate: s.effective_fee_rate,
        spent_outpoints: s.spent_outpoints.clone(),
    }
}

fn broadcast_to_wire(o: &BroadcastOutcome) -> WireBroadcastOutcome {
    match o {
        BroadcastOutcome::ConfirmedBroadcast { txid, endpoint } => {
            WireBroadcastOutcome::ConfirmedBroadcast {
                txid: txid.clone(),
                endpoint: endpoint.clone(),
            }
        }
        BroadcastOutcome::Ambiguous { txid, reason } => WireBroadcastOutcome::Ambiguous {
            txid: txid.clone(),
            reason: reason.clone(),
        },
    }
}

fn fee_estimates_to_wire(f: FeeRateEstimates) -> WireFeeRateEstimates {
    WireFeeRateEstimates {
        slow_sat_vb: f.slow_sat_vb,
        normal_sat_vb: f.normal_sat_vb,
        fast_sat_vb: f.fast_sat_vb,
        minimum_sat_vb: f.minimum_sat_vb,
    }
}

fn verification_to_wire(v: &OnchainZapVerification) -> WireOnchainZapVerification {
    WireOnchainZapVerification {
        txid: v.txid.clone(),
        paid_sats: v.paid_sats,
        meets_min_sats: v.meets_min_sats,
        confirmed: v.confirmed,
        confirmations: v.confirmations,
        block_height: v.block_height,
        spv_verified: v.spv_verified,
    }
}

fn legacy_sweep_to_wire(r: &LegacyMnemonicSweepResult) -> WireLegacyMnemonicSweepResult {
    WireLegacyMnemonicSweepResult {
        master_fingerprint: r.master_fingerprint.clone(),
        utxo_count: r.utxo_count,
        total_found_sats: r.total_found_sats,
        sweepable_sats: r.sweepable_sats,
        fee_sats: r.fee_sats,
        destination_address: r.destination_address.clone(),
        preview: r.preview.as_ref().map(preview_to_wire),
        signed: r.signed.as_ref().map(signed_to_wire),
        outcome: r.outcome.as_ref().map(broadcast_to_wire),
        note: r.note.clone(),
    }
}

fn address_book_to_wire(b: &Bip84AddressBookState) -> WireBip84AddressBookState {
    WireBip84AddressBookState {
        next_receive_index: b.next_receive_index,
        next_change_index: b.next_change_index,
        spent_address_indices: b.spent_address_indices.clone(),
        used_address_indices: b.used_address_indices.clone(),
    }
}

fn spend_locks_to_wire(t: &SpendLockTable) -> WireSpendLockTable {
    WireSpendLockTable {
        entries: t
            .entries
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    WireSpendLockEntry {
                        txid: v.txid.clone(),
                        outpoints: v.outpoints.clone(),
                        locked_at_secs: v.locked_at_secs,
                        ambiguous: v.ambiguous,
                    },
                )
            })
            .collect(),
    }
}

fn tx_dir_to_wire(d: BtcTxDirection) -> WireBtcTxDirection {
    match d {
        BtcTxDirection::Incoming => WireBtcTxDirection::Incoming,
        BtcTxDirection::Outgoing => WireBtcTxDirection::Outgoing,
        BtcTxDirection::SelfTransfer => WireBtcTxDirection::SelfTransfer,
    }
}

fn vault_to_wire(v: &BtcVaultState) -> WireBtcVaultState {
    WireBtcVaultState {
        version: v.version,
        funding_address_book: address_book_to_wire(&v.funding_address_book),
        funding_utxos: v.funding_utxos.iter().map(utxo_to_wire).collect(),
        nipbc_pubkey_hex: v.nipbc_pubkey_hex.clone(),
        nipbc_address: v.nipbc_address.clone(),
        nipbc_utxos: v.nipbc_utxos.iter().map(utxo_to_wire).collect(),
        spend_locks: spend_locks_to_wire(&v.spend_locks),
        utxo_labels: v.utxo_labels.clone(),
        frozen_utxos: v.frozen_utxos.clone(),
        tx_history: v
            .tx_history
            .iter()
            .map(|h| WireBtcTxHistoryEntry {
                txid: h.txid.clone(),
                wallet_mode: wallet_mode_to_wire(h.wallet_mode),
                direction: tx_dir_to_wire(h.direction),
                net_sats: h.net_sats,
                fee_sats: h.fee_sats,
                confirmed: h.confirmed,
                block_height: h.block_height,
                block_time: h.block_time,
                memo: h.memo.clone(),
            })
            .collect(),
        custom_esplora_url: v.custom_esplora_url.clone(),
        tip_height: v.tip_height,
        last_sync_secs: v.last_sync_secs,
    }
}
