//! Stateful CDK 0.18.8 wallet engine host and typed RPC dispatcher.
//!
//! Runs identically inside:
//! - Native Desktop / FOSS Android (`nostrblue-wallets-ui::stores::cashu::engine_client`)
//! - Lazy Web Worker sidecar (`crates/cashu-wasm` → `/cashu-worker.js`)

use std::collections::{HashMap, HashSet};
use std::str::FromStr;
use std::sync::Arc;

use cdk::amount::{Amount, SplitTarget};
use cdk::mint_url::MintUrl;
use cdk::nuts::{
    CheckStateRequest, Conditions, CurrencyUnit, Id, KeySetInfo, MeltOptions, MeltQuoteState,
    MintInfo, MintQuoteState, P2PKWitness, PaymentMethod, Proof, ProofDleq, ProofState,
    PublicKey as CdkPublicKey, SecretKey as CdkSecretKey, SigFlag, SpendingConditions, State,
    Token, Witness,
};
use cdk::secret::Secret;
use cdk::types::ProofInfo;
use cdk::wallet::{
    HttpClient, MeltQuote, MintConnector, MintQuote, NUT13Options, ReceiveOptions, SendKind,
    SendMemo, SendOptions, Wallet, WalletConfig, WalletRepository, WalletRepositoryBuilder,
};
use cdk_common::database::WalletDatabase;
use cdk_common::nut00::KnownMethod;
use cdk_common::wallet::{
    KeysetLoadPolicy, OperationData, SendSagaState, Transaction, TransactionDirection,
    TransactionStatus, Wallet as CdkWalletTrait, WalletSagaState,
};
use nostrblue_protocol::cashu_types::{
    strip_cashu_uri_prefix, CashuDleqData, CashuEngineError, CashuErrorKind, CashuFinalizeMeltsDto,
    CashuHealthStoreSnapshotDto, CashuKeysetInfoDto, CashuMeltFeePreviewDto, CashuMeltOutcomeDto,
    CashuMeltQuoteDto, CashuMeltQuoteState, CashuMintInfoDto, CashuMintQuoteDto,
    CashuMintQuoteState, CashuMintRestoreDto, CashuMintedQuotesDto, CashuMppLegInput,
    CashuMppLegResult, CashuNativePendingTxDto, CashuNonSpentPartitionDto, CashuOnchainFeeOptionDto,
    CashuP2pkLockDto, CashuPendingSendSagaDto, CashuProofDto, CashuProofInfoDto, CashuProofState,
    CashuProofStateEntry, CashuReceiveResultDto, CashuSagaRecoveryDto, CashuSendResultDto,
    CashuSpendingConditionsSpec, CashuTokenPreviewDto, CashuWorkerOutcome, CashuWorkerRequest,
    CashuWorkerResponse,
};
use zeroize::Zeroize;

use crate::localstore::EngineLocalstore;

const NUT20_QUOTE_COUNTER_NAMESPACE: &str = "nut20_quote";
const NUT20_KEY_SEARCH_INITIAL_GAP: u32 = 64;
const NUT20_KEY_SEARCH_MAX_LIMIT: u32 = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
struct LocalstoreIdentity {
    account_pubkey_hex: Option<String>,
    seed_tag: Option<String>,
    data_dir: Option<String>,
}

/// Stateful Cashu CDK engine host owning the active `WalletRepository` and
/// `EngineLocalstore`.
#[derive(Default)]
pub struct CashuEngineHost {
    repo: Option<Arc<WalletRepository>>,
    localstore: Option<EngineLocalstore>,
    localstore_identity: Option<LocalstoreIdentity>,
    proxy_url: Option<String>,
}

impl CashuEngineHost {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_initialized(&self) -> bool {
        self.repo.is_some()
    }

    pub fn owner_pubkey(&self) -> Option<&str> {
        self.localstore_identity
            .as_ref()
            .and_then(|id| id.account_pubkey_hex.as_deref())
    }

    /// Synchronously drop the active `WalletRepository` and close/drop the
    /// underlying `EngineLocalstore` (releasing any native redb file lock).
    pub fn close_sync(&mut self) {
        self.repo = None;
        if let Some(ls) = self.localstore.take() {
            ls.close();
        }
        self.localstore_identity = None;
        self.proxy_url = None;
    }

    #[cfg(feature = "native")]
    pub fn wallet_repo(&self) -> Option<Arc<WalletRepository>> {
        self.repo.clone()
    }

    /// Execute one [`CashuWorkerRequest`] and return a typed [`CashuWorkerOutcome`].
    pub async fn dispatch(&mut self, req: CashuWorkerRequest) -> CashuWorkerOutcome {
        match self.dispatch_inner(req).await {
            Ok(response) => CashuWorkerOutcome::Ok { response },
            Err(error) => CashuWorkerOutcome::Err { error },
        }
    }

    async fn dispatch_inner(
        &mut self,
        req: CashuWorkerRequest,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        match req {
            CashuWorkerRequest::Init {
                seed_hex,
                account_pubkey_hex,
                seed_tag,
                initial_mints,
                proxy_url,
                data_dir,
                legacy_claimed_on_host,
                legacy_per_account_claimed_on_host,
            } => {
                self.handle_init(
                    seed_hex,
                    account_pubkey_hex,
                    seed_tag,
                    initial_mints,
                    proxy_url,
                    data_dir,
                    legacy_claimed_on_host,
                    legacy_per_account_claimed_on_host,
                )
                .await
            }
            CashuWorkerRequest::Close => {
                self.close_sync();
                Ok(CashuWorkerResponse::Unit)
            }
            CashuWorkerRequest::HasMint { mint_url } => {
                let Some(repo) = &self.repo else {
                    return Ok(CashuWorkerResponse::Bool { value: false });
                };
                let Ok(parsed) = parse_mint_url(&mint_url) else {
                    return Ok(CashuWorkerResponse::Bool { value: false });
                };
                Ok(CashuWorkerResponse::Bool {
                    value: repo.has_mint(&parsed).await,
                })
            }
            CashuWorkerRequest::AddMint { mint_url } => {
                self.ensure_mint_added(&mint_url).await?;
                Ok(CashuWorkerResponse::Unit)
            }
            CashuWorkerRequest::RemoveMint { mint_url } => self.handle_remove_mint(&mint_url).await,
            CashuWorkerRequest::ListMints => {
                let Some(repo) = &self.repo else {
                    return Ok(CashuWorkerResponse::Strings { values: Vec::new() });
                };
                let mut seen = HashSet::new();
                let mut values = Vec::new();
                for w in repo.get_wallets().await {
                    let norm = normalize_mint_url(&w.mint_url.to_string());
                    if seen.insert(norm.clone()) {
                        values.push(norm);
                    }
                }
                Ok(CashuWorkerResponse::Strings { values })
            }
            CashuWorkerRequest::GetBalances => {
                let repo = self.require_repo()?;
                let balances = repo
                    .get_balances()
                    .await
                    .map_err(|e| cdk_err_to_engine("Failed to get balances", e))?;
                let sat_balances: Vec<(String, u64)> = balances
                    .into_iter()
                    .filter(|(k, _)| k.unit == CurrencyUnit::Sat)
                    .map(|(k, amt)| (k.mint_url.to_string(), u64::from(amt)))
                    .collect();
                Ok(CashuWorkerResponse::Balances {
                    balances: sat_balances,
                })
            }
            CashuWorkerRequest::ListAllNonSpentProofs => {
                let ls = self.require_localstore()?;
                let infos = ls
                    .erased()
                    .get_proofs(
                        None,
                        None,
                        Some(vec![
                            State::Unspent,
                            State::Reserved,
                            State::Pending,
                            State::PendingSpent,
                        ]),
                        None,
                    )
                    .await
                    .map_err(|e| {
                        CashuEngineError::new(
                            CashuErrorKind::Database,
                            format!("Failed to list non-spent proofs: {e}"),
                        )
                    })?;
                let proofs = infos.iter().map(proof_info_to_dto).collect();
                Ok(CashuWorkerResponse::ProofInfos { proofs })
            }
            CashuWorkerRequest::GetNonSpentPartition { mint_url, unit } => {
                let partition = self.non_spent_partition(&mint_url, &unit).await?;
                Ok(CashuWorkerResponse::NonSpentPartition { partition })
            }
            CashuWorkerRequest::GetLocalProofStates => {
                let Some(ls) = &self.localstore else {
                    return Ok(CashuWorkerResponse::LocalProofStates {
                        non_unspent: HashMap::new(),
                        spent_secrets: Vec::new(),
                    });
                };
                let infos = ls
                    .erased()
                    .get_proofs(
                        None,
                        None,
                        Some(vec![
                            State::Reserved,
                            State::Pending,
                            State::PendingSpent,
                            State::Spent,
                        ]),
                        None,
                    )
                    .await
                    .map_err(|e| {
                        CashuEngineError::new(
                            CashuErrorKind::Database,
                            format!("Failed reading local proof states: {e}"),
                        )
                    })?;
                let mut non_unspent = HashMap::new();
                let mut spent_secrets = Vec::new();
                for info in infos {
                    let sec = info.proof.secret.to_string();
                    match info.state {
                        State::Reserved => {
                            non_unspent.insert(sec, CashuProofState::Reserved);
                        }
                        State::Pending => {
                            non_unspent.insert(sec, CashuProofState::Pending);
                        }
                        State::PendingSpent => {
                            non_unspent.insert(sec, CashuProofState::PendingSpent);
                        }
                        State::Spent => {
                            spent_secrets.push(sec);
                        }
                        State::Unspent => {}
                    }
                }
                Ok(CashuWorkerResponse::LocalProofStates {
                    non_unspent,
                    spent_secrets,
                })
            }
            CashuWorkerRequest::InjectProofs {
                mint_url,
                unit,
                proofs,
                validate_format,
            } => {
                self.inject_proofs_inner(&mint_url, &unit, &proofs, validate_format)
                    .await?;
                Ok(CashuWorkerResponse::Unit)
            }
            CashuWorkerRequest::RemoveMintQuote { quote_id } => {
                let ls = self.require_localstore()?;
                ls.erased()
                    .remove_mint_quote(&quote_id)
                    .await
                    .map_err(|e| {
                        CashuEngineError::new(
                            CashuErrorKind::Database,
                            format!("Failed removing mint quote: {e}"),
                        )
                    })?;
                Ok(CashuWorkerResponse::Unit)
            }
            CashuWorkerRequest::RemoveMeltQuote { quote_id } => {
                let ls = self.require_localstore()?;
                ls.erased()
                    .remove_melt_quote(&quote_id)
                    .await
                    .map_err(|e| {
                        CashuEngineError::new(
                            CashuErrorKind::Database,
                            format!("Failed removing melt quote: {e}"),
                        )
                    })?;
                Ok(CashuWorkerResponse::Unit)
            }
            CashuWorkerRequest::LoadExtraJson { slot } => {
                let ls = self.require_localstore()?;
                let value = ls
                    .load_extra_json(&slot)
                    .await
                    .map_err(|e| CashuEngineError::new(CashuErrorKind::Database, e))?;
                Ok(CashuWorkerResponse::StringOpt { value })
            }
            CashuWorkerRequest::SaveExtraJson { slot, json } => {
                let ls = self.require_localstore()?;
                ls.save_extra_json(&slot, &json)
                    .await
                    .map_err(|e| CashuEngineError::new(CashuErrorKind::Database, e))?;
                Ok(CashuWorkerResponse::Unit)
            }
            CashuWorkerRequest::RemovePendingEvent { event_id } => {
                let ls = self.require_localstore()?;
                ls.remove_pending_event(&event_id)
                    .await
                    .map_err(|e| CashuEngineError::new(CashuErrorKind::Database, e))?;
                Ok(CashuWorkerResponse::Unit)
            }
            CashuWorkerRequest::FetchMintInfo {
                mint_url,
                read_only,
                proxy_url,
            } => {
                self.handle_fetch_mint_info(&mint_url, read_only, proxy_url.as_deref())
                    .await
            }
            CashuWorkerRequest::FetchMintKeysets {
                mint_url,
                read_only,
                cache_only,
                proxy_url,
            } => {
                self.handle_fetch_mint_keysets(
                    &mint_url,
                    read_only,
                    cache_only,
                    proxy_url.as_deref(),
                )
                .await
            }
            CashuWorkerRequest::CheckKeysetCollisions {
                new_mint_url,
                extra_known_keysets,
                proxy_url,
            } => {
                self.handle_check_keyset_collisions(
                    &new_mint_url,
                    extra_known_keysets,
                    proxy_url.as_deref(),
                )
                .await
            }
            CashuWorkerRequest::BackupMintCounters { mint_url } => {
                self.handle_backup_mint_counters(&mint_url).await
            }
            CashuWorkerRequest::RestoreMintCounters { mint_url, counters } => {
                self.handle_restore_mint_counters(&mint_url, &counters).await
            }
            CashuWorkerRequest::EstimateSendFee {
                mint_url,
                amount,
                proofs,
            } => {
                self.handle_estimate_send_fee(&mint_url, amount, &proofs)
                    .await
            }
            CashuWorkerRequest::SendTokens {
                mint_url,
                unit,
                amount,
                proofs,
                conditions,
                signing_keys_hex,
                use_p2bk,
                include_fee,
                exact_amount,
                memo,
                rebind_saga_operation,
            } => {
                self.handle_send_tokens(
                    &mint_url,
                    &unit,
                    amount,
                    &proofs,
                    conditions.as_ref(),
                    &signing_keys_hex,
                    use_p2bk,
                    include_fee,
                    exact_amount,
                    memo,
                    rebind_saga_operation,
                )
                .await
            }
            CashuWorkerRequest::RevokeSend {
                mint_url,
                operation_id,
            } => self.handle_revoke_send(&mint_url, &operation_id).await,
            CashuWorkerRequest::CheckSendStatus {
                mint_url,
                operation_id,
            } => {
                let op_id = uuid::Uuid::parse_str(&operation_id)
                    .map_err(|e| CashuEngineError::generic(format!("Invalid operation_id: {e}")))?;
                let unit_str = self
                    .require_localstore()
                    .ok()
                    .map(|ls| ls.erased());
                let saga_unit = if let Some(db) = unit_str {
                    db.get_saga(&op_id)
                        .await
                        .ok()
                        .flatten()
                        .map(|s| s.unit.to_string())
                } else {
                    None
                };
                let wallet = self
                    .get_or_create_wallet(&mint_url, saga_unit.as_deref().unwrap_or("sat"))
                    .await?;
                let claimed = wallet
                    .check_send_status(op_id)
                    .await
                    .map_err(|e| cdk_err_to_engine("Failed to check send status", e))?;
                Ok(CashuWorkerResponse::SendClaimed { claimed })
            }
            CashuWorkerRequest::SwapProofs {
                mint_url,
                unit,
                proofs,
                amount,
                conditions,
                include_fee,
                batch_size,
                split_target_none,
            } => {
                self.handle_swap_proofs(
                    &mint_url,
                    &unit,
                    &proofs,
                    amount,
                    conditions.as_ref(),
                    include_fee,
                    batch_size,
                    split_target_none,
                )
                .await
            }
            CashuWorkerRequest::BuildTokenFromProofs {
                mint_url,
                proofs,
                memo,
                unit,
            } => {
                let parsed_mint = parse_mint_url(&mint_url)?;
                let cdk_proofs = dtos_to_cdk_proofs(&proofs)?;
                let currency = parse_currency_unit(&unit);
                let token = Token::new(parsed_mint, cdk_proofs, memo, currency);
                Ok(CashuWorkerResponse::String {
                    value: token.to_string(),
                })
            }
            CashuWorkerRequest::PreviewToken {
                token_str,
                our_pubkeys_hex,
                signing_keys_hex,
            } => {
                self.handle_preview_token(&token_str, &our_pubkeys_hex, &signing_keys_hex)
                    .await
            }
            CashuWorkerRequest::ReceiveToken {
                token_str,
                signing_keys_hex,
                preimages,
                verify_dleq,
            } => {
                self.handle_receive_token(&token_str, &signing_keys_hex, &preimages, verify_dleq)
                    .await
            }
            CashuWorkerRequest::ReceiveProofs {
                mint_url,
                unit,
                proofs,
                signing_keys_hex,
                preimages,
                memo,
            } => {
                let cdk_proofs = dtos_to_cdk_proofs(&proofs)?;
                self.handle_receive_proofs_inner(
                    &mint_url,
                    &unit,
                    cdk_proofs,
                    &signing_keys_hex,
                    &preimages,
                    memo,
                )
                .await
            }
            CashuWorkerRequest::ReceiveProofsJson {
                mint_url,
                unit,
                proofs_json,
                signing_keys_hex,
                preimages,
                memo,
            } => {
                let mut cdk_proofs = Vec::with_capacity(proofs_json.len());
                for pj in &proofs_json {
                    let p: Proof = serde_json::from_str(pj).map_err(|e| {
                        CashuEngineError::generic(format!("Failed to parse Cashu proof JSON: {e}"))
                    })?;
                    cdk_proofs.push(p);
                }
                self.handle_receive_proofs_inner(
                    &mint_url,
                    &unit,
                    cdk_proofs,
                    &signing_keys_hex,
                    &preimages,
                    memo,
                )
                .await
            }
            CashuWorkerRequest::SweepEscrowToken {
                token_str,
                external_sigs,
                trade_secret_hex,
                mint_url_hint,
                signing_keys_hex,
            } => {
                self.handle_sweep_escrow_token(
                    &token_str,
                    &external_sigs,
                    &trade_secret_hex,
                    mint_url_hint.as_deref(),
                    &signing_keys_hex,
                )
                .await
            }
            CashuWorkerRequest::CreateMintQuote {
                mint_url,
                amount,
                description,
            } => {
                let wallet = self.get_or_add_wallet_sat(&mint_url).await?;
                let quote = wallet
                    .mint_quote(
                        PaymentMethod::BOLT11,
                        Some(Amount::from(amount)),
                        description,
                        None,
                    )
                    .await
                    .map_err(|e| cdk_err_to_engine("Failed to create mint quote", e))?;
                Ok(CashuWorkerResponse::MintQuote {
                    quote: mint_quote_to_dto(&quote, &mint_url),
                })
            }
            CashuWorkerRequest::CheckMintQuoteStatus {
                mint_url,
                quote_id,
                key_search_method,
            } => {
                self.handle_check_mint_quote_status(
                    &mint_url,
                    &quote_id,
                    key_search_method.as_deref(),
                )
                .await
            }
            CashuWorkerRequest::MintFromQuote { mint_url, quote_id } => {
                let wallet = self.get_or_add_wallet_sat(&mint_url).await?;
                let proofs = wallet
                    .mint(&quote_id, SplitTarget::default(), None)
                    .await
                    .map_err(|e| cdk_err_to_engine("Failed to mint tokens", e))?;
                let dto_proofs: Vec<CashuProofDto> =
                    proofs.iter().map(cdk_proof_to_dto).collect();
                Ok(CashuWorkerResponse::Proofs { proofs: dto_proofs })
            }
            CashuWorkerRequest::CreateMeltQuote {
                mint_url,
                invoice,
                is_bolt12,
                amountless_msat,
                mpp_amount_msat,
            } => {
                let wallet = self.get_or_add_wallet_sat(&mint_url).await?;
                let method = if is_bolt12 {
                    PaymentMethod::BOLT12
                } else {
                    PaymentMethod::BOLT11
                };
                let options = if let Some(msat) = mpp_amount_msat {
                    Some(MeltOptions::new_mpp(msat))
                } else {
                    amountless_msat.map(MeltOptions::new_amountless)
                };
                let quote = wallet
                    .melt_quote(method, invoice, options, None)
                    .await
                    .map_err(|e| cdk_err_to_engine("Failed to create melt quote", e))?;
                Ok(CashuWorkerResponse::MeltQuote {
                    quote: melt_quote_to_dto(&quote, &mint_url),
                })
            }
            CashuWorkerRequest::CheckMeltQuoteStatus { mint_url, quote_id } => {
                let wallet = self.get_or_add_wallet_sat(&mint_url).await?;
                let quote = wallet
                    .check_melt_quote_status(&quote_id)
                    .await
                    .map_err(|e| cdk_err_to_engine("Failed to check melt quote status", e))?;
                Ok(CashuWorkerResponse::MeltQuote {
                    quote: melt_quote_to_dto(&quote, &mint_url),
                })
            }
            CashuWorkerRequest::PreviewMeltFees {
                mint_url,
                quote_id,
                proofs,
            } => {
                self.handle_preview_melt_fees(&mint_url, &quote_id, &proofs)
                    .await
            }
            CashuWorkerRequest::ExecuteMelt {
                mint_url,
                quote_id,
                proofs,
            } => self.handle_execute_melt(&mint_url, &quote_id, &proofs).await,
            CashuWorkerRequest::ExecuteMppMelt { legs } => self.handle_execute_mpp_melt(legs).await,
            CashuWorkerRequest::CreateOnchainDepositQuote { mint_url, amount } => {
                let wallet = self.get_or_add_wallet_sat(&mint_url).await?;
                let quote = wallet
                    .mint_quote(
                        PaymentMethod::Known(KnownMethod::Onchain),
                        amount.map(Amount::from),
                        None,
                        None,
                    )
                    .await
                    .map_err(|e| cdk_err_to_engine("Failed to create on-chain deposit quote", e))?;
                Ok(CashuWorkerResponse::MintQuote {
                    quote: mint_quote_to_dto(&quote, &mint_url),
                })
            }
            CashuWorkerRequest::CheckOnchainDeposit { mint_url, quote_id } => {
                let wallet = self.get_or_add_wallet_sat(&mint_url).await?;
                let quote = wallet
                    .check_mint_quote_status(&quote_id)
                    .await
                    .map_err(|e| cdk_err_to_engine("Failed to check on-chain deposit", e))?;
                Ok(CashuWorkerResponse::MintQuote {
                    quote: mint_quote_to_dto(&quote, &mint_url),
                })
            }
            CashuWorkerRequest::MintOnchainDeposit { mint_url, quote_id } => {
                let wallet = self.get_or_add_wallet_sat(&mint_url).await?;
                let proofs = wallet
                    .mint(&quote_id, SplitTarget::default(), None)
                    .await
                    .map_err(|e| cdk_err_to_engine("Failed to mint on-chain deposit", e))?;
                let dto_proofs: Vec<CashuProofDto> =
                    proofs.iter().map(cdk_proof_to_dto).collect();
                Ok(CashuWorkerResponse::Proofs { proofs: dto_proofs })
            }
            CashuWorkerRequest::GetOnchainMeltFeeOptions {
                mint_url,
                address,
                amount_sats,
            } => {
                let wallet = self.get_or_add_wallet_sat(&mint_url).await?;
                let quotes = wallet
                    .quote_onchain_melt_options(&address, Amount::from(amount_sats), None)
                    .await
                    .map_err(|e| cdk_err_to_engine("Failed to fetch on-chain fee options", e))?;
                let options = quotes
                    .into_iter()
                    .map(|q| CashuOnchainFeeOptionDto {
                        quote_id: q.id,
                        fee_index: q.fee_index.unwrap_or(0) as u64,
                        fee_reserve_sats: u64::from(q.fee_reserve),
                        estimated_blocks: q.estimated_blocks.unwrap_or(0),
                    })
                    .collect();
                Ok(CashuWorkerResponse::OnchainFeeOptions { options })
            }
            CashuWorkerRequest::SelectOnchainMeltQuote {
                mint_url,
                address,
                amount_sats,
                fee_option,
            } => {
                self.handle_select_onchain_melt_quote(&mint_url, &address, amount_sats, &fee_option)
                    .await
            }
            CashuWorkerRequest::CheckProofsSpent {
                mint_url,
                proofs,
                fallback_individual,
            } => {
                self.handle_check_proofs_spent(&mint_url, &proofs, fallback_individual)
                    .await
            }
            CashuWorkerRequest::CheckProofStatesByYs {
                mint_url,
                y_hexes,
                proxy_url,
            } => {
                self.handle_check_proof_states_by_ys(&mint_url, &y_hexes, proxy_url.as_deref())
                    .await
            }
            CashuWorkerRequest::CheckAllPendingProofs { mint_url } => {
                let wallets = self.get_wallets_for_mint_or_sat(&mint_url).await?;
                let mut total_pending = 0u64;
                for wallet in wallets {
                    let still_pending = wallet
                        .check_all_pending_proofs()
                        .await
                        .map_err(|e| cdk_err_to_engine("Failed to check pending proofs", e))?;
                    total_pending = total_pending.saturating_add(u64::from(still_pending));
                }
                Ok(CashuWorkerResponse::U64 {
                    value: total_pending,
                })
            }
            CashuWorkerRequest::RecoverIncompleteSagas { mint_urls } => {
                self.handle_recover_incomplete_sagas(&mint_urls).await
            }
            CashuWorkerRequest::ReleaseOrphanedMintQuoteReservations => {
                self.release_orphaned_mint_quote_reservations().await;
                Ok(CashuWorkerResponse::Unit)
            }
            CashuWorkerRequest::MintAllPendingQuotesForMint { mint_url } => {
                self.handle_mint_all_pending_quotes_for_mint(&mint_url)
                    .await
            }
            CashuWorkerRequest::FinalizePendingMelts { mint_url } => {
                let wallets = self.get_wallets_for_mint_or_sat(&mint_url).await?;
                let mut quotes_finalized = 0usize;
                let mut change_proofs = Vec::new();
                for wallet in wallets {
                    let finalized = wallet
                        .finalize_pending_melts()
                        .await
                        .map_err(|e| cdk_err_to_engine("Failed to finalize pending melts", e))?;
                    quotes_finalized += finalized.len();
                    if let Ok(unspent) = wallet.get_unspent_proofs().await {
                        change_proofs.extend(unspent.iter().map(cdk_proof_to_dto));
                    }
                }
                Ok(CashuWorkerResponse::FinalizeMelts {
                    result: CashuFinalizeMeltsDto {
                        quotes_finalized,
                        change_proofs,
                    },
                })
            }
            CashuWorkerRequest::RestoreWalletProofs { mint_url } => {
                self.handle_restore_wallet_proofs(&mint_url).await
            }
            CashuWorkerRequest::GetUnspentProofs { mint_url } => {
                let wallet = self.get_wallet_sat(&mint_url).await?;
                let proofs = wallet
                    .get_unspent_proofs()
                    .await
                    .map_err(|e| cdk_err_to_engine("Failed to get unspent proofs", e))?;
                Ok(CashuWorkerResponse::Proofs {
                    proofs: proofs.iter().map(cdk_proof_to_dto).collect(),
                })
            }
            CashuWorkerRequest::GetAllWalletsUnspentProofs => {
                let Some(repo) = &self.repo else {
                    return Ok(CashuWorkerResponse::AllWalletsProofs {
                        wallets: Vec::new(),
                    });
                };
                let mut out = Vec::new();
                for w in repo.get_wallets().await {
                    let mint_norm = normalize_mint_url(&w.mint_url.to_string());
                    let unit = w.unit.to_string();
                    if let Ok(proofs) = w.get_unspent_proofs().await {
                        out.push((
                            mint_norm,
                            unit,
                            proofs.iter().map(cdk_proof_to_dto).collect(),
                        ));
                    }
                }
                Ok(CashuWorkerResponse::AllWalletsProofs { wallets: out })
            }
            CashuWorkerRequest::LoadWalletHealthSnapshot => {
                self.handle_load_wallet_health_snapshot().await
            }
            CashuWorkerRequest::ListPendingNativeTransactions => {
                self.handle_list_pending_native_transactions().await
            }
            CashuWorkerRequest::MarkProofsSpentInDb { mint_url: _, y_hexes } => {
                self.mark_proofs_spent_in_db(&y_hexes).await
            }
            CashuWorkerRequest::RevertProofsUnspentInDb { mint_url: _, y_hexes } => {
                self.revert_proofs_unspent_in_db(&y_hexes).await
            }
            CashuWorkerRequest::UpdateProofStatesInDb {
                mint_url: _,
                y_hexes,
                state,
            } => {
                self.update_proof_states_in_db(&y_hexes, dto_state_to_cdk(state))
                    .await
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_init(
        &mut self,
        mut seed_hex: String,
        account_pubkey_hex: Option<String>,
        seed_tag: Option<String>,
        initial_mints: Vec<String>,
        proxy_url: Option<String>,
        data_dir: Option<String>,
        legacy_claimed_on_host: bool,
        legacy_per_account_claimed_on_host: bool,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let mut seed_bytes = hex::decode(seed_hex.trim())
            .map_err(|e| CashuEngineError::generic(format!("Invalid Cashu seed hex: {e}")))?;
        seed_hex.zeroize();
        if seed_bytes.len() != 64 {
            seed_bytes.zeroize();
            return Err(CashuEngineError::generic(format!(
                "Cashu seed must be 64 bytes (got {})",
                seed_bytes.len()
            )));
        }
        let mut seed = [0u8; 64];
        seed.copy_from_slice(&seed_bytes);
        seed_bytes.zeroize();

        let norm_account = account_pubkey_hex
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let norm_seed_tag = seed_tag
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let norm_data_dir = data_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let desired_identity = LocalstoreIdentity {
            account_pubkey_hex: norm_account.clone(),
            seed_tag: norm_seed_tag.clone(),
            data_dir: norm_data_dir.clone(),
        };

        // Always drop the previous repository before rebuilding so a failed
        // re-init can never leave a stale repository behind.
        self.repo = None;

        // Close and reopen localstore whenever the account, seed tag, or data_dir changes
        // (e.g. account switch or 12->24 Funding Key rotation without an intermediate Close).
        if self.localstore.is_some()
            && self.localstore_identity.as_ref() != Some(&desired_identity)
        {
            if let Some(ls) = self.localstore.take() {
                ls.close();
            }
            self.localstore_identity = None;
        }

        // Reuse existing localstore only when identity matches (e.g. same-account
        // proxy reapply); otherwise open a fresh store for `desired_identity`.
        let legacy_claim_stamp = if self.localstore.is_none() {
            let (ls, stamp) = EngineLocalstore::open(
                norm_account.as_deref(),
                norm_seed_tag.as_deref(),
                norm_data_dir.as_deref(),
                legacy_claimed_on_host,
                legacy_per_account_claimed_on_host,
            )
            .await
            .map_err(|e| CashuEngineError::new(CashuErrorKind::Database, e))?;
            self.localstore = Some(ls);
            self.localstore_identity = Some(desired_identity);
            stamp
        } else {
            None
        };

        let localstore = self.require_localstore()?;
        let mut builder = WalletRepositoryBuilder::new()
            .localstore(localstore.erased())
            .seed(seed);
        seed.zeroize();

        #[cfg(target_arch = "wasm32")]
        {
            builder = builder.with_rate_limiting_disabled();
        }

        #[cfg(not(target_arch = "wasm32"))]
        if let Some(ref proxy_spec) = proxy_url
            && let Some(parsed_proxy) = parse_native_proxy_url(proxy_spec)?
        {
            log::info!("Configuring Cashu WalletRepository with native proxy");
            builder = builder.proxy_url(parsed_proxy);
        }

        let repo = builder
            .build()
            .await
            .map_err(|e| cdk_err_to_engine("Failed to create WalletRepository", e))?;

        // On WASM, re-bind every pre-loaded wallet to plain `HttpClient` /
        // `AuthHttpClient` so `cdk-common 0.18.8`'s `TokenBucket::ensure_started()`
        // never invokes `tokio::task::spawn_local` outside a LocalSet.
        #[cfg(target_arch = "wasm32")]
        for existing in repo.get_wallets().await {
            let cfg = wallet_config_for_mint(&existing.mint_url);
            repo.set_mint_config(existing.mint_url.clone(), existing.unit.clone(), cfg)
                .await
                .map_err(|e| {
                    cdk_err_to_engine(
                        &format!("Failed to configure WASM HTTP connector for {}", existing.mint_url),
                        e,
                    )
                })?;
        }

        let repo_arc = Arc::new(repo);
        self.repo = Some(repo_arc);
        self.proxy_url = proxy_url;

        for mint_url in initial_mints {
            let norm = normalize_mint_url(&mint_url);
            if let Ok(parsed) = parse_mint_url(&norm) {
                let repo = self.require_repo()?;
                if !repo.has_mint(&parsed).await {
                    let cfg = wallet_config_for_mint(&parsed);
                    // Offline-capable wallet registration: avoid network-blocking
                    // `add_wallet_with_config` so unreachable mints never stall cold boot.
                    if let Err(e) = repo
                        .get_or_create_wallet(parsed, CurrencyUnit::Sat, Some(cfg))
                        .await
                    {
                        log::warn!("Failed to register initial mint {norm}: {e}");
                    }
                }
            }
        }

        Ok(CashuWorkerResponse::InitOutcome { legacy_claim_stamp })
    }

    async fn handle_remove_mint(
        &mut self,
        mint_url: &str,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let norm = normalize_mint_url(mint_url);
        let parsed = parse_mint_url(&norm)?;
        if let Some(repo) = &self.repo {
            let units: Vec<CurrencyUnit> = repo
                .get_wallets()
                .await
                .into_iter()
                .filter(|w| mint_matches(&w.mint_url.to_string(), &norm))
                .map(|w| w.unit.clone())
                .collect();
            for unit in units {
                if let Err(e) = repo.remove_wallet(parsed.clone(), unit.clone()).await {
                    log::warn!("Failed to remove wallet ({norm}, {unit}) from WalletRepository: {e}");
                }
            }
        }
        if let Some(ls) = &self.localstore {
            let db = ls.erased();
            if let Ok(stored) = db.get_proofs(Some(parsed.clone()), None, None, None).await {
                let ys: Vec<CdkPublicKey> = stored.into_iter().map(|p| p.y).collect();
                if !ys.is_empty() {
                    let _ = db.update_proofs(vec![], ys).await;
                }
            }
            let _ = db.remove_mint(parsed).await;
        }
        Ok(CashuWorkerResponse::Unit)
    }

    async fn handle_fetch_mint_info(
        &self,
        mint_url: &str,
        read_only: bool,
        proxy_override: Option<&str>,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let norm = normalize_mint_url(mint_url);
        let parsed = parse_mint_url(&norm)?;
        let proxy = proxy_override.or(self.proxy_url.as_deref());
        let info_opt: Option<MintInfo> = if !read_only
            && let Some(repo) = &self.repo
            && let Ok(wallet) = repo.get_wallet(&parsed, &CurrencyUnit::Sat).await
        {
            wallet
                .fetch_mint_info()
                .await
                .map_err(|e| cdk_err_to_engine("Failed to fetch mint info", e))?
        } else if let Some(repo) = &self.repo {
            Some(
                repo.fetch_mint_info(&parsed)
                    .await
                    .map_err(|e| cdk_err_to_engine("Failed to fetch mint info", e))?,
            )
        } else {
            let client = read_only_mint_http_client(&parsed, proxy)?;
            Some(
                client
                    .get_mint_info()
                    .await
                    .map_err(|e| cdk_err_to_engine("Failed to fetch mint info", e))?,
            )
        };
        Ok(CashuWorkerResponse::MintInfo {
            info: info_opt.map(mint_info_to_dto),
        })
    }

    async fn handle_fetch_mint_keysets(
        &self,
        mint_url: &str,
        read_only: bool,
        cache_only: bool,
        proxy_override: Option<&str>,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let norm = normalize_mint_url(mint_url);
        let parsed = parse_mint_url(&norm)?;
        let proxy = proxy_override.or(self.proxy_url.as_deref());
        let keysets: Vec<CashuKeysetInfoDto> = if let Some(repo) = &self.repo
            && (!read_only || repo.has_mint(&parsed).await)
            && let Ok(wallet) = repo.get_wallet(&parsed, &CurrencyUnit::Sat).await
        {
            let policy = if cache_only {
                KeysetLoadPolicy::CacheOnly
            } else {
                KeysetLoadPolicy::CacheThenNetwork
            };
            wallet
                .keysets(policy)
                .await
                .map_err(|e| cdk_err_to_engine("Failed to load mint keysets", e))?
                .into_iter()
                .map(|k| CashuKeysetInfoDto {
                    id: k.id.to_string(),
                    unit: k.unit.to_string(),
                    active: k.active.unwrap_or(false),
                    input_fee_ppk: k.input_fee_ppk,
                    final_expiry: k.final_expiry,
                })
                .collect()
        } else {
            if cache_only {
                return Ok(CashuWorkerResponse::Keysets {
                    keysets: Vec::new(),
                });
            }
            let client = read_only_mint_http_client(&parsed, proxy)?;
            client
                .get_mint_keysets()
                .await
                .map_err(|e| cdk_err_to_engine("Failed to fetch mint keysets", e))?
                .keysets
                .into_iter()
                .map(|k| CashuKeysetInfoDto {
                    id: k.id.to_string(),
                    unit: k.unit.to_string(),
                    active: k.active,
                    input_fee_ppk: k.input_fee_ppk,
                    final_expiry: k.final_expiry,
                })
                .collect()
        };
        Ok(CashuWorkerResponse::Keysets { keysets })
    }

    async fn handle_check_keyset_collisions(
        &self,
        new_mint_url: &str,
        mut known_keyset_to_mint: HashMap<String, String>,
        proxy_override: Option<&str>,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let norm_new = normalize_mint_url(new_mint_url);
        if let Some(repo) = &self.repo {
            let wallets = repo.get_wallets().await;
            let futs: Vec<_> = wallets
                .iter()
                .map(|wallet| {
                    let mint_url = wallet.mint_url.to_string();
                    let wallet = wallet.clone();
                    async move {
                        wallet
                            .keysets(KeysetLoadPolicy::CacheThenNetwork)
                            .await
                            .ok()
                            .map(|ks| (mint_url, ks))
                    }
                })
                .collect();
            for (mint_url, keysets) in futures::future::join_all(futs).await.into_iter().flatten() {
                for ks in keysets {
                    known_keyset_to_mint.insert(ks.id.to_string(), mint_url.clone());
                }
            }
        }
        if known_keyset_to_mint.is_empty() {
            return Ok(CashuWorkerResponse::KeysetCollisions {
                collisions: Vec::new(),
            });
        }
        let parsed = parse_mint_url(&norm_new)?;
        let proxy = proxy_override.or(self.proxy_url.as_deref());
        let new_ids: Vec<String> = if let Some(repo) = &self.repo
            && repo.has_mint(&parsed).await
            && let Ok(wallet) = repo.get_wallet(&parsed, &CurrencyUnit::Sat).await
        {
            wallet
                .keysets(KeysetLoadPolicy::CacheThenNetwork)
                .await
                .map_err(|e| cdk_err_to_engine("Failed to fetch keysets", e))?
                .into_iter()
                .map(|k| k.id.to_string())
                .collect()
        } else {
            let client = read_only_mint_http_client(&parsed, proxy)?;
            client
                .get_mint_keysets()
                .await
                .map_err(|e| cdk_err_to_engine("Failed to fetch keysets", e))?
                .keysets
                .into_iter()
                .map(|k| k.id.to_string())
                .collect()
        };
        let mut collisions = Vec::new();
        for keyset_id in new_ids {
            if let Some(existing_mint) = known_keyset_to_mint.get(&keyset_id)
                && !mint_matches(existing_mint, &norm_new)
            {
                collisions.push((keyset_id, existing_mint.clone()));
            }
        }
        Ok(CashuWorkerResponse::KeysetCollisions { collisions })
    }

    async fn handle_backup_mint_counters(
        &self,
        mint_url: &str,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let Ok(repo) = self.require_repo() else {
            return Ok(CashuWorkerResponse::Counters {
                counters: Vec::new(),
            });
        };
        let norm = normalize_mint_url(mint_url);
        let wallets: Vec<Wallet> = repo
            .get_wallets()
            .await
            .into_iter()
            .filter(|w| mint_matches(&w.mint_url.to_string(), &norm))
            .collect();
        if wallets.is_empty() {
            return Ok(CashuWorkerResponse::Counters {
                counters: Vec::new(),
            });
        }
        let db = self.require_localstore()?.erased();
        let mut seen = HashSet::new();
        let mut counters = Vec::new();
        for wallet in wallets {
            let Ok(keysets) = wallet.keysets(KeysetLoadPolicy::CacheThenNetwork).await else {
                continue;
            };
            for ks in &keysets {
                if !seen.insert(ks.id) {
                    continue;
                }
                if let Ok(counter) = db.increment_keyset_counter(&ks.id, 0).await
                    && counter > 0
                {
                    counters.push((ks.id.to_string(), counter as u64));
                }
            }
        }
        Ok(CashuWorkerResponse::Counters { counters })
    }

    async fn handle_restore_mint_counters(
        &self,
        _mint_url: &str,
        counters: &[(String, u64)],
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let db = self.require_localstore()?.erased();
        for (ks_str, target_value) in counters {
            let Ok(ks_id) = Id::from_str(ks_str) else {
                continue;
            };
            let Ok(current) = db.increment_keyset_counter(&ks_id, 0).await else {
                continue;
            };
            if *target_value > current as u64 {
                let inc = (*target_value - current as u64).min(u32::MAX as u64) as u32;
                if let Err(e) = db.increment_keyset_counter(&ks_id, inc).await {
                    log::warn!("Failed restoring counter for {ks_id}: {e}");
                }
            }
        }
        Ok(CashuWorkerResponse::Unit)
    }

    async fn handle_estimate_send_fee(
        &self,
        mint_url: &str,
        amount: u64,
        proofs: &[CashuProofDto],
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        if proofs.is_empty() {
            return Err(CashuEngineError::generic("No tokens found for this mint"));
        }
        let all_proofs = dtos_to_cdk_proofs(proofs)?;
        let total_available: u64 = all_proofs
            .iter()
            .map(|p| u64::from(p.amount))
            .try_fold(0u64, |acc, amt| acc.checked_add(amt))
            .ok_or_else(|| CashuEngineError::generic("Balance overflow"))?;
        if total_available < amount {
            return Err(CashuEngineError::new(
                CashuErrorKind::InsufficientFunds,
                format!("Insufficient funds. Available: {total_available} sats"),
            ));
        }
        if amount == 0 {
            return Ok(CashuWorkerResponse::U64 { value: 0 });
        }
        let wallet = {
            let mut inferred_unit: Option<String> = None;
            if let (Ok(db), Ok(parsed_url), Some(first_proof)) = (
                self.require_localstore().map(|ls| ls.erased()),
                MintUrl::from_str(mint_url),
                all_proofs.first(),
            ) && let Ok(Some(keysets)) = db.get_mint_keysets(parsed_url).await
                && let Some(ks) = keysets.iter().find(|k| k.id == first_proof.keyset_id)
            {
                inferred_unit = Some(ks.unit.to_string());
            }
            match inferred_unit {
                Some(unit) => self.get_or_create_wallet(mint_url, &unit).await?,
                None => self.get_any_wallet_for_mint_or_sat(mint_url).await?,
            }
        };
        let keysets = wallet
            .keysets(KeysetLoadPolicy::CacheThenNetwork)
            .await
            .map_err(|e| cdk_err_to_engine("Failed to load mint keysets", e))?;
        let active_keyset_ids: Vec<Id> = keysets
            .iter()
            .filter(|k| k.active == Some(true))
            .map(|k| k.id)
            .collect();
        let fees_and_amounts = wallet
            .get_keyset_fees_and_amounts()
            .await
            .map_err(|e| cdk_err_to_engine("Failed to load keyset fees", e))?;
        let active_id = wallet
            .active_keyset()
            .await
            .map(|k| k.id)
            .map_err(|e| cdk_err_to_engine("Mint has no active keysets", e))?;
        let active_fee_and_amounts = fees_and_amounts
            .get(&active_id)
            .ok_or_else(|| CashuEngineError::generic("Missing fee schedule for active keyset"))?;

        let send_split = Amount::from(amount)
            .split_with_fee(active_fee_and_amounts)
            .map_err(|e| CashuEngineError::generic(format!("Failed to estimate send split: {e}")))?;
        let send_fee = wallet
            .get_keyset_count_fee(&active_id, send_split.len() as u64)
            .await
            .map_err(|e| cdk_err_to_engine("Failed to estimate send fee", e))?;
        let target_with_send_fee = Amount::from(amount)
            .checked_add(send_fee)
            .ok_or_else(|| CashuEngineError::generic("Send amount + fee overflow"))?;

        let selected = Wallet::select_proofs(
            target_with_send_fee,
            all_proofs,
            &active_keyset_ids,
            &fees_and_amounts,
            true,
        )
        .map_err(|e| cdk_err_to_engine("Failed to estimate fee", e))?;
        let selected_total: u64 = selected
            .iter()
            .map(|p| u64::from(p.amount))
            .try_fold(0u64, |acc, amt| acc.checked_add(amt))
            .ok_or_else(|| CashuEngineError::generic("Selected proof balance overflow"))?;
        let selected_input_fee = wallet
            .get_proofs_fee(&selected)
            .await
            .map_err(|e| cdk_err_to_engine("Failed to calculate input fee", e))?
            .total;

        let target_u64 = u64::from(target_with_send_fee);
        let fee = if selected_total >= target_u64 && selected_total <= target_u64.saturating_add(1)
        {
            u64::from(selected_input_fee)
        } else {
            u64::from(selected_input_fee).saturating_add(u64::from(send_fee))
        };
        Ok(CashuWorkerResponse::U64 { value: fee })
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_send_tokens(
        &mut self,
        mint_url: &str,
        unit: &str,
        amount: u64,
        proofs: &[CashuProofDto],
        conditions_spec: Option<&CashuSpendingConditionsSpec>,
        signing_keys_hex: &[String],
        use_p2bk: bool,
        include_fee: bool,
        exact_amount: bool,
        memo: Option<String>,
        rebind_saga_operation: bool,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let norm_mint = normalize_mint_url(mint_url);
        let unit_str = if unit.is_empty() { "sat" } else { unit };
        if !proofs.is_empty() {
            self.inject_proofs_inner(&norm_mint, unit_str, proofs, true)
                .await?;
        }
        let wallet = self.get_or_create_wallet(&norm_mint, unit_str).await?;
        let spending_conditions = conditions_spec
            .map(spec_to_spending_conditions)
            .transpose()?;
        let p2pk_signing_keys = parse_signing_keys(signing_keys_hex);
        let send_options = build_send_options(
            spending_conditions,
            include_fee,
            exact_amount,
            use_p2bk,
            p2pk_signing_keys,
        );
        let prepared = wallet
            .prepare_send(Amount::from(amount), send_options)
            .await
            .map_err(|e| cdk_err_to_engine("Failed to prepare send", e))?;
        let operation_id = prepared.operation_id();
        let fee_sats = u64::from(prepared.fee());
        let token = prepared
            .confirm(memo.as_deref().map(SendMemo::for_token))
            .await
            .map_err(|e| cdk_err_to_engine("Failed to confirm send", e))?;
        let db = self.require_localstore()?.erased();
        let keysets_info = db
            .get_mint_keysets(wallet.mint_url.clone())
            .await
            .ok()
            .flatten()
            .unwrap_or_default();
        let keysets_info = if keysets_info.is_empty() {
            wallet_keyset_infos(&wallet).await.unwrap_or_default()
        } else {
            keysets_info
        };
        let sent_proofs = token.proofs(&keysets_info).map_err(|e| {
            CashuEngineError::generic(format!("Failed to extract sent proofs from token: {e}"))
        })?;
        if rebind_saga_operation
            && let Err(e) =
                rebind_send_saga_proof_operation_in_db(&*db, operation_id, &sent_proofs).await
        {
            log::warn!("Send saga PR #2830 rebind warning: {e}");
        }
        let sent_secrets: HashSet<String> =
            sent_proofs.iter().map(|p| p.secret.to_string()).collect();
        let sent_proofs_json: Vec<String> = sent_proofs
            .iter()
            .map(|p| {
                serde_json::to_string(p).map_err(|e| {
                    CashuEngineError::generic(format!("Failed serializing sent proof: {e}"))
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let sent_proofs_dto: Vec<CashuProofDto> =
            sent_proofs.iter().map(cdk_proof_to_dto).collect();
        let mut partition = self.non_spent_partition(&norm_mint, unit_str).await?;
        partition
            .protected_secrets
            .retain(|s| !sent_secrets.contains(s));
        partition.unspent.retain(|p| !sent_secrets.contains(&p.secret));

        Ok(CashuWorkerResponse::SendResult {
            result: CashuSendResultDto {
                token_string: token.to_string(),
                operation_id: operation_id.to_string(),
                sent_proofs: sent_proofs_dto,
                sent_proofs_json,
                fee_sats,
                non_spent: partition,
            },
        })
    }

    async fn handle_revoke_send(
        &self,
        mint_url: &str,
        operation_id: &str,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let op_id = uuid::Uuid::parse_str(operation_id)
            .map_err(|e| CashuEngineError::generic(format!("Invalid operation_id: {e}")))?;
        let db = self.require_localstore()?.erased();
        let saga = db
            .get_saga(&op_id)
            .await
            .map_err(|e| {
                CashuEngineError::new(
                    CashuErrorKind::Database,
                    format!("Failed to read send saga: {e}"),
                )
            })?
            .ok_or_else(|| {
                CashuEngineError::generic("Pending send saga not found (may already be settled)")
            })?;
        if !matches!(
            saga.state,
            WalletSagaState::Send(SendSagaState::TokenCreated)
        ) {
            return Err(CashuEngineError::generic(
                "Operation is no longer a pending unclaimed send",
            ));
        }
        let reserved = db.get_reserved_proofs(&op_id).await.unwrap_or_default();
        let saga_proofs = match &saga.data {
            OperationData::Send(data) => data.proofs.as_deref(),
            _ => None,
        };
        if !is_send_saga_bearer(&reserved, saga_proofs) {
            return Err(CashuEngineError::generic(
                "P2PK/locked sends cannot be revoked automatically; check claim status instead.",
            ));
        }
        let saga_unit = saga.unit.to_string();
        let wallet = self.get_or_create_wallet(mint_url, &saga_unit).await?;
        let reclaimed = wallet
            .revoke_send(op_id)
            .await
            .map_err(|e| cdk_err_to_engine("Failed to reclaim unclaimed send", e))?;
        Ok(CashuWorkerResponse::U64 {
            value: u64::from(reclaimed),
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_swap_proofs(
        &mut self,
        mint_url: &str,
        unit: &str,
        proofs: &[CashuProofDto],
        amount: Option<u64>,
        conditions_spec: Option<&CashuSpendingConditionsSpec>,
        include_fee: bool,
        batch_size: usize,
        split_target_none: bool,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let norm_mint = normalize_mint_url(mint_url);
        let unit_str = if unit.is_empty() { "sat" } else { unit };
        if !proofs.is_empty() {
            self.inject_proofs_inner(&norm_mint, unit_str, proofs, true)
                .await?;
        }
        let wallet = self.get_or_create_wallet(&norm_mint, unit_str).await?;
        let cdk_proofs = if proofs.is_empty() {
            let part = self.non_spent_partition(&norm_mint, unit_str).await?;
            dtos_to_cdk_proofs(&part.unspent)?
        } else {
            dtos_to_cdk_proofs(proofs)?
        };
        let cdk_amount = match amount {
            Some(0) => {
                return Err(CashuEngineError::generic(
                    "Swap amount must be greater than 0",
                ));
            }
            Some(v) => Some(Amount::from(v)),
            None => None,
        };
        let conditions = conditions_spec
            .map(spec_to_spending_conditions)
            .transpose()?;
        if cdk_amount.is_none() && conditions.is_some() {
            return Err(CashuEngineError::generic(
                "Spending conditions require an explicit swap amount",
            ));
        }
        let split_target = if split_target_none {
            SplitTarget::None
        } else {
            SplitTarget::default()
        };
        let effective_batch = if batch_size == 0 { 100 } else { batch_size };
        if cdk_amount.is_none() && conditions.is_none() && cdk_proofs.len() > effective_batch {
            let total_batches = cdk_proofs.chunks(effective_batch).count();
            for (idx, chunk) in cdk_proofs.chunks(effective_batch).enumerate() {
                wallet
                    .swap(
                        None,
                        split_target.clone(),
                        chunk.to_vec(),
                        None,
                        include_fee,
                        false,
                    )
                    .await
                    .map_err(|e| {
                        cdk_err_to_engine(
                            &format!("Swap failed on batch {}/{total_batches}", idx + 1),
                            e,
                        )
                    })?;
            }
        } else {
            let swapped_send_proofs = wallet
                .swap(
                    cdk_amount,
                    split_target,
                    cdk_proofs,
                    conditions,
                    include_fee,
                    false,
                )
                .await
                .map_err(|e| cdk_err_to_engine("Swap failed", e))?;
            // CDK `wallet.swap(Some(amount), ...)` stores the targeted output
            // proofs in `State::Reserved` in localstore and returns them as
            // `Ok(Some(proofs_to_send))`. Promote them to `State::Unspent` so
            // `SwapProofs` never strands funds in `Reserved` state.
            if let Some(send_proofs) = swapped_send_proofs
                && !send_proofs.is_empty()
            {
                let send_ys: Vec<CdkPublicKey> =
                    send_proofs.iter().filter_map(|p| p.y().ok()).collect();
                if !send_ys.is_empty() {
                    let db = self.require_localstore()?.erased();
                    let stored = db.get_proofs_by_ys(send_ys).await.map_err(|e| {
                        CashuEngineError::new(
                            CashuErrorKind::Database,
                            format!("Failed loading swapped outputs from localstore: {e}"),
                        )
                    })?;
                    let promoted: Vec<ProofInfo> = stored
                        .into_iter()
                        .filter(|info| info.state == State::Reserved)
                        .map(|mut info| {
                            info.state = State::Unspent;
                            info.used_by_operation = None;
                            info
                        })
                        .collect();
                    if !promoted.is_empty() {
                        db.update_proofs(promoted, vec![]).await.map_err(|e| {
                            CashuEngineError::new(
                                CashuErrorKind::Database,
                                format!("Failed promoting swapped outputs to Unspent: {e}"),
                            )
                        })?;
                    }
                }
            }
        }
        let partition = self.non_spent_partition(&norm_mint, unit_str).await?;
        Ok(CashuWorkerResponse::NonSpentPartition { partition })
    }

    async fn handle_preview_token(
        &self,
        token_str: &str,
        our_pubkeys_hex: &[String],
        signing_keys_hex: &[String],
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let token_to_parse = auto_pad_token_base64(token_str.trim());
        let token = Token::from_str(&token_to_parse)
            .map_err(|e| CashuEngineError::generic(format!("Failed to parse token: {e}")))?;
        let mint_url = token
            .mint_url()
            .map_err(|e| CashuEngineError::generic(format!("Failed to extract mint URL from token: {e}")))?;
        let unit_enum = token.unit().unwrap_or_default();
        let unit = unit_enum.to_string();
        let value = u64::from(
            token
                .value()
                .map_err(|e| CashuEngineError::generic(format!("Invalid token value: {e}")))?,
        );
        let raw_entries = token_secrets_and_p2pk_e(&token);
        let proof_count = raw_entries.len();
        let memo = token.memo().clone().map(|m| {
            if m.len() > 256 {
                let mut end = 0;
                for (i, c) in m.char_indices() {
                    let char_end = i + c.len_utf8();
                    if char_end > 253 {
                        break;
                    }
                    end = char_end;
                }
                format!("{}...", &m[..end])
            } else {
                m
            }
        });
        let mint_url_str = normalize_mint_url(&mint_url.to_string());
        let (is_new_mint, redeem_fee) = if let Some(repo) = &self.repo {
            let known_mint = repo.has_mint(&mint_url).await
                || repo
                    .get_wallets()
                    .await
                    .iter()
                    .any(|w| mint_matches(&w.mint_url.to_string(), &mint_url_str));
            // Only query `repo.get_token_data` for redeem fee when the exact `(mint, unit)`
            // wallet is already registered in `repo`; unknown mints and unadded units stay
            // strictly offline so preview + "New mint" warnings never fail with UnknownWallet.
            let fee = if known_mint && repo.get_wallet(&mint_url, &unit_enum).await.is_ok() {
                repo.get_token_data(&token)
                    .await
                    .ok()
                    .and_then(|td| td.redeem_fee.map(u64::from))
            } else {
                None
            };
            (!known_mint, fee)
        } else {
            (true, None)
        };

        let p2pk_locked =
            extract_p2pk_lock_preview(&raw_entries, our_pubkeys_hex, signing_keys_hex);

        Ok(CashuWorkerResponse::TokenPreview {
            preview: CashuTokenPreviewDto {
                mint_url: mint_url_str,
                value,
                unit,
                memo,
                redeem_fee,
                proof_count,
                is_new_mint,
                p2pk_locked,
            },
        })
    }

    async fn handle_receive_token(
        &mut self,
        token_str: &str,
        signing_keys_hex: &[String],
        preimages: &[String],
        verify_dleq: bool,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let token_to_parse = auto_pad_token_base64(token_str);
        let token = Token::from_str(&token_to_parse).map_err(|e| {
            let err_str = e.to_string();
            if err_str.contains("6-bit remainder") || err_str.contains("InvalidLength") {
                return CashuEngineError::generic(
                    "Token appears to be incomplete or corrupted. Please ensure you copied the entire token.",
                );
            } else if err_str.contains("InvalidByte") {
                return CashuEngineError::generic(
                    "Token contains invalid characters. Please copy the token again carefully.",
                );
            }
            CashuEngineError::generic(format!("Invalid token format: {e}"))
        })?;
        let mint_url = normalize_mint_url(
            &token
                .mint_url()
                .map_err(|e| CashuEngineError::generic(format!("Failed to get mint URL: {e}")))?
                .to_string(),
        );
        let unit = token
            .unit()
            .map(|u| u.to_string())
            .unwrap_or_else(|| "sat".to_string());
        let wallet = self.get_or_create_wallet(&mint_url, &unit).await?;
        if verify_dleq {
            wallet
                .verify_token_dleq(&token)
                .await
                .map_err(|e| cdk_err_to_engine("Token DLEQ verification failed", e))?;
        }
        let parsed_keys = parse_signing_keys(signing_keys_hex);
        if let Ok(keysets) = wallet_keyset_infos(&wallet).await
            && let Ok(mut proofs) = token.proofs(&keysets)
            && !proofs.is_empty()
        {
            // CDK 0.18.8 ReceiveSaga::prepare unconditionally rejects expired
            // NUT-14 HTLC refunds when no preimage is supplied (fixed upstream
            // in cdk commit e5cabc022). Handle expired HTLC refunds via our
            // verified refund-witness + Wallet::swap path.
            if has_expired_htlc_without_preimage(&proofs, preimages, crate::now_secs()) {
                return self
                    .receive_expired_htlc_refund_via_swap(
                        &wallet,
                        &mint_url,
                        &unit,
                        proofs,
                        &parsed_keys,
                        preimages,
                        token.memo().clone(),
                    )
                    .await;
            }
            // If signing keys are provided, pre-sign P2PK SigInputs proofs with
            // deduplicated pubkeys so tokens whose `pubkeys` and `refund_keys`
            // overlap (e.g. NUT-11 2-of-3 escrows) never fail CDK's duplicate-sig check.
            if !parsed_keys.is_empty() && presign_p2pk_proofs_dedup(&mut proofs, &parsed_keys)? {
                return self
                    .handle_receive_proofs_inner(
                        &mint_url,
                        &unit,
                        proofs,
                        &[],
                        preimages,
                        token.memo().clone(),
                    )
                    .await;
            }
        }
        let pre_receive_secrets: HashSet<String> = wallet
            .get_unspent_proofs()
            .await
            .map(|ps| ps.into_iter().map(|p| p.secret.to_string()).collect())
            .unwrap_or_default();
        let receive_opts = ReceiveOptions {
            p2pk_signing_keys: parsed_keys,
            preimages: preimages.to_vec(),
            ..Default::default()
        };
        let amount_received = wallet
            .receive(&token_to_parse, receive_opts)
            .await
            .map_err(|e| cdk_err_to_engine("Failed to receive token", e))?;
        let all_unspent = wallet
            .get_unspent_proofs()
            .await
            .map_err(|e| cdk_err_to_engine("Failed to get proofs after receive", e))?;
        let new_proofs: Vec<CashuProofDto> = all_unspent
            .iter()
            .filter(|p| !pre_receive_secrets.contains(&p.secret.to_string()))
            .map(cdk_proof_to_dto)
            .collect();
        Ok(CashuWorkerResponse::ReceiveResult {
            result: CashuReceiveResultDto {
                amount: u64::from(amount_received),
                mint_url,
                unit,
                new_proofs,
            },
        })
    }

    async fn handle_receive_proofs_inner(
        &mut self,
        mint_url: &str,
        unit: &str,
        mut cdk_proofs: Vec<Proof>,
        signing_keys_hex: &[String],
        preimages: &[String],
        memo: Option<String>,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let norm_mint = normalize_mint_url(mint_url);
        let unit_str = if unit.is_empty() { "sat" } else { unit };
        let wallet = self.get_or_create_wallet(&norm_mint, unit_str).await?;
        let parsed_keys = parse_signing_keys(signing_keys_hex);
        if has_expired_htlc_without_preimage(&cdk_proofs, preimages, crate::now_secs()) {
            return self
                .receive_expired_htlc_refund_via_swap(
                    &wallet,
                    &norm_mint,
                    unit_str,
                    cdk_proofs,
                    &parsed_keys,
                    preimages,
                    memo,
                )
                .await;
        }
        let pre_receive_secrets: HashSet<String> = wallet
            .get_unspent_proofs()
            .await
            .map(|ps| ps.into_iter().map(|p| p.secret.to_string()).collect())
            .unwrap_or_default();
        let remaining_keys = if !parsed_keys.is_empty()
            && presign_p2pk_proofs_dedup(&mut cdk_proofs, &parsed_keys)?
        {
            Vec::new()
        } else {
            parsed_keys
        };
        let receive_opts = ReceiveOptions {
            p2pk_signing_keys: remaining_keys,
            preimages: preimages.to_vec(),
            ..Default::default()
        };
        let amount_received = wallet
            .receive_proofs(cdk_proofs, receive_opts, memo, None)
            .await
            .map_err(|e| cdk_err_to_engine("Failed to receive proofs", e))?;
        let all_unspent = wallet
            .get_unspent_proofs()
            .await
            .map_err(|e| cdk_err_to_engine("Failed to read received proofs", e))?;
        let new_proofs: Vec<CashuProofDto> = all_unspent
            .iter()
            .filter(|p| !pre_receive_secrets.contains(&p.secret.to_string()))
            .map(cdk_proof_to_dto)
            .collect();
        Ok(CashuWorkerResponse::ReceiveResult {
            result: CashuReceiveResultDto {
                amount: u64::from(amount_received),
                mint_url: norm_mint,
                unit: unit_str.to_string(),
                new_proofs,
            },
        })
    }

    async fn handle_sweep_escrow_token(
        &mut self,
        token_str: &str,
        external_sigs: &[(String, String)],
        trade_secret_hex: &str,
        mint_url_hint: Option<&str>,
        signing_keys_hex: &[String],
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let token = Token::from_str(token_str.trim())
            .map_err(|e| CashuEngineError::generic(format!("Invalid Cashu token: {e}")))?;
        let mint_url = token
            .mint_url()
            .map(|u| u.to_string())
            .ok()
            .or_else(|| mint_url_hint.map(str::to_string))
            .ok_or_else(|| {
                CashuEngineError::generic("Could not determine Cashu mint URL from token.")
            })?;
        let unit = token
            .unit()
            .map(|u| u.to_string())
            .unwrap_or_else(|| "sat".to_string());
        let norm_mint = normalize_mint_url(&mint_url);
        let wallet = self.get_or_create_wallet(&norm_mint, &unit).await?;
        let keysets = wallet_keyset_infos(&wallet)
            .await
            .map_err(|e| cdk_err_to_engine("Failed to fetch mint keysets", e))?;
        let mut proofs = token.proofs(&keysets).map_err(|e| {
            CashuEngineError::generic(format!("Failed to decode Cashu proofs from token: {e}"))
        })?;
        if proofs.is_empty() {
            return Err(CashuEngineError::generic(
                "Cashu token contains no proofs.",
            ));
        }
        attach_dedup_external_sigs(&mut proofs, external_sigs);
        // Validate trade secret key and pre-sign each `SigInputs` proof at most once
        // per unique pubkey so keys listed in BOTH `pubkeys` and `refund_keys`
        // (required by Mostro 2-of-3 escrow) never trigger CDK `DuplicateSignature`.
        let trade_sk = CdkSecretKey::from_hex(trade_secret_hex)
            .map_err(|e| CashuEngineError::generic(format!("Invalid trade secret key: {e}")))?;
        let mut all_sks = parse_signing_keys(signing_keys_hex);
        all_sks.push(trade_sk);
        let presigned = presign_p2pk_proofs_dedup(&mut proofs, &all_sks)?;
        let pass_keys: Vec<String> = if presigned {
            Vec::new()
        } else {
            let mut k = signing_keys_hex.to_vec();
            k.push(trade_secret_hex.to_string());
            k
        };
        self.handle_receive_proofs_inner(
            &norm_mint,
            &unit,
            proofs,
            &pass_keys,
            &[],
            Some("Mostro Cashu 2-of-3 Escrow".to_string()),
        )
        .await
    }

    /// Workaround for pinned CDK 0.18.8 `ReceiveSaga::prepare` rejecting
    /// expired NUT-14 HTLC proofs when no preimage is provided.
    ///
    /// Signs and verifies every input locally (including expired HTLC refund
    /// paths and any mixed P2PK / preimage HTLC proofs), then redeems them via
    /// `Wallet::swap(None, ...)` while preserving pre-existing localstore proof
    /// rows on definitive failure.
    #[allow(clippy::too_many_arguments)]
    async fn receive_expired_htlc_refund_via_swap(
        &self,
        wallet: &Wallet,
        norm_mint: &str,
        unit_str: &str,
        mut proofs: Vec<Proof>,
        signing_keys: &[CdkSecretKey],
        preimages: &[String],
        memo: Option<String>,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let input_ys: Vec<CdkPublicKey> = proofs
            .iter()
            .map(|p| p.y())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| CashuEngineError::generic(format!("Invalid proof Y point: {e}")))?;
        if input_ys.iter().collect::<HashSet<_>>().len() != input_ys.len() {
            return Err(CashuEngineError::generic("Duplicate proofs in token"));
        }

        // Verify DLEQ if present on any input proof (matches ReceiveSaga::prepare).
        for proof in &proofs {
            if proof.dleq.is_some() {
                let keys = wallet
                    .keyset(proof.keyset_id)
                    .await
                    .map_err(|e| cdk_err_to_engine("Failed loading keyset for DLEQ", e))?
                    .keys;
                let key = keys
                    .amount_key(proof.amount)
                    .ok_or_else(|| CashuEngineError::generic("Missing keyset amount key for DLEQ"))?;
                proof
                    .verify_dleq(key)
                    .map_err(|e| CashuEngineError::generic(format!("Invalid proof DLEQ: {e}")))?;
            }
        }

        // Gather wallet-derived P2PK signing keys in addition to caller-provided keys.
        let mut combined_keys: Vec<CdkSecretKey> = signing_keys.to_vec();
        let mut queried_pks = HashSet::new();
        for proof in &proofs {
            for pk in collect_nut10_all_pubkeys(proof) {
                if queried_pks.insert(pk)
                    && let Ok(Some(sk)) =
                        <Wallet as CdkWalletTrait>::get_signing_key(wallet, &pk).await
                {
                    combined_keys.push(sk);
                }
            }
        }

        presign_and_verify_expired_htlc_proofs(
            &mut proofs,
            &combined_keys,
            preimages,
            crate::now_secs(),
        )?;

        let pre_receive_secrets: HashSet<String> = wallet
            .get_unspent_proofs()
            .await
            .map(|ps| ps.into_iter().map(|p| p.secret.to_string()).collect())
            .unwrap_or_default();
        let input_secrets: HashSet<String> =
            proofs.iter().map(|p| p.secret.to_string()).collect();
        let fee_total = wallet
            .get_proofs_fee(&proofs)
            .await
            .map(|f| f.total)
            .unwrap_or(Amount::ZERO);

        let existing_infos = wallet
            .localstore
            .get_proofs_by_ys(input_ys.clone())
            .await
            .map_err(|e| {
                CashuEngineError::new(
                    CashuErrorKind::Database,
                    format!("Failed checking localstore for HTLC refund proofs: {e}"),
                )
            })?;
        if existing_infos.iter().any(|info| info.state == State::Spent) {
            return Err(CashuEngineError::new(
                CashuErrorKind::TokenAlreadySpent,
                "Token already spent",
            ));
        }
        let existing_by_y: HashMap<CdkPublicKey, ProofInfo> = existing_infos
            .into_iter()
            .map(|info| (info.y, info))
            .collect();
        let newly_inserted_ys: Vec<CdkPublicKey> = input_ys
            .iter()
            .copied()
            .filter(|y| !existing_by_y.contains_key(y))
            .collect();

        let staged_infos: Vec<ProofInfo> = proofs
            .iter()
            .cloned()
            .map(|p| {
                ProofInfo::new(p, wallet.mint_url.clone(), State::Unspent, wallet.unit.clone())
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| CashuEngineError::generic(format!("Failed staging HTLC refund proofs: {e}")))?;
        wallet
            .localstore
            .update_proofs(staged_infos, vec![])
            .await
            .map_err(|e| {
                CashuEngineError::new(
                    CashuErrorKind::Database,
                    format!("Failed staging HTLC refund proofs in localstore: {e}"),
                )
            })?;

        if let Err(err) = wallet
            .swap(None, SplitTarget::None, proofs, None, false, false)
            .await
        {
            if err.is_definitive_failure() {
                let restored: Vec<ProofInfo> = existing_by_y.into_values().collect();
                let _ = wallet
                    .localstore
                    .update_proofs(restored, newly_inserted_ys)
                    .await;
            }
            return Err(cdk_err_to_engine("Failed to reclaim expired HTLC token", err));
        }

        let all_unspent = wallet
            .get_unspent_proofs()
            .await
            .map_err(|e| cdk_err_to_engine("Failed reading reclaimed HTLC proofs", e))?;
        let new_proofs: Vec<CashuProofDto> = all_unspent
            .iter()
            .filter(|p| {
                let s = p.secret.to_string();
                !pre_receive_secrets.contains(&s) && !input_secrets.contains(&s)
            })
            .map(cdk_proof_to_dto)
            .collect();
        let amount_received: u64 = new_proofs
            .iter()
            .map(|p| p.amount)
            .fold(0u64, u64::saturating_add);
        let _ = wallet
            .localstore
            .add_transaction(Transaction {
                mint_url: wallet.mint_url.clone(),
                direction: TransactionDirection::Incoming,
                amount: Amount::from(amount_received),
                fee: fee_total,
                unit: wallet.unit.clone(),
                ys: input_ys,
                timestamp: crate::now_secs(),
                memo,
                metadata: HashMap::new(),
                quote_id: None,
                payment_request: None,
                payment_proof: None,
                payment_method: None,
                saga_id: None,
                status: TransactionStatus::Completed,
            })
            .await;

        Ok(CashuWorkerResponse::ReceiveResult {
            result: CashuReceiveResultDto {
                amount: amount_received,
                mint_url: norm_mint.to_string(),
                unit: unit_str.to_string(),
                new_proofs,
            },
        })
    }

    async fn handle_check_mint_quote_status(
        &mut self,
        mint_url: &str,
        quote_id: &str,
        key_search_method: Option<&str>,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let wallet = self.get_or_add_wallet_sat(mint_url).await?;
        match wallet.check_mint_quote_status(quote_id).await {
            Ok(quote) => Ok(CashuWorkerResponse::MintQuote {
                quote: mint_quote_to_dto(&quote, mint_url),
            }),
            Err(cdk::Error::UnknownQuote) if key_search_method.is_some() => {
                let method = parse_mint_quote_payment_method(key_search_method.unwrap_or("bolt11"));
                let current_counter = wallet
                    .localstore
                    .increment_derivation_counter(NUT20_QUOTE_COUNTER_NAMESPACE, 0)
                    .await
                    .unwrap_or(0);
                let requires_signing_key = !method.is_bolt11()
                    || wallet
                        .load_mint_info()
                        .await
                        .map(|info| info.nuts.nut20.supported)
                        .unwrap_or(true);
                let search_limits = nut20_key_search_limits(current_counter);
                let mut recovered = None;
                for limit in search_limits {
                    let quote = wallet
                        .fetch_mint_quote_with_key_search(quote_id, Some(method.clone()), limit)
                        .await
                        .map_err(|e| cdk_err_to_engine("Failed to check quote state", e))?;
                    let has_key = quote.secret_key.is_some();
                    recovered = Some(quote);
                    if has_key || !requires_signing_key {
                        break;
                    }
                }
                let recovered = recovered.ok_or_else(|| {
                    CashuEngineError::new(
                        CashuErrorKind::UnknownQuote,
                        "Failed to recover mint quote",
                    )
                })?;
                Ok(CashuWorkerResponse::MintQuote {
                    quote: mint_quote_to_dto(&recovered, mint_url),
                })
            }
            Err(e) => Err(cdk_err_to_engine("Failed to check mint quote status", e)),
        }
    }

    async fn handle_preview_melt_fees(
        &self,
        mint_url: &str,
        quote_id: &str,
        proofs: &[CashuProofDto],
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        if proofs.is_empty() {
            return Err(CashuEngineError::generic("No tokens found for this mint"));
        }
        let all_proofs = dtos_to_cdk_proofs(proofs)?;
        let db = self.require_localstore()?.erased();
        let quote = db
            .get_melt_quote(quote_id)
            .await
            .map_err(|e| {
                CashuEngineError::new(
                    CashuErrorKind::Database,
                    format!("Failed reading melt quote: {e}"),
                )
            })?
            .ok_or_else(|| CashuEngineError::new(CashuErrorKind::UnknownQuote, "Melt quote not found"))?;
        let quote_unit = quote.unit.to_string();
        let wallet = self.get_or_create_wallet(mint_url, &quote_unit).await?;
        let quote_amount_u64 = u64::from(quote.amount);
        let fee_reserve_u64 = u64::from(quote.fee_reserve);
        let quote_amount = Amount::from(quote_amount_u64);
        let fee_reserve = Amount::from(fee_reserve_u64);
        let inputs_needed_amount = quote_amount
            .checked_add(fee_reserve)
            .ok_or_else(|| CashuEngineError::generic("Melt amount + fee reserve overflow"))?;

        let keysets = wallet
            .keysets(KeysetLoadPolicy::CacheThenNetwork)
            .await
            .map_err(|e| cdk_err_to_engine("Failed to load mint keysets", e))?;
        let active_keyset_ids: Vec<Id> = keysets
            .iter()
            .filter(|k| k.active == Some(true))
            .map(|k| k.id)
            .collect();
        let fees_and_amounts = wallet
            .get_keyset_fees_and_amounts()
            .await
            .map_err(|e| cdk_err_to_engine("Failed to load keyset fees", e))?;
        let active_id = wallet
            .active_keyset()
            .await
            .map(|k| k.id)
            .map_err(|e| cdk_err_to_engine("Mint has no active keysets", e))?;
        let active_fee_and_amounts = fees_and_amounts
            .get(&active_id)
            .ok_or_else(|| CashuEngineError::generic("Missing fee schedule for active keyset"))?;

        let exact_input_proofs = Wallet::select_proofs(
            inputs_needed_amount,
            all_proofs.clone(),
            &active_keyset_ids,
            &fees_and_amounts,
            true,
        )
        .map_err(|e| cdk_err_to_engine("Failed to select proofs for melt preview", e))?;
        let exact_total_u64: u64 = exact_input_proofs
            .iter()
            .map(|p| u64::from(p.amount))
            .try_fold(0u64, |acc, amt| acc.checked_add(amt))
            .ok_or_else(|| CashuEngineError::generic("Selected proofs balance overflow"))?;
        let exact_total = Amount::from(exact_total_u64);
        let exact_input_fee = wallet
            .get_proofs_fee(&exact_input_proofs)
            .await
            .map_err(|e| cdk_err_to_engine("Failed to calculate melt input fee", e))?
            .total;

        // Matches pinned cdk-0.18.8 `MeltSaga::prepare` verbatim:
        // - Direct melt without pre-swap ONLY when `proofs_total == inputs_needed_amount`
        //   (exact match of quote amount + fee reserve).
        // - Otherwise pre-swap using one-step split of `inputs_needed_amount` against
        //   `active_keyset()` (lowest `input_fee_ppk`) to estimate `estimated_melt_fee`,
        //   then select proofs for `inputs_needed_amount + estimated_melt_fee`.
        let (swap_fee, input_fee) = if exact_total == inputs_needed_amount {
            (0u64, u64::from(exact_input_fee))
        } else {
            let count = inputs_needed_amount
                .split(active_fee_and_amounts)
                .map_err(|e| {
                    CashuEngineError::generic(format!("Failed to split melt swap target: {e}"))
                })?
                .len() as u64;
            let estimated_melt_fee = wallet
                .get_keyset_count_fee(&active_id, count)
                .await
                .map_err(|e| cdk_err_to_engine("Failed to estimate melt output fee", e))?;
            let selection_amount = inputs_needed_amount
                .checked_add(estimated_melt_fee)
                .ok_or_else(|| CashuEngineError::generic("Melt selection amount overflow"))?;
            let swap_inputs = Wallet::select_proofs(
                selection_amount,
                all_proofs,
                &active_keyset_ids,
                &fees_and_amounts,
                true,
            )
            .map_err(|e| cdk_err_to_engine("Insufficient funds for melt swap", e))?;
            let swap_fee_amt = wallet
                .get_proofs_fee(&swap_inputs)
                .await
                .map_err(|e| cdk_err_to_engine("Failed to calculate melt swap fee", e))?
                .total;
            (u64::from(swap_fee_amt), u64::from(estimated_melt_fee))
        };

        let total_fee = swap_fee.saturating_add(input_fee);
        let total_max_fee = fee_reserve_u64.saturating_add(total_fee);
        let total_deducted = quote_amount_u64.saturating_add(total_max_fee);
        Ok(CashuWorkerResponse::MeltFeePreview {
            preview: CashuMeltFeePreviewDto {
                quote_amount: quote_amount_u64,
                fee_reserve: fee_reserve_u64,
                swap_fee,
                input_fee,
                total_fee,
                total_max_fee,
                total_deducted,
            },
        })
    }

    async fn handle_execute_melt(
        &mut self,
        mint_url: &str,
        quote_id: &str,
        proofs: &[CashuProofDto],
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let norm_mint = normalize_mint_url(mint_url);
        if !proofs.is_empty() {
            self.inject_proofs_inner(&norm_mint, "sat", proofs, true)
                .await?;
        }
        let wallet = self.get_or_add_wallet_sat(&norm_mint).await?;
        let prepared = wallet
            .prepare_melt(quote_id, HashMap::new())
            .await
            .map_err(|e| cdk_err_to_engine("Failed to prepare melt", e))?;
        let finalized = prepared
            .confirm()
            .await
            .map_err(|e| cdk_err_to_engine("Failed to confirm melt", e))?;
        let state = cdk_melt_state_to_dto(finalized.state());
        let non_spent = if state == CashuMeltQuoteState::Paid {
            self.non_spent_partition(&norm_mint, "sat").await?
        } else {
            CashuNonSpentPartitionDto::default()
        };
        Ok(CashuWorkerResponse::MeltOutcome {
            outcome: CashuMeltOutcomeDto {
                state,
                amount: u64::from(finalized.amount()),
                fee_paid: u64::from(finalized.fee_paid()),
                preimage: finalized.payment_proof().map(str::to_string),
                non_spent,
            },
        })
    }

    async fn handle_execute_mpp_melt(
        &self,
        legs: Vec<CashuMppLegInput>,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let repo = self.require_repo()?;
        let mut wallets = Vec::with_capacity(legs.len());
        for leg in legs {
            let norm = normalize_mint_url(&leg.mint_url);
            let parsed = parse_mint_url(&norm)?;
            let wallet = repo
                .get_wallet(&parsed, &CurrencyUnit::Sat)
                .await
                .map_err(|e| cdk_err_to_engine(&format!("MPP: wallet not found for {norm}"), e))?;
            wallets.push((norm, leg.quote_id, wallet));
        }

        // Prepare all legs first; roll back any already-prepared leg on error so
        // no proofs leak in `State::Reserved` (PreparedMelt has no Drop impl).
        let mut prepared_melts: Vec<(
            String,
            String,
            Vec<CashuProofDto>,
            cdk::wallet::PreparedMelt<'_>,
        )> = Vec::with_capacity(wallets.len());
        for (norm, quote_id, wallet) in &wallets {
            match wallet.prepare_melt(quote_id, HashMap::new()).await {
                Ok(prepared) => {
                    let proofs_used: Vec<CashuProofDto> =
                        prepared.proofs().iter().map(cdk_proof_to_dto).collect();
                    prepared_melts.push((norm.clone(), quote_id.clone(), proofs_used, prepared));
                }
                Err(e) => {
                    for (prev_mint, _, _, prev) in prepared_melts {
                        if let Err(cancel_err) = prev.cancel().await {
                            log::warn!(
                                "MPP rollback: failed to cancel prepared melt for {prev_mint}: {cancel_err}"
                            );
                        }
                    }
                    return Err(cdk_err_to_engine(
                        &format!("MPP prepare failed for {norm}"),
                        e,
                    ));
                }
            }
        }

        // Confirm all legs simultaneously with `join_all` so Mint 1 never
        // deadlocks waiting for Mint 2's partial HTLC.
        let confirm_futures = prepared_melts
            .into_iter()
            .map(|(norm, quote_id, proofs_used, prepared)| async move {
                match prepared.confirm().await {
                    Ok(finalized) => CashuMppLegResult {
                        mint_url: norm,
                        quote_id,
                        paid: finalized.state() == MeltQuoteState::Paid,
                        amount: u64::from(finalized.amount()),
                        fee_paid: u64::from(finalized.fee_paid()),
                        preimage: finalized.payment_proof().map(str::to_string),
                        error: None,
                        proofs_used,
                    },
                    Err(e) => CashuMppLegResult {
                        mint_url: norm.clone(),
                        quote_id,
                        paid: false,
                        amount: 0,
                        fee_paid: 0,
                        preimage: None,
                        error: Some(format!("MPP confirm failed for {norm}: {e}")),
                        proofs_used,
                    },
                }
            });
        let results = futures::future::join_all(confirm_futures).await;
        Ok(CashuWorkerResponse::MppMeltResults { legs: results })
    }

    async fn handle_select_onchain_melt_quote(
        &mut self,
        mint_url: &str,
        address: &str,
        amount_sats: u64,
        fee_option: &CashuOnchainFeeOptionDto,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let wallet = self.get_or_add_wallet_sat(mint_url).await?;
        let quotes = wallet
            .quote_onchain_melt_options(address, Amount::from(amount_sats), None)
            .await
            .map_err(|e| cdk_err_to_engine("Failed to re-fetch fee options", e))?;
        let selected = match quotes
            .iter()
            .find(|q| fresh_quote_matches_fee_option(q, fee_option))
        {
            Some(q) => q.clone(),
            None => {
                let same_index = quotes
                    .iter()
                    .find(|q| q.fee_index.unwrap_or(0) as u64 == fee_option.fee_index);
                return Err(CashuEngineError::generic(match same_index {
                    Some(q) => format!(
                        "On-chain fee changed: option {} was {} sats when selected, is {} sats now. Fetch fee options again and retry.",
                        fee_option.fee_index,
                        fee_option.fee_reserve_sats,
                        u64::from(q.fee_reserve)
                    ),
                    None => format!(
                        "Selected fee option (index {}) is no longer offered by the mint. Fetch fee options again and retry.",
                        fee_option.fee_index
                    ),
                }));
            }
        };
        wallet
            .select_onchain_melt_quote(selected.clone())
            .await
            .map_err(|e| cdk_err_to_engine("Failed to select on-chain quote", e))?;
        Ok(CashuWorkerResponse::MeltQuote {
            quote: melt_quote_to_dto(&selected, mint_url),
        })
    }

    async fn handle_check_proofs_spent(
        &mut self,
        mint_url: &str,
        proofs: &[CashuProofDto],
        fallback_individual: bool,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        if proofs.is_empty() {
            return Ok(CashuWorkerResponse::ProofStates { states: Vec::new() });
        }
        let wallet = self.get_any_wallet_for_mint_or_sat(mint_url).await?;
        let cdk_proofs = dtos_to_cdk_proofs(proofs)?;
        let states: Vec<ProofState> = match wallet.check_proofs_spent(cdk_proofs.clone()).await {
            Ok(s) if fallback_individual && s.len() != cdk_proofs.len() => {
                let mut individual = Vec::new();
                for proof in &cdk_proofs {
                    if let Ok(single) = wallet.check_proofs_spent(vec![proof.clone()]).await {
                        individual.extend(single);
                    }
                }
                individual
            }
            Ok(s) => s,
            Err(_) if fallback_individual => {
                let mut individual = Vec::new();
                for proof in &cdk_proofs {
                    if let Ok(single) = wallet.check_proofs_spent(vec![proof.clone()]).await {
                        individual.extend(single);
                    }
                }
                individual
            }
            Err(e) => {
                return Err(cdk_err_to_engine("Failed to check proof states", e));
            }
        };
        let entries = states
            .into_iter()
            .map(|ps| CashuProofStateEntry {
                y_hex: ps.y.to_string(),
                state: cdk_state_to_dto(ps.state),
                witness: ps.witness.and_then(|w| serde_json::to_string(&w).ok()),
            })
            .collect();
        Ok(CashuWorkerResponse::ProofStates { states: entries })
    }

    async fn handle_check_proof_states_by_ys(
        &self,
        mint_url: &str,
        y_hexes: &[String],
        proxy_override: Option<&str>,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        if y_hexes.is_empty() {
            return Ok(CashuWorkerResponse::ProofStates { states: Vec::new() });
        }
        let parsed_ys: Vec<CdkPublicKey> = y_hexes
            .iter()
            .map(|y| {
                CdkPublicKey::from_hex(y)
                    .map_err(|e| CashuEngineError::generic(format!("Invalid proof Y '{y}': {e}")))
            })
            .collect::<Result<Vec<_>, _>>()?;

        let mut entries = Vec::with_capacity(parsed_ys.len());
        let mut checked_ys: HashSet<CdkPublicKey> = HashSet::new();
        let norm_mint = normalize_mint_url(mint_url);

        if let (Some(ls), Ok(wallet)) = (
            &self.localstore,
            self.get_any_existing_wallet_for_mint(&norm_mint).await,
        ) && let Ok(stored_infos) = ls.erased().get_proofs_by_ys(parsed_ys.clone()).await
        {
            let stored_proofs: Vec<Proof> = stored_infos
                .into_iter()
                .filter(|info| mint_matches(&info.mint_url.to_string(), &norm_mint))
                .map(|info| info.proof)
                .collect();
            if !stored_proofs.is_empty() {
                let states = wallet
                    .check_proofs_spent(stored_proofs)
                    .await
                    .map_err(|e| cdk_err_to_engine("Failed to check proof states via CDK", e))?;
                for ps in states {
                    checked_ys.insert(ps.y);
                    entries.push(CashuProofStateEntry {
                        y_hex: ps.y.to_string(),
                        state: cdk_state_to_dto(ps.state),
                        witness: ps.witness.and_then(|w| serde_json::to_string(&w).ok()),
                    });
                }
            }
        }

        let remaining_ys: Vec<CdkPublicKey> = parsed_ys
            .into_iter()
            .filter(|y| !checked_ys.contains(y))
            .collect();
        if !remaining_ys.is_empty() {
            let parsed_mint = parse_mint_url(&norm_mint)?;
            let proxy = proxy_override.or(self.proxy_url.as_deref());
            let client = read_only_mint_http_client(&parsed_mint, proxy)?;
            let response = client
                .post_check_state(CheckStateRequest { ys: remaining_ys })
                .await
                .map_err(|e| cdk_err_to_engine("Failed to check proof states", e))?;
            for ps in response.states {
                entries.push(CashuProofStateEntry {
                    y_hex: ps.y.to_string(),
                    state: cdk_state_to_dto(ps.state),
                    witness: ps.witness.and_then(|w| serde_json::to_string(&w).ok()),
                });
            }
        }

        Ok(CashuWorkerResponse::ProofStates { states: entries })
    }

    async fn handle_recover_incomplete_sagas(
        &self,
        mint_urls: &[String],
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let Some(repo) = &self.repo else {
            return Ok(CashuWorkerResponse::SagaRecovery {
                result: CashuSagaRecoveryDto::default(),
            });
        };
        let wallets = repo.get_wallets().await;
        let filter_set: HashSet<String> = mint_urls.iter().map(|m| normalize_mint_url(m)).collect();
        let mut out = CashuSagaRecoveryDto::default();
        for wallet in &wallets {
            let norm = normalize_mint_url(&wallet.mint_url.to_string());
            if !filter_set.is_empty() && !filter_set.contains(&norm) {
                continue;
            }
            out.wallets_checked += 1;
            let pre_pending_sends: HashSet<uuid::Uuid> = wallet
                .get_pending_sends()
                .await
                .unwrap_or_default()
                .into_iter()
                .collect();
            match wallet.recover_incomplete_sagas().await {
                Ok(report) => {
                    // CDK 0.18.8 `recover_or_complete_send` reports `RecoveryAction::Recovered`
                    // even when a `TokenCreated` send is still unclaimed and left pending.
                    // Reclassify still-pending unclaimed sends as `skipped` so callers never
                    // misreport unclaimed bearer tokens as recovered back to spendable balance.
                    let post_pending_sends: HashSet<uuid::Uuid> = wallet
                        .get_pending_sends()
                        .await
                        .unwrap_or_default()
                        .into_iter()
                        .collect();
                    let still_unclaimed = pre_pending_sends
                        .intersection(&post_pending_sends)
                        .count();
                    let true_recovered = report.recovered.saturating_sub(still_unclaimed);
                    out.recovered += true_recovered;
                    out.compensated += report.compensated;
                    out.skipped += report.skipped + still_unclaimed;
                    out.failed += report.failed;
                }
                Err(e) => {
                    log::warn!("CDK saga recovery failed for {}: {e}", wallet.mint_url);
                    out.failed += 1;
                }
            }
        }
        Ok(CashuWorkerResponse::SagaRecovery { result: out })
    }

    /// CDK 0.18.8 PR #2968 workaround: release any `MintQuote` whose
    /// `used_by_operation` references a saga ID no longer in `get_incomplete_sagas()`.
    async fn release_orphaned_mint_quote_reservations(&self) {
        let Some(ls) = &self.localstore else {
            return;
        };
        let db = ls.erased();
        let active_sagas: HashSet<uuid::Uuid> = match db.get_incomplete_sagas().await {
            Ok(sagas) => sagas.into_iter().map(|s| s.id).collect(),
            Err(e) => {
                log::warn!("release_orphaned_mint_quote_reservations: failed to read sagas: {e}");
                return;
            }
        };
        let quotes = match db.get_mint_quotes().await {
            Ok(q) => q,
            Err(e) => {
                log::warn!("release_orphaned_mint_quote_reservations: failed to read quotes: {e}");
                return;
            }
        };
        let mut released_ops: HashSet<uuid::Uuid> = HashSet::new();
        for quote in quotes {
            if let Some(ref op_str) = quote.used_by_operation
                && let Ok(op_id) = uuid::Uuid::parse_str(op_str)
                && !active_sagas.contains(&op_id)
                && released_ops.insert(op_id)
                && let Err(e) = db.release_mint_quote(&op_id).await
            {
                log::warn!("Failed to release orphaned mint quote reservation {op_id}: {e}");
            }
        }
    }

    async fn handle_mint_all_pending_quotes_for_mint(
        &self,
        mint_url: &str,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let Some(repo) = &self.repo else {
            return Ok(CashuWorkerResponse::MintedQuotes {
                result: CashuMintedQuotesDto::default(),
            });
        };
        let norm = normalize_mint_url(mint_url);
        let wallets: Vec<Wallet> = repo
            .get_wallets()
            .await
            .into_iter()
            .filter(|w| mint_matches(&w.mint_url.to_string(), &norm))
            .collect();
        let mut out = CashuMintedQuotesDto::default();
        let db = self.require_localstore()?.erased();
        for wallet in wallets {
            let pre_secrets: HashSet<String> = wallet
                .get_unspent_proofs()
                .await
                .map(|ps| ps.into_iter().map(|p| p.secret.to_string()).collect())
                .unwrap_or_default();
            let mut wallet_minted_sats = 0u64;
            match wallet.mint_unissued_quotes().await {
                Ok(amount) => {
                    wallet_minted_sats = wallet_minted_sats.saturating_add(u64::from(amount));
                }
                Err(e) => {
                    log::warn!("Mint pending quotes failed for {}: {e}", wallet.mint_url);
                }
            }
            // CDK 0.18.8 PR #2814 workaround strictly for native `cdk-redb`:
            // Web's `IndexedDbDatabase::get_unissued_mint_quotes` already covers
            // partially-issued and non-BOLT11 quotes, so running this on Web would
            // double-poll every historical non-BOLT11 quote. On native `cdk-redb`,
            // `get_unissued_mint_quotes` covers `amount_issued == 0 || BOLT12`, so
            // only supplement quotes it skipped (`amount_issued > 0`, non-BOLT12,
            // and either partially issued or unexpired reusable non-BOLT11).
            #[cfg(feature = "native")]
            if let Ok(all_quotes) = db.get_mint_quotes().await {
                let now = crate::now_secs();
                for quote in all_quotes {
                    if quote.mint_url != wallet.mint_url || quote.unit != wallet.unit {
                        continue;
                    }
                    let covered_by_redb = quote.amount_issued == Amount::ZERO
                        || quote.payment_method == PaymentMethod::BOLT12;
                    if covered_by_redb {
                        continue;
                    }
                    let has_unminted_balance = quote.amount_paid > quote.amount_issued;
                    let unexpired_reusable = !quote.payment_method.is_bolt11()
                        && (quote.expiry == 0 || quote.expiry > now);
                    if !has_unminted_balance && !unexpired_reusable {
                        continue;
                    }
                    if let Ok(status) = wallet.check_mint_quote_status(&quote.id).await
                        && (status.state == MintQuoteState::Paid
                            || status.amount_paid > status.amount_issued)
                        && let Ok(proofs) = wallet.mint(&quote.id, SplitTarget::default(), None).await
                    {
                        let sats: u64 = proofs
                            .iter()
                            .map(|p| u64::from(p.amount))
                            .fold(0u64, u64::saturating_add);
                        wallet_minted_sats = wallet_minted_sats.saturating_add(sats);
                    }
                }
            }
            // Populate `completed_quote_ids` from authoritative POST-mint quote
            // state in localstore (not pre-mint status) so quotes minted via
            // `wallet.mint_unissued_quotes()` or the native supplement are pruned.
            if let Ok(post_quotes) = db.get_mint_quotes().await {
                for q in post_quotes {
                    if q.mint_url != wallet.mint_url || q.unit != wallet.unit {
                        continue;
                    }
                    if q.state == MintQuoteState::Issued
                        && q.amount_paid <= q.amount_issued
                        && !out.completed_quote_ids.contains(&q.id)
                    {
                        out.completed_quote_ids.push(q.id);
                    }
                }
            }
            if wallet_minted_sats > 0 {
                out.total_sats = out.total_sats.saturating_add(wallet_minted_sats);
                if let Ok(post_proofs) = wallet.get_unspent_proofs().await {
                    let newly_minted: Vec<CashuProofDto> = post_proofs
                        .iter()
                        .filter(|p| !pre_secrets.contains(&p.secret.to_string()))
                        .map(cdk_proof_to_dto)
                        .collect();
                    if !newly_minted.is_empty() {
                        out.minted_proofs
                            .push((wallet.unit.to_string(), newly_minted));
                    }
                }
            }
        }
        Ok(CashuWorkerResponse::MintedQuotes { result: out })
    }

    /// NUT-09 deterministic proof restore across all unit wallets of `mint_url`
    /// with CDK 0.18.8 commit `fdae41d22` safeguard (preserves non-unspent proof
    /// states & `used_by_operation` across `restore_with_opts()`).
    async fn handle_restore_wallet_proofs(
        &mut self,
        mint_url: &str,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let norm = normalize_mint_url(mint_url);
        let repo = self.require_repo()?;
        let mut wallets: Vec<Wallet> = repo
            .get_wallets()
            .await
            .into_iter()
            .filter(|w| mint_matches(&w.mint_url.to_string(), &norm))
            .collect();
        if wallets.is_empty() {
            wallets.push(self.get_or_add_wallet_sat(&norm).await?);
        }
        let db = self.require_localstore()?.erased();
        let mut out = CashuMintRestoreDto::default();

        for wallet in wallets {
            let preserved_non_unspent: HashMap<
                CdkPublicKey,
                (State, Option<uuid::Uuid>, String),
            > = db
                .get_proofs(
                    Some(wallet.mint_url.clone()),
                    Some(wallet.unit.clone()),
                    Some(vec![State::Pending, State::PendingSpent, State::Reserved]),
                    None,
                )
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|info| {
                    (
                        info.y,
                        (
                            info.state,
                            info.used_by_operation,
                            info.proof.secret.to_string(),
                        ),
                    )
                })
                .collect();

            let pre_secrets: HashSet<String> = wallet
                .get_unspent_proofs()
                .await
                .map(|ps| ps.into_iter().map(|p| p.secret.to_string()).collect())
                .unwrap_or_default();

            let recovered = match wallet.restore_with_opts(NUT13Options::default()).await {
                Ok(r) => r,
                Err(e) => {
                    out.errors.push(format!("{norm} ({}): {e}", wallet.unit));
                    continue;
                }
            };

            if !preserved_non_unspent.is_empty() {
                let ys: Vec<CdkPublicKey> = preserved_non_unspent.keys().copied().collect();
                if let Ok(current_infos) = db.get_proofs_by_ys(ys).await {
                    let mut restored_infos = Vec::new();
                    for mut info in current_infos {
                        if info.state == State::Unspent
                            && let Some(&(orig_state, orig_op, _)) =
                                preserved_non_unspent.get(&info.y)
                        {
                            info.state = orig_state;
                            info.used_by_operation = orig_op;
                            restored_infos.push(info);
                        }
                    }
                    if !restored_infos.is_empty()
                        && let Err(e) = db.update_proofs(restored_infos, vec![]).await
                    {
                        log::warn!(
                            "Failed to restore preserved non-unspent proof states after NUT-09 restore on {norm}: {e}"
                        );
                    }
                }
            }

            let preserved_secrets: HashSet<&str> = preserved_non_unspent
                .values()
                .map(|(_, _, sec)| sec.as_str())
                .collect();
            let mut restored_unspent_sats = 0u64;
            if let Ok(post_proofs) = wallet.get_unspent_proofs().await {
                let newly_restored: Vec<CashuProofDto> = post_proofs
                    .iter()
                    .filter(|p| {
                        let sec = p.secret.to_string();
                        !pre_secrets.contains(&sec) && !preserved_secrets.contains(sec.as_str())
                    })
                    .map(cdk_proof_to_dto)
                    .collect();
                restored_unspent_sats = newly_restored
                    .iter()
                    .map(|p| p.amount)
                    .fold(0u64, u64::saturating_add);
                if !newly_restored.is_empty() {
                    out.restored_by_unit
                        .push((wallet.unit.to_string(), newly_restored));
                }
            }
            let amount = if restored_unspent_sats > 0 {
                restored_unspent_sats
            } else if preserved_non_unspent.is_empty() {
                u64::from(recovered.unspent)
            } else {
                0
            };
            out.total_unspent_sats = out.total_unspent_sats.saturating_add(amount);
        }

        Ok(CashuWorkerResponse::MintRestore { result: out })
    }

    async fn handle_load_wallet_health_snapshot(
        &self,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let Some(ls) = &self.localstore else {
            return Ok(CashuWorkerResponse::HealthSnapshot {
                snapshot: CashuHealthStoreSnapshotDto::default(),
            });
        };
        let db = ls.erased();
        let sagas = db.get_incomplete_sagas().await.unwrap_or_default();
        let incomplete_saga_count = sagas.len();
        let mut saga_created_at = HashMap::with_capacity(sagas.len());
        let mut pending_sends = Vec::new();
        for saga in &sagas {
            saga_created_at.insert(saga.id.to_string(), saga.created_at);
            if matches!(
                saga.state,
                WalletSagaState::Send(SendSagaState::TokenCreated)
            ) {
                let reserved = db.get_reserved_proofs(&saga.id).await.unwrap_or_default();
                let (memo, saga_proofs) = match &saga.data {
                    OperationData::Send(data) => (data.memo.clone(), data.proofs.as_deref()),
                    _ => (None, None),
                };
                let is_bearer = is_send_saga_bearer(&reserved, saga_proofs);
                pending_sends.push(CashuPendingSendSagaDto {
                    operation_id: saga.id.to_string(),
                    mint_url: normalize_mint_url(&saga.mint_url.to_string()),
                    amount_sats: u64::from(saga.amount),
                    memo,
                    created_at: saga.created_at,
                    is_bearer,
                });
            }
        }
        let non_unspent_proofs = db
            .get_proofs(
                None,
                None,
                Some(vec![State::Reserved, State::Pending, State::PendingSpent]),
                None,
            )
            .await
            .unwrap_or_default()
            .iter()
            .map(proof_info_to_dto)
            .collect();
        Ok(CashuWorkerResponse::HealthSnapshot {
            snapshot: CashuHealthStoreSnapshotDto {
                incomplete_saga_count,
                saga_created_at,
                pending_sends,
                non_unspent_proofs,
            },
        })
    }

    async fn handle_list_pending_native_transactions(
        &self,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let Some(repo) = &self.repo else {
            return Ok(CashuWorkerResponse::PendingNativeTxs { txs: Vec::new() });
        };
        let mut txs = Vec::new();
        for wallet in repo.get_wallets().await {
            if let Ok(list) = wallet.list_transactions(None).await {
                for tx in list {
                    if tx.status != TransactionStatus::Pending {
                        continue;
                    }
                    txs.push(CashuNativePendingTxDto {
                        mint_url: wallet.mint_url.to_string(),
                        quote_id: tx.quote_id,
                        direction_incoming: tx.direction == TransactionDirection::Incoming,
                    });
                }
            }
        }
        Ok(CashuWorkerResponse::PendingNativeTxs { txs })
    }

    async fn mark_proofs_spent_in_db(
        &self,
        y_hexes: &[String],
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        if y_hexes.is_empty() {
            return Ok(CashuWorkerResponse::Unit);
        }
        let ys: Vec<CdkPublicKey> = y_hexes
            .iter()
            .filter_map(|y| CdkPublicKey::from_hex(y).ok())
            .collect();
        if ys.is_empty() {
            return Ok(CashuWorkerResponse::Unit);
        }
        let db = self.require_localstore()?.erased();
        let existing = db.get_proofs_by_ys(ys).await.map_err(|e| {
            CashuEngineError::new(
                CashuErrorKind::Database,
                format!("Failed reading proofs to mark spent: {e}"),
            )
        })?;
        let updates: Vec<ProofInfo> = existing
            .into_iter()
            .map(|mut info| {
                info.state = State::Spent;
                info.used_by_operation = None;
                info
            })
            .collect();
        if !updates.is_empty() {
            db.update_proofs(updates, vec![]).await.map_err(|e| {
                CashuEngineError::new(
                    CashuErrorKind::Database,
                    format!("Failed marking proofs spent: {e}"),
                )
            })?;
        }
        Ok(CashuWorkerResponse::Unit)
    }

    async fn revert_proofs_unspent_in_db(
        &self,
        y_hexes: &[String],
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        if y_hexes.is_empty() {
            return Ok(CashuWorkerResponse::Unit);
        }
        let ys: Vec<CdkPublicKey> = y_hexes
            .iter()
            .filter_map(|y| CdkPublicKey::from_hex(y).ok())
            .collect();
        if ys.is_empty() {
            return Ok(CashuWorkerResponse::Unit);
        }
        let db = self.require_localstore()?.erased();
        let existing = db.get_proofs_by_ys(ys).await.map_err(|e| {
            CashuEngineError::new(
                CashuErrorKind::Database,
                format!("Failed reading proofs to revert unspent: {e}"),
            )
        })?;
        let mut updates = Vec::new();
        let mut refused_count = 0usize;
        for mut info in existing {
            // Never unsafely flip PendingSpent or Spent proofs back to Unspent locally:
            // PendingSpent proofs may belong to a bearer token still held by a recipient
            // and MUST be reclaimed via a mint swap (`wallet.revoke_send`) instead.
            if matches!(info.state, State::Reserved | State::Pending) {
                info.state = State::Unspent;
                info.used_by_operation = None;
                updates.push(info);
            } else if matches!(info.state, State::PendingSpent | State::Spent) {
                refused_count += 1;
            }
        }
        if refused_count > 0 {
            log::warn!(
                "Refused unsafe local Unspent revert on {} PendingSpent/Spent proof(s)",
                refused_count
            );
        }
        if !updates.is_empty() {
            db.update_proofs(updates, vec![]).await.map_err(|e| {
                CashuEngineError::new(
                    CashuErrorKind::Database,
                    format!("Failed reverting proofs to unspent: {e}"),
                )
            })?;
        }
        Ok(CashuWorkerResponse::Unit)
    }

    async fn update_proof_states_in_db(
        &self,
        y_hexes: &[String],
        state: State,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        if state == State::Spent {
            return self.mark_proofs_spent_in_db(y_hexes).await;
        }
        if state == State::Unspent {
            return self.revert_proofs_unspent_in_db(y_hexes).await;
        }
        if y_hexes.is_empty() {
            return Ok(CashuWorkerResponse::Unit);
        }
        let ys: Vec<CdkPublicKey> = y_hexes
            .iter()
            .filter_map(|y| CdkPublicKey::from_hex(y).ok())
            .collect();
        if ys.is_empty() {
            return Ok(CashuWorkerResponse::Unit);
        }
        let db = self.require_localstore()?.erased();
        db.update_proofs_state(ys, state).await.map_err(|e| {
            CashuEngineError::new(
                CashuErrorKind::Database,
                format!("Failed updating proof states: {e}"),
            )
        })?;
        Ok(CashuWorkerResponse::Unit)
    }

    // ========================================================================
    // Internal helpers
    // ========================================================================

    fn require_repo(&self) -> Result<Arc<WalletRepository>, CashuEngineError> {
        self.repo.clone().ok_or_else(|| {
            CashuEngineError::new(
                CashuErrorKind::NotInitialized,
                "WalletRepository not initialized",
            )
        })
    }

    fn require_localstore(&self) -> Result<EngineLocalstore, CashuEngineError> {
        self.localstore.clone().ok_or_else(|| {
            CashuEngineError::new(
                CashuErrorKind::NotInitialized,
                "Cashu localstore not initialized",
            )
        })
    }

    async fn ensure_mint_added(&self, mint_url: &str) -> Result<(), CashuEngineError> {
        let repo = self.require_repo()?;
        let parsed = parse_mint_url(&normalize_mint_url(mint_url))?;
        if !repo.has_mint(&parsed).await {
            let cfg = wallet_config_for_mint(&parsed);
            // Offline-capable wallet registration so offline balance/proof reads
            // and unreachable mints never block or fail with UnknownWallet.
            repo.get_or_create_wallet(parsed, CurrencyUnit::Sat, Some(cfg))
                .await
                .map_err(|e| cdk_err_to_engine("Failed to add mint", e))?;
        }
        Ok(())
    }

    async fn get_wallet(&self, mint_url: &str, unit: &str) -> Result<Wallet, CashuEngineError> {
        let repo = self.require_repo()?;
        let parsed = parse_mint_url(&normalize_mint_url(mint_url))?;
        let currency = parse_currency_unit(unit);
        repo.get_wallet(&parsed, &currency)
            .await
            .map_err(|e| cdk_err_to_engine(&format!("Mint not found {mint_url} ({unit})"), e))
    }

    async fn get_or_create_wallet(
        &self,
        mint_url: &str,
        unit: &str,
    ) -> Result<Wallet, CashuEngineError> {
        let repo = self.require_repo()?;
        let parsed = parse_mint_url(&normalize_mint_url(mint_url))?;
        let currency = parse_currency_unit(unit);
        let cfg = wallet_config_for_mint(&parsed);
        repo.get_or_create_wallet(parsed, currency, Some(cfg))
            .await
            .map_err(|e| cdk_err_to_engine(&format!("Failed to open wallet for {mint_url} ({unit})"), e))
    }

    async fn get_wallets_for_mint_or_sat(
        &self,
        mint_url: &str,
    ) -> Result<Vec<Wallet>, CashuEngineError> {
        let repo = self.require_repo()?;
        let norm = normalize_mint_url(mint_url);
        let wallets: Vec<Wallet> = repo
            .get_wallets()
            .await
            .into_iter()
            .filter(|w| mint_matches(&w.mint_url.to_string(), &norm))
            .collect();
        if !wallets.is_empty() {
            return Ok(wallets);
        }
        Ok(vec![self.get_or_create_wallet(&norm, "sat").await?])
    }

    async fn get_any_existing_wallet_for_mint(
        &self,
        mint_url: &str,
    ) -> Result<Wallet, CashuEngineError> {
        let repo = self.require_repo()?;
        let norm = normalize_mint_url(mint_url);
        if let Ok(w) = self.get_wallet(&norm, "sat").await {
            return Ok(w);
        }
        repo.get_wallets()
            .await
            .into_iter()
            .find(|w| mint_matches(&w.mint_url.to_string(), &norm))
            .ok_or_else(|| CashuEngineError::generic(format!("Mint not found {mint_url}")))
    }

    async fn get_any_wallet_for_mint_or_sat(
        &self,
        mint_url: &str,
    ) -> Result<Wallet, CashuEngineError> {
        if let Ok(w) = self.get_any_existing_wallet_for_mint(mint_url).await {
            return Ok(w);
        }
        self.get_or_create_wallet(mint_url, "sat").await
    }

    async fn get_wallet_sat(&self, mint_url: &str) -> Result<Wallet, CashuEngineError> {
        self.get_wallet(mint_url, "sat").await
    }

    async fn get_or_add_wallet_sat(&self, mint_url: &str) -> Result<Wallet, CashuEngineError> {
        self.get_or_create_wallet(mint_url, "sat").await
    }

    async fn non_spent_partition(
        &self,
        mint_url: &str,
        unit: &str,
    ) -> Result<CashuNonSpentPartitionDto, CashuEngineError> {
        let db = self.require_localstore()?.erased();
        let parsed = parse_mint_url(&normalize_mint_url(mint_url))?;
        let currency = parse_currency_unit(unit);
        let infos = db
            .get_proofs(
                Some(parsed),
                Some(currency),
                Some(vec![
                    State::Unspent,
                    State::Reserved,
                    State::Pending,
                    State::PendingSpent,
                ]),
                None,
            )
            .await
            .map_err(|e| {
                CashuEngineError::new(
                    CashuErrorKind::Database,
                    format!("Failed to query non-spent proofs: {e}"),
                )
            })?;
        let mut unspent = Vec::new();
        let mut non_unspent = Vec::new();
        let mut protected_secrets = Vec::new();
        let mut seen = HashSet::with_capacity(infos.len());
        for info in infos {
            if info.state == State::Spent {
                continue;
            }
            let secret = info.proof.secret.to_string();
            if !seen.insert(secret.clone()) {
                continue;
            }
            match info.state {
                State::Unspent => unspent.push(cdk_proof_to_dto(&info.proof)),
                State::Reserved | State::Pending | State::PendingSpent => {
                    protected_secrets.push(secret);
                    non_unspent.push(proof_info_to_dto(&info));
                }
                State::Spent => {}
            }
        }
        Ok(CashuNonSpentPartitionDto {
            unspent,
            non_unspent,
            protected_secrets,
        })
    }

    async fn inject_proofs_inner(
        &self,
        mint_url: &str,
        unit: &str,
        proofs: &[CashuProofDto],
        validate_format: bool,
    ) -> Result<(), CashuEngineError> {
        let norm_mint = normalize_mint_url(mint_url);
        let effective_unit = if unit.trim().is_empty() { "sat" } else { unit };
        let _ = self.get_or_create_wallet(&norm_mint, effective_unit).await?;
        if proofs.is_empty() {
            return Ok(());
        }
        let parsed_mint = parse_mint_url(&norm_mint)?;
        let currency = parse_currency_unit(unit);
        let cdk_proofs = dtos_to_cdk_proofs(proofs)?;
        if validate_format {
            for (idx, p) in cdk_proofs.iter().enumerate() {
                validate_proof_format(p).map_err(|e| {
                    CashuEngineError::generic(format!("Invalid proof at index {idx}: {e}"))
                })?;
            }
        }
        let db = self.require_localstore()?.erased();
        // Fail closed on DB read error so we never overwrite Reserved/Pending/Spent proofs.
        let existing = db
            .get_proofs(Some(parsed_mint.clone()), None, None, None)
            .await
            .map_err(|e| {
                CashuEngineError::new(
                    CashuErrorKind::Database,
                    format!("Failed querying existing proofs before injection: {e}"),
                )
            })?;
        let existing_secrets: HashSet<String> = existing
            .iter()
            .map(|p| p.proof.secret.to_string())
            .collect();
        let non_unspent_ys: HashSet<CdkPublicKey> = existing
            .into_iter()
            .filter(|info| info.state != State::Unspent)
            .map(|info| info.y)
            .collect();

        let mut seen = HashSet::new();
        let mut to_insert = Vec::new();
        for p in cdk_proofs {
            let sec = p.secret.to_string();
            if existing_secrets.contains(&sec) || !seen.insert(sec) {
                continue;
            }
            if let Ok(y) = p.y()
                && non_unspent_ys.contains(&y)
            {
                continue;
            }
            if let Ok(info) = ProofInfo::new(p, parsed_mint.clone(), State::Unspent, currency.clone())
            {
                to_insert.push(info);
            }
        }
        if !to_insert.is_empty() {
            db.update_proofs(to_insert, vec![]).await.map_err(|e| {
                CashuEngineError::new(
                    CashuErrorKind::Database,
                    format!("Failed to inject proofs into localstore: {e}"),
                )
            })?;
        }
        Ok(())
    }
}

// ============================================================================
// Pure Conversion, Validation, and Safeguard Helpers
// ============================================================================

fn wallet_config_for_mint(mint_url: &MintUrl) -> WalletConfig {
    let config = WalletConfig::new()
        .with_target_proof_count(5)
        .with_metadata_cache_ttl(Some(std::time::Duration::from_secs(3600)));
    #[cfg(target_arch = "wasm32")]
    let config = config
        .with_mint_connector(Arc::new(HttpClient::new(mint_url.clone(), None)))
        .with_auth_connector(Arc::new(cdk::wallet::AuthHttpClient::new(
            mint_url.clone(),
            None,
        )));
    #[cfg(not(target_arch = "wasm32"))]
    let _ = mint_url;
    config
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_native_proxy_url(proxy_spec: &str) -> Result<Option<url::Url>, CashuEngineError> {
    let trimmed = proxy_spec.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let normalized = if let Some(rest) = trimmed.strip_prefix("onion://") {
        format!("socks5h://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("socks5://") {
        format!("socks5h://{rest}")
    } else if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("socks5h://{trimmed}")
    };
    let parsed = url::Url::parse(&normalized).map_err(|e| {
        CashuEngineError::generic(format!(
            "Invalid proxy URL '{trimmed}' for Cashu (failing closed): {e}"
        ))
    })?;
    if parsed.host_str().is_none() || parsed.port().is_none() {
        return Err(CashuEngineError::generic(format!(
            "Invalid proxy URL '{trimmed}' for Cashu (must include host and port)"
        )));
    }
    Ok(Some(parsed))
}

fn read_only_mint_http_client(
    mint_url: &MintUrl,
    proxy_url: Option<&str>,
) -> Result<HttpClient, CashuEngineError> {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(spec) = proxy_url
        && let Some(parsed) = parse_native_proxy_url(spec)?
    {
        return HttpClient::with_proxy(mint_url.clone(), parsed, None, false)
            .map_err(|e| cdk_err_to_engine("Failed to configure proxied mint client", e));
    }
    #[cfg(target_arch = "wasm32")]
    let _ = proxy_url;
    Ok(HttpClient::new(mint_url.clone(), None))
}

fn normalize_mint_url(url: &str) -> String {
    let mut normalized = url.trim().to_string();
    while normalized.ends_with('/') {
        normalized.pop();
    }
    if !normalized.starts_with("http://") && !normalized.starts_with("https://") {
        normalized = format!("https://{normalized}");
    }
    if let Ok(parsed) = url::Url::parse(&normalized)
        && let Some(host) = parsed.host_str()
    {
        let scheme = parsed.scheme();
        let port_str = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
        let path = parsed.path();
        let path_str = if path == "/" { "" } else { path };
        normalized = format!("{scheme}://{host}{port_str}{path_str}");
    }
    normalized
}

fn mint_matches(a: &str, b: &str) -> bool {
    normalize_mint_url(a) == normalize_mint_url(b)
}

fn parse_mint_url(s: &str) -> Result<MintUrl, CashuEngineError> {
    MintUrl::from_str(s)
        .map_err(|e| CashuEngineError::generic(format!("Invalid mint URL '{s}': {e}")))
}

fn parse_currency_unit(s: &str) -> CurrencyUnit {
    if s.trim().is_empty() {
        return CurrencyUnit::Sat;
    }
    CurrencyUnit::from_str(s).unwrap_or_else(|_| CurrencyUnit::Custom(s.to_string().into()))
}

fn cdk_err_to_engine(context: &str, err: cdk::Error) -> CashuEngineError {
    let kind = match &err {
        cdk::Error::TokenAlreadySpent => CashuErrorKind::TokenAlreadySpent,
        cdk::Error::TokenPending => CashuErrorKind::TokenPending,
        cdk::Error::P2PKConditionsNotMet(_)
        | cdk::Error::NUT11(_)
        | cdk::Error::SignatureMissingOrInvalid => CashuErrorKind::P2pkConditionsNotMet,
        cdk::Error::UnknownQuote => CashuErrorKind::UnknownQuote,
        cdk::Error::InsufficientFunds => CashuErrorKind::InsufficientFunds,
        cdk::Error::Database(_) => CashuErrorKind::Database,
        _ => CashuErrorKind::Generic,
    };
    CashuEngineError::new(kind, format!("{context}: {err}"))
}

fn cdk_state_to_dto(s: State) -> CashuProofState {
    match s {
        State::Unspent => CashuProofState::Unspent,
        State::Pending => CashuProofState::Pending,
        State::Reserved => CashuProofState::Reserved,
        State::PendingSpent => CashuProofState::PendingSpent,
        State::Spent => CashuProofState::Spent,
    }
}

fn dto_state_to_cdk(s: CashuProofState) -> State {
    match s {
        CashuProofState::Unspent => State::Unspent,
        CashuProofState::Pending => State::Pending,
        CashuProofState::Reserved => State::Reserved,
        CashuProofState::PendingSpent => State::PendingSpent,
        CashuProofState::Spent => State::Spent,
    }
}

fn cdk_mint_state_to_dto(s: MintQuoteState) -> CashuMintQuoteState {
    match s {
        MintQuoteState::Unpaid => CashuMintQuoteState::Unpaid,
        MintQuoteState::Paid => CashuMintQuoteState::Paid,
        MintQuoteState::Issued => CashuMintQuoteState::Issued,
    }
}

fn cdk_melt_state_to_dto(s: MeltQuoteState) -> CashuMeltQuoteState {
    match s {
        MeltQuoteState::Unpaid => CashuMeltQuoteState::Unpaid,
        MeltQuoteState::Pending => CashuMeltQuoteState::Pending,
        MeltQuoteState::Paid => CashuMeltQuoteState::Paid,
        MeltQuoteState::Unknown => CashuMeltQuoteState::Unknown,
        MeltQuoteState::Failed => CashuMeltQuoteState::Failed,
    }
}

fn cdk_proof_to_dto(p: &Proof) -> CashuProofDto {
    CashuProofDto {
        id: p.keyset_id.to_string(),
        amount: u64::from(p.amount),
        secret: p.secret.to_string(),
        c: p.c.to_hex(),
        witness: p.witness.as_ref().and_then(|w| serde_json::to_string(w).ok()),
        dleq: p.dleq.as_ref().map(|d| CashuDleqData {
            e: d.e.to_secret_hex(),
            s: d.s.to_secret_hex(),
            r: d.r.to_secret_hex(),
        }),
        p2pk_e: p.p2pk_e.map(|pk| pk.to_hex()),
        state: CashuProofState::Unspent,
    }
}

fn proof_info_to_dto(info: &ProofInfo) -> CashuProofInfoDto {
    let mut dto = cdk_proof_to_dto(&info.proof);
    let state = cdk_state_to_dto(info.state);
    dto.state = state;
    CashuProofInfoDto {
        proof: dto,
        y_hex: info.y.to_string(),
        mint_url: normalize_mint_url(&info.mint_url.to_string()),
        state,
        unit: info.unit.to_string(),
        used_by_operation: info.used_by_operation.map(|u| u.to_string()),
        has_spending_condition: info.spending_condition.is_some(),
    }
}

fn dto_to_cdk_proof(data: &CashuProofDto) -> Result<Proof, CashuEngineError> {
    let keyset_id = Id::from_str(&data.id)
        .map_err(|e| CashuEngineError::generic(format!("Invalid keyset ID '{}': {e}", data.id)))?;
    let secret = Secret::from_str(&data.secret)
        .map_err(|e| CashuEngineError::generic(format!("Invalid secret: {e}")))?;
    let c = CdkPublicKey::from_hex(&data.c)
        .map_err(|e| CashuEngineError::generic(format!("Invalid C point: {e}")))?;
    let witness = match data.witness.as_deref() {
        Some(w) if !w.is_empty() => Some(
            serde_json::from_str(w)
                .map_err(|e| CashuEngineError::generic(format!("Invalid witness JSON: {e}")))?,
        ),
        _ => None,
    };
    let dleq = match &data.dleq {
        Some(d) => Some(ProofDleq {
            e: CdkSecretKey::from_hex(&d.e)
                .map_err(|e| CashuEngineError::generic(format!("Invalid DLEQ e: {e}")))?,
            s: CdkSecretKey::from_hex(&d.s)
                .map_err(|e| CashuEngineError::generic(format!("Invalid DLEQ s: {e}")))?,
            r: CdkSecretKey::from_hex(&d.r)
                .map_err(|e| CashuEngineError::generic(format!("Invalid DLEQ r: {e}")))?,
        }),
        None => None,
    };
    let p2pk_e = match data.p2pk_e.as_deref() {
        Some(hex_str) if !hex_str.is_empty() => Some(
            CdkPublicKey::from_hex(hex_str)
                .map_err(|e| CashuEngineError::generic(format!("Invalid p2pk_e: {e}")))?,
        ),
        _ => None,
    };
    Ok(Proof {
        keyset_id,
        amount: Amount::from(data.amount),
        secret,
        c,
        witness,
        dleq,
        p2pk_e,
    })
}

fn dtos_to_cdk_proofs(dtos: &[CashuProofDto]) -> Result<Vec<Proof>, CashuEngineError> {
    dtos.iter().map(dto_to_cdk_proof).collect()
}

fn validate_proof_format(proof: &Proof) -> Result<(), String> {
    let keyset_str = proof.keyset_id.to_string();
    if keyset_str.len() != 16 && keyset_str.len() != 66 {
        return Err(format!(
            "Invalid keyset_id length: expected 16 or 66, got {}",
            keyset_str.len()
        ));
    }
    if proof.secret.to_string().is_empty() {
        return Err("Empty proof secret".to_string());
    }
    let c_hex = proof.c.to_hex();
    if c_hex.len() != 66 {
        return Err(format!(
            "Invalid C point length: expected 66, got {}",
            c_hex.len()
        ));
    }
    if u64::from(proof.amount) == 0 {
        return Err("Proof amount is zero".to_string());
    }
    Ok(())
}

fn parse_signing_keys(keys_hex: &[String]) -> Vec<CdkSecretKey> {
    let mut keys = Vec::with_capacity(keys_hex.len());
    let mut seen = HashSet::new();
    for hex_str in keys_hex {
        if let Ok(sk) = CdkSecretKey::from_hex(hex_str.trim())
            && seen.insert(sk.to_secret_hex())
        {
            keys.push(sk);
        }
    }
    keys
}

fn spec_to_spending_conditions(
    spec: &CashuSpendingConditionsSpec,
) -> Result<SpendingConditions, CashuEngineError> {
    let data_pk = CdkPublicKey::from_hex(&spec.data_pubkey_hex)
        .map_err(|e| CashuEngineError::generic(format!("Invalid P2PK pubkey: {e}")))?;
    let pubkeys = spec
        .pubkeys_hex
        .as_ref()
        .map(|list| {
            list.iter()
                .map(|h| {
                    CdkPublicKey::from_hex(h)
                        .map_err(|e| CashuEngineError::generic(format!("Invalid pubkey '{h}': {e}")))
                })
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?;
    let refund_keys = spec
        .refund_keys_hex
        .as_ref()
        .map(|list| {
            list.iter()
                .map(|h| {
                    CdkPublicKey::from_hex(h).map_err(|e| {
                        CashuEngineError::generic(format!("Invalid refund key '{h}': {e}"))
                    })
                })
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?;
    let needs_conditions = spec.locktime.is_some()
        || pubkeys.is_some()
        || refund_keys.is_some()
        || spec.num_sigs.is_some()
        || spec.sig_all
        || spec.num_sigs_refund.is_some();
    let conds = if needs_conditions {
        let sig_flag = if spec.sig_all {
            Some(SigFlag::SigAll)
        } else if spec.num_sigs.is_some() || pubkeys.is_some() {
            Some(SigFlag::SigInputs)
        } else {
            None
        };
        Some(
            Conditions::new(
                spec.locktime,
                pubkeys,
                refund_keys,
                spec.num_sigs,
                sig_flag,
                spec.num_sigs_refund,
            )
            .map_err(|e| CashuEngineError::generic(format!("Invalid spending conditions: {e}")))?,
        )
    } else {
        None
    };
    Ok(SpendingConditions::new_p2pk(data_pk, conds))
}

fn mint_info_to_dto(mint_info: MintInfo) -> CashuMintInfoDto {
    let mut supported_nuts = Vec::new();
    if !mint_info.nuts.nut04.methods.is_empty() {
        supported_nuts.push(4);
    }
    if !mint_info.nuts.nut05.methods.is_empty() {
        supported_nuts.push(5);
    }
    if mint_info.nuts.nut07.supported {
        supported_nuts.push(7);
    }
    if mint_info.nuts.nut08.supported {
        supported_nuts.push(8);
    }
    if mint_info.nuts.nut09.supported {
        supported_nuts.push(9);
    }
    if mint_info.nuts.nut10.supported {
        supported_nuts.push(10);
    }
    if mint_info.nuts.nut11.supported {
        supported_nuts.push(11);
    }
    if mint_info.nuts.nut12.supported {
        supported_nuts.push(12);
    }
    if mint_info.nuts.nut14.supported {
        supported_nuts.push(14);
    }
    if mint_info.nuts.nut20.supported {
        supported_nuts.push(20);
    }
    supported_nuts.sort();
    let supports_mpp = !mint_info.nuts.nut15.methods.is_empty();
    let supports_nut07 = mint_info.nuts.nut07.supported;
    let supports_onchain_mint = mint_info
        .nuts
        .nut04
        .methods
        .iter()
        .any(|m| m.method == PaymentMethod::Known(KnownMethod::Onchain));
    let supports_onchain_melt = mint_info
        .nuts
        .nut05
        .methods
        .iter()
        .any(|m| m.method == PaymentMethod::Known(KnownMethod::Onchain));
    let supports_bolt12_melt = mint_info
        .nuts
        .nut05
        .methods
        .iter()
        .any(|m| m.method == PaymentMethod::BOLT12);
    let melt_methods: Vec<(String, String)> = if mint_info.nuts.nut05.disabled {
        Vec::new()
    } else {
        mint_info
            .nuts
            .nut05
            .methods
            .iter()
            .map(|m| {
                (
                    m.method.to_string().to_ascii_lowercase(),
                    m.unit.to_string().to_ascii_lowercase(),
                )
            })
            .collect()
    };
    let contact = mint_info
        .contact
        .unwrap_or_default()
        .into_iter()
        .map(|c| (c.method.to_string(), c.info))
        .collect();
    CashuMintInfoDto {
        name: mint_info.name,
        description: mint_info.description,
        description_long: mint_info.description_long,
        supported_nuts,
        contact,
        motd: mint_info.motd,
        version: mint_info.version.map(|v| v.to_string()),
        supports_mpp,
        supports_nut07,
        supports_onchain_mint,
        supports_onchain_melt,
        supports_bolt12_melt,
        melt_methods,
    }
}

fn mint_quote_to_dto(quote: &MintQuote, mint_url: &str) -> CashuMintQuoteDto {
    CashuMintQuoteDto {
        quote_id: quote.id.clone(),
        invoice: quote.request.clone(),
        amount: quote.amount.map(u64::from),
        expiry: quote.expiry,
        state: cdk_mint_state_to_dto(quote.state),
        amount_paid: u64::from(quote.amount_paid),
        amount_issued: u64::from(quote.amount_issued),
        mint_url: normalize_mint_url(mint_url),
        has_secret_key: quote.secret_key.is_some(),
    }
}

fn melt_quote_to_dto(quote: &MeltQuote, mint_url: &str) -> CashuMeltQuoteDto {
    CashuMeltQuoteDto {
        quote_id: quote.id.clone(),
        invoice: quote.request.clone(),
        amount: u64::from(quote.amount),
        fee_reserve: u64::from(quote.fee_reserve),
        expiry: quote.expiry,
        state: cdk_melt_state_to_dto(quote.state),
        payment_proof: quote.payment_proof.clone(),
        mint_url: normalize_mint_url(mint_url),
    }
}

async fn wallet_keyset_infos(wallet: &Wallet) -> Result<Vec<KeySetInfo>, cdk::Error> {
    Ok(wallet
        .keysets(KeysetLoadPolicy::CacheThenNetwork)
        .await?
        .into_iter()
        .map(|k| KeySetInfo {
            id: k.id,
            unit: k.unit,
            active: k.active.unwrap_or(false),
            input_fee_ppk: k.input_fee_ppk,
            final_expiry: k.final_expiry,
        })
        .collect())
}

fn token_secrets_and_p2pk_e(token: &Token) -> Vec<(&Secret, Option<CdkPublicKey>)> {
    match token {
        Token::TokenV3(t) => t
            .token
            .iter()
            .flat_map(|kt| kt.proofs.iter().map(|p| (&p.secret, None)))
            .collect(),
        Token::TokenV4(t) => t
            .token
            .iter()
            .flat_map(|kt| kt.proofs.iter().map(|p| (&p.secret, p.p2pk_e)))
            .collect(),
    }
}

fn extract_p2pk_lock_preview(
    entries: &[(&Secret, Option<CdkPublicKey>)],
    our_pubkeys_hex: &[String],
    signing_keys_hex: &[String],
) -> Option<CashuP2pkLockDto> {
    let our_set: HashSet<String> = our_pubkeys_hex
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .collect();
    let (mut p2pk_locked, ephemeral_key) = entries.iter().find_map(|(secret, p2pk_e)| {
        let conditions: Option<SpendingConditions> = (*secret).try_into().ok();
        let has_p2bk = p2pk_e.is_some();
        conditions.and_then(|c| {
            c.pubkeys().and_then(|pks| pks.first().cloned()).map(|pk| {
                let pk_hex = pk.to_hex();
                let is_ours = our_set.contains(&pk_hex.to_ascii_lowercase());
                (
                    CashuP2pkLockDto {
                        lock_pubkey_hex: pk_hex,
                        is_ours,
                        is_p2bk: has_p2bk,
                    },
                    *p2pk_e,
                )
            })
        })
    })?;

    if !p2pk_locked.is_ours && p2pk_locked.is_p2bk {
        let signing_keys = parse_signing_keys(signing_keys_hex);
        let blinded_pubkey = CdkPublicKey::from_hex(&p2pk_locked.lock_pubkey_hex).ok();
        let is_p2bk_ours = match (blinded_pubkey, ephemeral_key) {
            (Some(bp), Some(ek)) => signing_keys.iter().any(|sk| {
                cdk::nuts::nut28::ecdh_kdf(sk, &ek, 0)
                    .ok()
                    .and_then(|r| cdk::nuts::nut28::blind_public_key(&sk.public_key(), &r).ok())
                    .is_some_and(|computed| computed.to_hex() == bp.to_hex())
            }),
            _ => false,
        };
        if is_p2bk_ours {
            p2pk_locked.is_ours = true;
        }
    }

    Some(p2pk_locked)
}

fn auto_pad_token_base64(token_string: &str) -> String {
    let cleaned: String = token_string.chars().filter(|c| !c.is_whitespace()).collect();
    let stripped = strip_cashu_uri_prefix(&cleaned);
    let base64_part = if stripped.starts_with("cashuA") || stripped.starts_with("cashuB") {
        &stripped[6..]
    } else {
        return stripped.to_string();
    };
    let remainder = base64_part.len() % 4;
    if remainder == 2 || remainder == 3 {
        format!("{stripped}{}", "=".repeat(4 - remainder))
    } else {
        stripped.to_string()
    }
}

fn parse_mint_quote_payment_method(method: &str) -> PaymentMethod {
    match method.trim().to_ascii_lowercase().as_str() {
        "onchain" => PaymentMethod::Known(KnownMethod::Onchain),
        "bolt12" => PaymentMethod::BOLT12,
        _ => PaymentMethod::BOLT11,
    }
}

/// Build an adaptive sequence of NUT-20 derivation search limits that starts
/// past `current_counter` with a generous gap and scales up to
/// [`NUT20_KEY_SEARCH_MAX_LIMIT`] so cross-device recovery works beyond 20
/// lifetime mint quotes.
fn nut20_key_search_limits(current_counter: u32) -> Vec<u32> {
    let first = current_counter
        .saturating_add(NUT20_KEY_SEARCH_INITIAL_GAP)
        .clamp(NUT20_KEY_SEARCH_INITIAL_GAP, NUT20_KEY_SEARCH_MAX_LIMIT);
    let mut limits = vec![first];
    let mut limit = first;
    while limit < NUT20_KEY_SEARCH_MAX_LIMIT {
        limit = limit.saturating_mul(4).min(NUT20_KEY_SEARCH_MAX_LIMIT);
        limits.push(limit);
    }
    limits
}

fn build_hashed_preimage_map(preimages: &[String]) -> HashMap<String, String> {
    use bitcoin::hashes::{sha256, Hash};
    let mut map = HashMap::new();
    for p in preimages {
        let trimmed = p.trim();
        if let Ok(bytes) = hex::decode(trimmed) {
            let hash_hex = sha256::Hash::hash(&bytes).to_string();
            map.insert(hash_hex, trimmed.to_string());
        }
    }
    map
}

fn has_expired_htlc_without_preimage(proofs: &[Proof], preimages: &[String], now_secs: u64) -> bool {
    let provided = build_hashed_preimage_map(preimages);
    proofs.iter().any(|proof| {
        let Ok(nut10) = cdk::nuts::nut10::Secret::try_from(proof.secret.clone()) else {
            return false;
        };
        if nut10.kind() != cdk::nuts::nut10::Kind::HTLC {
            return false;
        }
        if provided.contains_key(nut10.secret_data().data()) {
            return false;
        }
        let Ok(conditions) =
            Conditions::try_from(nut10.secret_data().tags().cloned().unwrap_or_default())
        else {
            return false;
        };
        conditions.locktime.is_some_and(|lt| lt < now_secs)
    })
}

fn collect_nut10_all_pubkeys(proof: &Proof) -> Vec<CdkPublicKey> {
    let Ok(nut10) = cdk::nuts::nut10::Secret::try_from(proof.secret.clone()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if nut10.kind() == cdk::nuts::nut10::Kind::P2PK
        && let Ok(pk) = CdkPublicKey::from_str(nut10.secret_data().data())
    {
        out.push(pk);
    }
    if let Ok(cond) =
        Conditions::try_from(nut10.secret_data().tags().cloned().unwrap_or_default())
    {
        if let Some(mut pks) = cond.pubkeys {
            out.append(&mut pks);
        }
        if let Some(mut refunds) = cond.refund_keys {
            out.append(&mut refunds);
        }
    }
    out
}

/// Prepare and locally verify a batch of proofs containing at least one expired
/// NUT-14 HTLC refund proof (without a preimage). Mirrors upstream CDK's
/// `ReceiveSaga::prepare` fix (`e5cabc022`) while deduplicating signatures per
/// x-only pubkey.
fn presign_and_verify_expired_htlc_proofs(
    proofs: &mut [Proof],
    signing_keys: &[CdkSecretKey],
    preimages: &[String],
    now_secs: u64,
) -> Result<(), CashuEngineError> {
    let hashed_to_preimage = build_hashed_preimage_map(preimages);

    let mut unique_keys: Vec<(cdk::secp256k1::XOnlyPublicKey, CdkSecretKey)> = Vec::new();
    let mut seen_xonly = HashSet::new();
    for sk in signing_keys {
        let xonly = sk.public_key().x_only_public_key();
        if seen_xonly.insert(xonly) {
            unique_keys.push((xonly, sk.clone()));
        }
    }
    let key_by_xonly: HashMap<_, _> = unique_keys.iter().cloned().collect();

    for proof in proofs.iter_mut() {
        let Ok(nut10) = cdk::nuts::nut10::Secret::try_from(proof.secret.clone()) else {
            continue;
        };
        let Ok(conditions) =
            Conditions::try_from(nut10.secret_data().tags().cloned().unwrap_or_default())
        else {
            continue;
        };
        if conditions.sig_flag == SigFlag::SigAll {
            return Err(CashuEngineError::generic(
                "Expired HTLC refunds with SIG_ALL are not yet supported without the preimage",
            ));
        }

        let mut pubkeys = Vec::new();
        match nut10.kind() {
            cdk::nuts::nut10::Kind::P2PK => {
                let data_key = CdkPublicKey::from_str(nut10.secret_data().data()).map_err(|e| {
                    CashuEngineError::generic(format!("Invalid P2PK pubkey in secret: {e}"))
                })?;
                pubkeys.push(data_key);
            }
            cdk::nuts::nut10::Kind::HTLC => {
                let hash = nut10.secret_data().data();
                match hashed_to_preimage.get(hash) {
                    Some(preimage) => proof.add_preimage(preimage.clone()),
                    None if conditions.locktime.is_some_and(|lt| lt < now_secs) => {}
                    None => {
                        return Err(cdk_err_to_engine(
                            "HTLC preimage required before locktime expires",
                            cdk::Error::PreimageNotProvided,
                        ));
                    }
                }
            }
        }
        if let Some(mut cond_pks) = conditions.pubkeys {
            pubkeys.append(&mut cond_pks);
        }
        if let Some(mut refund_pks) = conditions.refund_keys {
            pubkeys.append(&mut refund_pks);
        }

        // Track x-only pubkeys already validly signed to avoid DuplicateSignature.
        let msg = proof.secret.as_bytes().to_vec();
        let mut already_signed = HashSet::new();
        if let Some(sigs) = proof.witness.as_ref().and_then(|w| w.signatures()) {
            for sig_str in sigs {
                if let Ok(sig) = cdk::secp256k1::schnorr::Signature::from_str(&sig_str) {
                    for pk in &pubkeys {
                        if pk.verify(&msg, &sig).is_ok() {
                            already_signed.insert(pk.x_only_public_key());
                        }
                    }
                }
            }
        }

        for (i, pubkey) in pubkeys.iter().enumerate() {
            let xonly = pubkey.x_only_public_key();
            if already_signed.contains(&xonly) {
                continue;
            }
            if let Some(ephemeral_key) = proof.p2pk_e {
                let slot = match nut10.kind() {
                    cdk::nuts::nut10::Kind::P2PK => i as u8,
                    cdk::nuts::nut10::Kind::HTLC => (i + 1) as u8,
                };
                for (_, sk) in &unique_keys {
                    if let Ok(r) = cdk::nuts::nut28::ecdh_kdf(sk, &ephemeral_key, slot)
                        && let Ok(derived) =
                            cdk::nuts::nut28::derive_signing_key_bip340(sk, &r, pubkey)
                    {
                        proof.sign_p2pk(derived).map_err(|e| {
                            CashuEngineError::generic(format!("Failed signing P2BK proof: {e}"))
                        })?;
                        already_signed.insert(xonly);
                        break;
                    }
                }
            } else if let Some(sk) = key_by_xonly.get(&xonly) {
                proof.sign_p2pk(sk.clone()).map_err(|e| {
                    CashuEngineError::generic(format!("Failed signing NUT-10 proof: {e}"))
                })?;
                already_signed.insert(xonly);
            }
        }

        match nut10.kind() {
            cdk::nuts::nut10::Kind::P2PK => proof.verify_p2pk().map_err(|e| {
                cdk_err_to_engine("P2PK spending condition verification failed", e.into())
            })?,
            cdk::nuts::nut10::Kind::HTLC => proof.verify_htlc().map_err(|e| {
                cdk_err_to_engine("HTLC refund verification failed", e.into())
            })?,
        }
    }

    Ok(())
}

/// CDK 0.18.8 PR #2830 safeguard: re-bind `used_by_operation` on send sagas so
/// ONLY the `PendingSpent` sent proofs carry `Some(operation_id)` and `Spent`
/// swap inputs are detached to `None`.
pub async fn rebind_send_saga_proof_operation_in_db<D>(
    localstore: &D,
    operation_id: uuid::Uuid,
    sent_proofs: &[Proof],
) -> Result<(), String>
where
    D: WalletDatabase<cdk_common::database::Error> + ?Sized,
{
    let sent_ys: Vec<CdkPublicKey> = sent_proofs.iter().filter_map(|p| p.y().ok()).collect();
    let sent_y_set: HashSet<CdkPublicKey> = sent_ys.iter().copied().collect();
    let mut updates: Vec<ProofInfo> = Vec::new();

    if let Ok(reserved) = localstore.get_reserved_proofs(&operation_id).await {
        for mut info in reserved {
            if info.state == State::Spent && !sent_y_set.contains(&info.y) {
                info.used_by_operation = None;
                updates.push(info);
            }
        }
    }
    if !sent_ys.is_empty()
        && let Ok(sent_infos) = localstore.get_proofs_by_ys(sent_ys).await
    {
        for mut info in sent_infos {
            if info.state == State::PendingSpent && info.used_by_operation != Some(operation_id) {
                info.used_by_operation = Some(operation_id);
                updates.push(info);
            }
        }
    }
    if !updates.is_empty() {
        localstore
            .update_proofs(updates, vec![])
            .await
            .map_err(|e| format!("Failed to rebind send saga operation_id {operation_id}: {e}"))?;
    }
    Ok(())
}

/// Returns `true` strictly when a pending send's proofs have NO NUT-10 spending
/// conditions (safe for `Wallet::revoke_send()`'s unsigned swap).
pub fn is_send_saga_bearer(reserved_proofs: &[ProofInfo], saga_proofs: Option<&[Proof]>) -> bool {
    if reserved_proofs.iter().any(|p| p.spending_condition.is_some()) {
        return false;
    }
    if reserved_proofs
        .iter()
        .any(|p| cdk::nuts::nut10::Secret::try_from(p.proof.secret.clone()).is_ok())
    {
        return false;
    }
    if let Some(proofs) = saga_proofs
        && proofs
            .iter()
            .any(|p| cdk::nuts::nut10::Secret::try_from(p.secret.clone()).is_ok())
    {
        return false;
    }
    true
}

/// Build CDK `SendOptions` preserving exact-amount escrow semantics (`include_fee: false`
/// keeps the output token equal to `amount` on fee-charging mints, paying input swap fees
/// from the sender's wallet change instead of inflating the locked token).
pub fn build_send_options(
    conditions: Option<SpendingConditions>,
    include_fee: bool,
    exact_amount: bool,
    use_p2bk: bool,
    p2pk_signing_keys: Vec<CdkSecretKey>,
) -> SendOptions {
    let send_kind = if exact_amount || conditions.is_some() {
        SendKind::OnlineExact
    } else {
        SendKind::OnlineTolerance(Amount::from(1))
    };
    SendOptions {
        conditions,
        include_fee,
        send_kind,
        use_p2bk,
        p2pk_signing_keys,
        ..Default::default()
    }
}

/// Match a re-fetched NUT-30 on-chain melt quote against the user-selected fee
/// option by `(fee_index, fee_reserve, estimated_blocks)` (ignoring stale quote_id).
pub fn fresh_quote_matches_fee_option(
    fresh: &MeltQuote,
    selected: &CashuOnchainFeeOptionDto,
) -> bool {
    fresh.fee_index.unwrap_or(0) as u64 == selected.fee_index
        && u64::from(fresh.fee_reserve) == selected.fee_reserve_sats
        && fresh
            .estimated_blocks
            .is_none_or(|blocks| selected.estimated_blocks == 0 || blocks == selected.estimated_blocks)
}

fn collect_p2pk_allowed_pubkeys(proof: &Proof) -> Vec<CdkPublicKey> {
    let Ok(nut10) = cdk::nuts::nut10::Secret::try_from(proof.secret.clone()) else {
        return Vec::new();
    };
    if nut10.kind() != cdk::nuts::nut10::Kind::P2PK {
        return Vec::new();
    }
    let mut allowed = Vec::new();
    let mut seen = HashSet::new();
    if let Ok(data_pk) = CdkPublicKey::from_str(nut10.secret_data().data())
        && seen.insert(data_pk.x_only_public_key())
    {
        allowed.push(data_pk);
    }
    if let Ok(cond) =
        Conditions::try_from(nut10.secret_data().tags().cloned().unwrap_or_default())
    {
        if let Some(pks) = cond.pubkeys {
            for pk in pks {
                if seen.insert(pk.x_only_public_key()) {
                    allowed.push(pk);
                }
            }
        }
        if let Some(rpks) = cond.refund_keys {
            for pk in rpks {
                if seen.insert(pk.x_only_public_key()) {
                    allowed.push(pk);
                }
            }
        }
    }
    allowed
}

/// Attach externally collected Schnorr signatures (matched by exact proof secret)
/// while deduplicating identical signature strings and duplicate signatures from the
/// same x-only signer pubkey already present in `proof.witness`.
fn attach_dedup_external_sigs(proofs: &mut [Proof], external_sigs: &[(String, String)]) {
    for proof in proofs.iter_mut() {
        let secret_str = proof.secret.to_string();
        let allowed_pubkeys = collect_p2pk_allowed_pubkeys(proof);
        let msg = proof.secret.as_bytes();
        let mut seen_strings: HashSet<String> = HashSet::new();
        let mut signed_xonly = HashSet::new();
        if let Some(existing_sigs) = proof.witness.as_ref().and_then(|w| w.signatures()) {
            for sig_str in existing_sigs {
                if let Ok(sig) = cdk::secp256k1::schnorr::Signature::from_str(&sig_str) {
                    for pk in &allowed_pubkeys {
                        if pk.verify(msg, &sig).is_ok() {
                            signed_xonly.insert(pk.x_only_public_key());
                        }
                    }
                }
                seen_strings.insert(sig_str);
            }
        }
        let mut to_add = Vec::new();
        for (sec, sig) in external_sigs {
            let trimmed = sig.trim();
            if sec != &secret_str || trimmed.is_empty() || !seen_strings.insert(trimmed.to_string())
            {
                continue;
            }
            let mut duplicate_signer = false;
            if let Ok(parsed_sig) = cdk::secp256k1::schnorr::Signature::from_str(trimmed) {
                for pk in &allowed_pubkeys {
                    if pk.verify(msg, &parsed_sig).is_ok()
                        && !signed_xonly.insert(pk.x_only_public_key())
                    {
                        duplicate_signer = true;
                        break;
                    }
                }
            }
            if !duplicate_signer {
                to_add.push(trimmed.to_string());
            }
        }
        if !to_add.is_empty() {
            match proof.witness.as_mut() {
                Some(w) => w.add_signatures(to_add),
                None => {
                    proof.witness = Some(Witness::P2PKWitness(P2PKWitness {
                        signatures: to_add,
                    }));
                }
            }
        }
    }
}

/// Pre-sign each NUT-11 `SigInputs` P2PK proof at most ONCE per unique x-only public key
/// across the deduplicated union `data_pubkey ∪ pubkeys ∪ refund_keys`.
///
/// Works around CDK 0.18.8's `ReceiveSaga::prepare`, which concatenates
/// `data + pubkeys + refund_keys` without deduplicating (causing `DuplicateSignature`
/// on Mostro 2-of-3 escrows where `seller_pk` is required in both `pubkeys` and
/// `refund_keys`).
///
/// Returns `Ok(true)` when all P2PK proofs are `SigInputs` and pre-signed (caller
/// must pass `&[]` for `p2pk_signing_keys` to `ReceiveOptions`), or `Ok(false)`
/// when any proof requires `SigFlag::SigAll` (caller falls back to CDK signing).
fn presign_p2pk_proofs_dedup(
    proofs: &mut [Proof],
    signing_keys: &[CdkSecretKey],
) -> Result<bool, CashuEngineError> {
    if signing_keys.is_empty() {
        return Ok(false);
    }
    // Check up front whether any proof uses SigAll before mutating witnesses.
    for proof in proofs.iter() {
        let Ok(nut10) = cdk::nuts::nut10::Secret::try_from(proof.secret.clone()) else {
            continue;
        };
        if nut10.kind() != cdk::nuts::nut10::Kind::P2PK {
            continue;
        }
        if let Ok(cond) =
            Conditions::try_from(nut10.secret_data().tags().cloned().unwrap_or_default())
            && cond.sig_flag == SigFlag::SigAll
        {
            return Ok(false);
        }
    }

    // Deduplicate caller signing keys by x-only public key (matching NUT-11 verification).
    let mut unique_keys = Vec::with_capacity(signing_keys.len());
    let mut seen_sk_xonly = HashSet::with_capacity(signing_keys.len());
    for sk in signing_keys {
        let xonly = sk.public_key().x_only_public_key();
        if seen_sk_xonly.insert(xonly) {
            unique_keys.push((xonly, sk));
        }
    }

    for proof in proofs.iter_mut() {
        let allowed_pubkeys = collect_p2pk_allowed_pubkeys(proof);
        if allowed_pubkeys.is_empty() {
            continue;
        }
        let allowed_xonly: HashSet<_> = allowed_pubkeys
            .iter()
            .map(CdkPublicKey::x_only_public_key)
            .collect();

        // Identify x-only pubkeys that ALREADY have a valid Schnorr signature in `proof.witness`.
        let msg = proof.secret.as_bytes();
        let mut already_signed = HashSet::new();
        if let Some(sigs) = proof.witness.as_ref().and_then(|w| w.signatures()) {
            for sig_str in sigs {
                if let Ok(sig) = cdk::secp256k1::schnorr::Signature::from_str(&sig_str) {
                    for pk in &allowed_pubkeys {
                        if pk.verify(msg, &sig).is_ok() {
                            already_signed.insert(pk.x_only_public_key());
                        }
                    }
                }
            }
        }

        for &(xonly, sk) in &unique_keys {
            if allowed_xonly.contains(&xonly) && already_signed.insert(xonly) {
                proof.sign_p2pk(sk.clone()).map_err(|e| {
                    CashuEngineError::generic(format!("Failed to sign P2PK proof: {e}"))
                })?;
            }
        }
    }

    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_melt_quote(
        fee_index: Option<u32>,
        fee_reserve_sats: u64,
        estimated_blocks: Option<u32>,
    ) -> MeltQuote {
        MeltQuote {
            id: "fresh-quote-id".to_string(),
            mint_url: None,
            unit: CurrencyUnit::Sat,
            amount: Amount::from(1000),
            request: "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4".to_string(),
            fee_reserve: Amount::from(fee_reserve_sats),
            state: MeltQuoteState::Unpaid,
            expiry: 0,
            payment_proof: None,
            estimated_blocks,
            fee_index,
            payment_method: PaymentMethod::Known(KnownMethod::Onchain),
            used_by_operation: None,
            version: 0,
        }
    }

    #[test]
    fn onchain_fee_option_matching_enforces_fee_identity() {
        let selected = CashuOnchainFeeOptionDto {
            quote_id: "stale-quote-id".into(),
            fee_index: 2,
            fee_reserve_sats: 150,
            estimated_blocks: 6,
        };
        assert!(fresh_quote_matches_fee_option(
            &test_melt_quote(Some(2), 150, Some(6)),
            &selected
        ));
        assert!(!fresh_quote_matches_fee_option(
            &test_melt_quote(Some(2), 300, Some(6)),
            &selected
        ));
        assert!(!fresh_quote_matches_fee_option(
            &test_melt_quote(Some(1), 150, Some(6)),
            &selected
        ));
        assert!(fresh_quote_matches_fee_option(
            &test_melt_quote(Some(2), 150, None),
            &selected
        ));
    }

    #[test]
    fn send_saga_bearer_rejects_p2pk_proofs() {
        let ks = Id::from_str("009a1f293253e41e").unwrap();
        let mint: MintUrl = "https://mint.example".parse().unwrap();
        let bearer = Proof::new(
            Amount::from(64),
            ks,
            Secret::generate(),
            CdkSecretKey::generate().public_key(),
        );
        let bearer_info =
            ProofInfo::new(bearer.clone(), mint.clone(), State::PendingSpent, CurrencyUnit::Sat)
                .unwrap();
        assert!(is_send_saga_bearer(&[bearer_info], Some(&[bearer])));

        let p2pk_cond = SpendingConditions::new_p2pk(CdkSecretKey::generate().public_key(), None);
        let p2pk = Proof::new(
            Amount::from(32),
            ks,
            Secret::try_from(p2pk_cond).unwrap(),
            CdkSecretKey::generate().public_key(),
        );
        let p2pk_info =
            ProofInfo::new(p2pk.clone(), mint, State::PendingSpent, CurrencyUnit::Sat).unwrap();
        assert!(!is_send_saga_bearer(&[p2pk_info], Some(&[p2pk])));
    }

    #[test]
    fn exact_escrow_send_options_disables_receiver_fee_inflation() {
        let p2pk_cond = SpendingConditions::new_p2pk(CdkSecretKey::generate().public_key(), None);
        let opts = build_send_options(Some(p2pk_cond), false, true, false, Vec::new());
        assert!(!opts.include_fee, "escrow lock must never inflate token with receiver fee");
        assert!(matches!(opts.send_kind, SendKind::OnlineExact));
        assert!(opts.conditions.is_some());

        let bearer_opts = build_send_options(None, true, false, false, Vec::new());
        assert!(bearer_opts.include_fee);
        assert!(matches!(bearer_opts.send_kind, SendKind::OnlineTolerance(_)));
    }

    #[test]
    fn presign_2of3_mostro_escrow_deduplicates_seller_key_across_all_three_paths() {
        let buyer_sk = CdkSecretKey::generate();
        let seller_sk = CdkSecretKey::generate();
        let daemon_sk = CdkSecretKey::generate();
        let ks = Id::from_str("009a1f293253e41e").unwrap();

        let make_escrow_proof = |locktime: u64| -> Proof {
            // Exact Mostro 2-of-3 condition: data=buyer, pubkeys=[seller, daemon],
            // refund_keys=[seller], num_sigs=2, num_sigs_refund=1, SigInputs.
            let cond = SpendingConditions::new_p2pk(
                buyer_sk.public_key(),
                Some(Conditions {
                    locktime: Some(locktime),
                    pubkeys: Some(vec![seller_sk.public_key(), daemon_sk.public_key()]),
                    refund_keys: Some(vec![seller_sk.public_key()]),
                    num_sigs: Some(2),
                    sig_flag: SigFlag::SigInputs,
                    num_sigs_refund: Some(1),
                }),
            );
            Proof::new(
                Amount::from(1000),
                ks,
                Secret::try_from(cond).expect("nut10 secret"),
                CdkSecretKey::generate().public_key(),
            )
        };

        let future_locktime = 4_102_444_800u64; // year 2100
        let past_locktime = 1_700_000_000u64; // elapsed

        // 1. Cooperative release (buyer + seller) before locktime
        let mut coop = make_escrow_proof(future_locktime);
        let buyer_sig = buyer_sk.sign(coop.secret.as_bytes()).unwrap().to_string();
        let mut proofs = vec![coop.clone()];
        attach_dedup_external_sigs(&mut proofs, &[(coop.secret.to_string(), buyer_sig)]);
        assert!(presign_p2pk_proofs_dedup(&mut proofs, &[seller_sk.clone()]).unwrap());
        assert_eq!(proofs[0].witness.as_ref().unwrap().signatures().unwrap().len(), 2);
        proofs[0]
            .verify_p2pk()
            .expect("cooperative 2-of-3 buyer+seller sweep must verify");

        // 2. Dispute resolution (daemon + seller) before locktime
        let dispute = make_escrow_proof(future_locktime);
        let daemon_sig = daemon_sk.sign(dispute.secret.as_bytes()).unwrap().to_string();
        let mut proofs = vec![dispute.clone()];
        attach_dedup_external_sigs(&mut proofs, &[(dispute.secret.to_string(), daemon_sig)]);
        assert!(presign_p2pk_proofs_dedup(&mut proofs, &[seller_sk.clone()]).unwrap());
        assert_eq!(proofs[0].witness.as_ref().unwrap().signatures().unwrap().len(), 2);
        proofs[0]
            .verify_p2pk()
            .expect("dispute 2-of-3 daemon+seller sweep must verify");

        // 3. Post-locktime seller refund (seller alone — key is in BOTH pubkeys AND refund_keys!)
        let refund = make_escrow_proof(past_locktime);
        let mut proofs = vec![refund];
        assert!(presign_p2pk_proofs_dedup(&mut proofs, &[seller_sk.clone()]).unwrap());
        assert_eq!(
            proofs[0].witness.as_ref().unwrap().signatures().unwrap().len(),
            1,
            "seller key listed in both pubkeys and refund_keys must be signed strictly once"
        );
        proofs[0]
            .verify_p2pk()
            .expect("post-locktime seller refund must verify without DuplicateSignature");

        // 4. Pre-existing seller sig in external_sigs must NOT produce a duplicate signature
        coop.sign_p2pk(seller_sk.clone()).unwrap();
        let seller_sig = coop
            .witness
            .as_ref()
            .unwrap()
            .signatures()
            .unwrap()[0]
            .clone();
        let mut proofs = vec![make_escrow_proof(past_locktime)];
        let refund_secret = proofs[0].secret.to_string();
        let sig_for_refund = seller_sk
            .sign(proofs[0].secret.as_bytes())
            .unwrap()
            .to_string();
        let sig_for_refund_alt = seller_sk
            .sign(proofs[0].secret.as_bytes())
            .unwrap()
            .to_string();
        attach_dedup_external_sigs(
            &mut proofs,
            &[
                (refund_secret.clone(), sig_for_refund.clone()),
                (refund_secret.clone(), sig_for_refund),
                (refund_secret, sig_for_refund_alt),
            ],
        );
        let _ = seller_sig;
        assert!(presign_p2pk_proofs_dedup(&mut proofs, &[seller_sk.clone()]).unwrap());
        assert_eq!(
            proofs[0].witness.as_ref().unwrap().signatures().unwrap().len(),
            1,
            "pre-existing valid seller signature must not be duplicated"
        );
        proofs[0].verify_p2pk().expect("deduped pre-existing sig verifies");
    }

    #[test]
    fn offline_token_preview_extracts_p2pk_and_p2bk_without_repo() {
        let recv_sk = CdkSecretKey::generate();
        let eph_sk = CdkSecretKey::generate();
        let r = cdk::nuts::nut28::ecdh_kdf(&eph_sk, &recv_sk.public_key(), 0).unwrap();
        let blinded_pk = cdk::nuts::nut28::blind_public_key(&recv_sk.public_key(), &r).unwrap();

        let ks = Id::from_str("009a1f293253e41e").unwrap();
        let mint: MintUrl = "https://unknown-mint.invalid".parse().unwrap();
        let mut proof = Proof::new(
            Amount::from(50),
            ks,
            Secret::try_from(SpendingConditions::new_p2pk(blinded_pk, None)).unwrap(),
            CdkSecretKey::generate().public_key(),
        );
        proof.p2pk_e = Some(eph_sk.public_key());

        let token = Token::new(mint, vec![proof], Some("p2bk memo".into()), CurrencyUnit::Usd);
        let entries = token_secrets_and_p2pk_e(&token);
        assert_eq!(entries.len(), 1);
        let lock = extract_p2pk_lock_preview(&entries, &[], &[recv_sk.to_secret_hex()])
            .expect("must detect P2BK lock offline");
        assert!(lock.is_p2bk);
        assert!(lock.is_ours);
    }

    #[test]
    fn nut20_key_search_scales_past_twenty_and_maps_bolt12() {
        assert_eq!(parse_mint_quote_payment_method("bolt12"), PaymentMethod::BOLT12);
        assert_eq!(
            parse_mint_quote_payment_method("BOLT12"),
            PaymentMethod::BOLT12
        );
        assert_eq!(
            parse_mint_quote_payment_method("onchain"),
            PaymentMethod::Known(KnownMethod::Onchain)
        );
        assert_eq!(parse_mint_quote_payment_method("bolt11"), PaymentMethod::BOLT11);

        let limits = nut20_key_search_limits(0);
        assert!(limits.first().copied().unwrap() >= 64);
        assert_eq!(*limits.last().unwrap(), NUT20_KEY_SEARCH_MAX_LIMIT);

        let high_limits = nut20_key_search_limits(150);
        assert!(high_limits[0] >= 214);
        assert_eq!(*high_limits.last().unwrap(), NUT20_KEY_SEARCH_MAX_LIMIT);
    }

    #[test]
    fn expired_htlc_refund_signs_and_verifies_without_preimage() {
        let receiver_sk = CdkSecretKey::generate();
        let refund_sk = CdkSecretKey::generate();
        let wrong_sk = CdkSecretKey::generate();
        let ks = Id::from_str("009a1f293253e41e").unwrap();
        let secret_preimage = "42".repeat(32);

        let make_htlc = |locktime: u64, refund_keys: Option<Vec<CdkPublicKey>>| -> Proof {
            let num_sigs_refund = refund_keys.as_ref().map(|_| 1);
            let cond = SpendingConditions::new_htlc(
                secret_preimage.clone(),
                Some(Conditions {
                    locktime: Some(locktime),
                    pubkeys: Some(vec![receiver_sk.public_key()]),
                    refund_keys,
                    num_sigs: None,
                    sig_flag: SigFlag::SigInputs,
                    num_sigs_refund,
                }),
            )
            .expect("valid htlc");
            Proof::new(
                Amount::from(500),
                ks,
                Secret::try_from(cond).expect("nut10 htlc secret"),
                CdkSecretKey::generate().public_key(),
            )
        };

        let now = crate::now_secs();
        let past = now.saturating_sub(3600);
        let future = now.saturating_add(3600);

        // 1. Expired HTLC with refund key & NO preimage succeeds and verifies locally.
        let mut expired = vec![make_htlc(past, Some(vec![refund_sk.public_key()]))];
        assert!(has_expired_htlc_without_preimage(&expired, &[], now));
        presign_and_verify_expired_htlc_proofs(&mut expired, &[refund_sk.clone()], &[], now)
            .expect("expired HTLC refund without preimage must verify");
        expired[0].verify_htlc().expect("verify_htlc passes");

        // 2. Expired HTLC with NO refund keys (anyone can spend) & NO preimage succeeds.
        let mut anyone = vec![make_htlc(past, None)];
        assert!(has_expired_htlc_without_preimage(&anyone, &[], now));
        presign_and_verify_expired_htlc_proofs(&mut anyone, &[], &[], now)
            .expect("anyone-can-spend expired HTLC must verify");

        // 3. Expired HTLC with WRONG refund key is rejected cleanly.
        let mut wrong = vec![make_htlc(past, Some(vec![refund_sk.public_key()]))];
        assert!(presign_and_verify_expired_htlc_proofs(&mut wrong, &[wrong_sk], &[], now).is_err());

        // 4. Unexpired HTLC without preimage is NOT treated as expired refund and fails.
        let mut unexpired = vec![make_htlc(future, Some(vec![refund_sk.public_key()]))];
        assert!(!has_expired_htlc_without_preimage(&unexpired, &[], now));
        assert!(
            presign_and_verify_expired_htlc_proofs(&mut unexpired, &[refund_sk], &[], now).is_err()
        );

        // 5. Expired HTLC where preimage IS supplied does not trigger refund fallback.
        let with_preimage = vec![make_htlc(past, Some(vec![receiver_sk.public_key()]))];
        assert!(!has_expired_htlc_without_preimage(
            &with_preimage,
            &[secret_preimage],
            now
        ));
    }

    #[cfg(feature = "native")]
    #[tokio::test]
    async fn native_host_init_offline_preview_and_identity_switch() {
        let dir = std::env::temp_dir().join(format!(
            "nostrblue-host-p1-test-{}",
            uuid::Uuid::new_v4()
        ));
        let dir_str = dir.to_string_lossy().into_owned();
        let seed_hex = "11".repeat(64);
        let pk_a = "aa".repeat(32);
        let pk_b = "bb".repeat(32);

        let mut host = CashuEngineHost::new();

        // P1-32: Init with an unreachable initial mint must succeed offline (no network stall).
        let init_a = host
            .dispatch(CashuWorkerRequest::Init {
                seed_hex: seed_hex.clone(),
                account_pubkey_hex: Some(pk_a.clone()),
                seed_tag: None,
                initial_mints: vec!["https://unreachable-mint-a.invalid".into()],
                proxy_url: None,
                data_dir: Some(dir_str.clone()),
                legacy_claimed_on_host: false,
                legacy_per_account_claimed_on_host: false,
            })
            .await;
        assert!(
            matches!(init_a, CashuWorkerOutcome::Ok { .. }),
            "offline init must succeed: {init_a:?}"
        );

        // P1-30: Saga recovery & orphaned reservation cleanup must succeed on fresh native DB.
        let rec = host
            .dispatch(CashuWorkerRequest::RecoverIncompleteSagas {
                mint_urls: Vec::new(),
            })
            .await;
        assert!(matches!(
            rec,
            CashuWorkerOutcome::Ok {
                response: CashuWorkerResponse::SagaRecovery { ref result }
            } if result.failed == 0
        ));
        let rel = host
            .dispatch(CashuWorkerRequest::ReleaseOrphanedMintQuoteReservations)
            .await;
        assert!(matches!(rel, CashuWorkerOutcome::Ok { .. }));

        // P1-31: PreviewToken must succeed for unknown mints AND unadded units (reporting is_new_mint).
        let ks = Id::from_str("009a1f293253e41e").unwrap();
        let unknown_mint: MintUrl = "https://brand-new-mint.invalid".parse().unwrap();
        let proof = Proof::new(
            Amount::from(21),
            ks,
            Secret::generate(),
            CdkSecretKey::generate().public_key(),
        );
        let v4_token = Token::new(
            unknown_mint,
            vec![proof.clone()],
            Some("hello unknown".into()),
            CurrencyUnit::Usd,
        );
        let preview_out = host
            .dispatch(CashuWorkerRequest::PreviewToken {
                token_str: v4_token.to_string(),
                our_pubkeys_hex: Vec::new(),
                signing_keys_hex: Vec::new(),
            })
            .await;
        match preview_out {
            CashuWorkerOutcome::Ok {
                response: CashuWorkerResponse::TokenPreview { preview },
            } => {
                assert!(preview.is_new_mint);
                assert_eq!(preview.value, 21);
                assert_eq!(preview.unit, "usd");
                assert_eq!(preview.memo.as_deref(), Some("hello unknown"));
                assert_eq!(preview.proof_count, 1);
                assert_eq!(preview.redeem_fee, None);
            }
            other => panic!("expected offline TokenPreview for unknown mint, got {other:?}"),
        }

        // Known mint with an unadded unit (usd when only sat is loaded) must also preview cleanly.
        let known_unadded_unit = Token::new(
            "https://unreachable-mint-a.invalid".parse().unwrap(),
            vec![proof],
            None,
            CurrencyUnit::Usd,
        );
        let preview_unit = host
            .dispatch(CashuWorkerRequest::PreviewToken {
                token_str: known_unadded_unit.to_string(),
                our_pubkeys_hex: Vec::new(),
                signing_keys_hex: Vec::new(),
            })
            .await;
        match preview_unit {
            CashuWorkerOutcome::Ok {
                response: CashuWorkerResponse::TokenPreview { preview },
            } => {
                assert!(!preview.is_new_mint);
                assert_eq!(preview.value, 21);
                assert_eq!(preview.unit, "usd");
            }
            other => panic!("expected offline TokenPreview for unadded unit, got {other:?}"),
        }

        // P1-29: Switching seed_tag (v1 -> v2) or account must NOT reuse previous localstore.
        let init_a_v2 = host
            .dispatch(CashuWorkerRequest::Init {
                seed_hex: seed_hex.clone(),
                account_pubkey_hex: Some(pk_a.clone()),
                seed_tag: Some("1234abcd".into()),
                initial_mints: Vec::new(),
                proxy_url: None,
                data_dir: Some(dir_str.clone()),
                legacy_claimed_on_host: false,
                legacy_per_account_claimed_on_host: false,
            })
            .await;
        assert!(matches!(init_a_v2, CashuWorkerOutcome::Ok { .. }));
        assert_eq!(host.owner_pubkey(), Some(pk_a.as_str()));
        assert!(
            dir.join(format!("wallet_{}_1234abcd.redb", &pk_a[..16])).exists(),
            "v2 seed_tag must open its own redb file instead of reusing v1"
        );

        let init_b = host
            .dispatch(CashuWorkerRequest::Init {
                seed_hex,
                account_pubkey_hex: Some(pk_b.clone()),
                seed_tag: Some("abcd5678".into()),
                initial_mints: Vec::new(),
                proxy_url: None,
                data_dir: Some(dir_str.clone()),
                legacy_claimed_on_host: false,
                legacy_per_account_claimed_on_host: false,
            })
            .await;
        assert!(matches!(init_b, CashuWorkerOutcome::Ok { .. }));
        assert_eq!(host.owner_pubkey(), Some(pk_b.as_str()));
        assert!(
            dir.join(format!("wallet_{}_abcd5678.redb", &pk_b[..16])).exists(),
            "account B must open its own redb file instead of reusing account A"
        );

        host.close_sync();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "native")]
    #[tokio::test]
    async fn receive_token_enforces_verify_dleq_when_requested() {
        let dir = std::env::temp_dir().join(format!(
            "nostrblue-host-p3-24-dleq-{}",
            uuid::Uuid::new_v4()
        ));
        let dir_str = dir.to_string_lossy().into_owned();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let closed_port = listener.local_addr().unwrap().port();
        drop(listener);
        let mint_url_str = format!("http://127.0.0.1:{closed_port}");
        let mint_url: MintUrl = mint_url_str.parse().unwrap();

        let mut host = CashuEngineHost::new();
        let init = host
            .dispatch(CashuWorkerRequest::Init {
                seed_hex: "22".repeat(64),
                account_pubkey_hex: Some("cc".repeat(32)),
                seed_tag: Some("dleq0001".into()),
                initial_mints: Vec::new(),
                proxy_url: None,
                data_dir: Some(dir_str),
                legacy_claimed_on_host: false,
                legacy_per_account_claimed_on_host: false,
            })
            .await;
        assert!(matches!(init, CashuWorkerOutcome::Ok { .. }), "{init:?}");

        // Seed a valid keyset + keys into the localstore so `verify_token_dleq` runs offline.
        let mint_sk = CdkSecretKey::generate();
        let mut key_map = std::collections::BTreeMap::new();
        key_map.insert(Amount::from(1), mint_sk.public_key());
        let keys = cdk::nuts::Keys::new(key_map);
        let ks_id = Id::v1_from_keys(&keys);
        let keyset = cdk::nuts::KeySet {
            id: ks_id,
            unit: CurrencyUnit::Sat,
            active: Some(true),
            keys,
            input_fee_ppk: 0,
            final_expiry: None,
        };
        let ks_info = KeySetInfo {
            id: ks_id,
            unit: CurrencyUnit::Sat,
            active: true,
            input_fee_ppk: 0,
            final_expiry: None,
        };
        let db = host.require_localstore().expect("localstore").erased();
        db.add_mint(mint_url.clone(), Some(MintInfo::default()))
            .await
            .expect("add mint");
        db.add_mint_keysets(mint_url.clone(), vec![ks_info])
            .await
            .expect("add keysets");
        db.add_keys(keyset).await.expect("add keys");

        // 1. Token missing DLEQ MUST fail DLEQ verification when `verify_dleq: true`.
        let proof_no_dleq = Proof::new(
            Amount::from(1),
            ks_id,
            Secret::generate(),
            CdkSecretKey::generate().public_key(),
        );
        let token_no_dleq = Token::new(
            mint_url.clone(),
            vec![proof_no_dleq],
            None,
            CurrencyUnit::Sat,
        );
        let out_missing = host
            .dispatch(CashuWorkerRequest::ReceiveToken {
                token_str: token_no_dleq.to_string(),
                signing_keys_hex: Vec::new(),
                preimages: Vec::new(),
                verify_dleq: true,
            })
            .await;
        match out_missing {
            CashuWorkerOutcome::Err { error } => {
                assert!(
                    error.message.contains("Token DLEQ verification failed"),
                    "expected DLEQ verification error, got: {}",
                    error.message
                );
            }
            other => panic!("expected Err for missing DLEQ with verify_dleq=true, got {other:?}"),
        }

        // 2. Token with a forged/invalid DLEQ MUST also fail when `verify_dleq: true`.
        let mut proof_bad_dleq = Proof::new(
            Amount::from(1),
            ks_id,
            Secret::generate(),
            CdkSecretKey::generate().public_key(),
        );
        proof_bad_dleq.dleq = Some(ProofDleq {
            e: CdkSecretKey::generate(),
            s: CdkSecretKey::generate(),
            r: CdkSecretKey::generate(),
        });
        let token_bad_dleq = Token::new(
            mint_url,
            vec![proof_bad_dleq],
            None,
            CurrencyUnit::Sat,
        );
        let out_bad = host
            .dispatch(CashuWorkerRequest::ReceiveToken {
                token_str: token_bad_dleq.to_string(),
                signing_keys_hex: Vec::new(),
                preimages: Vec::new(),
                verify_dleq: true,
            })
            .await;
        match out_bad {
            CashuWorkerOutcome::Err { error } => {
                assert!(
                    error.message.contains("Token DLEQ verification failed"),
                    "expected DLEQ verification error for forged DLEQ, got: {}",
                    error.message
                );
            }
            other => panic!("expected Err for forged DLEQ with verify_dleq=true, got {other:?}"),
        }

        // 3. With `verify_dleq: false`, the missing-DLEQ token bypasses DLEQ check and proceeds
        //    to mint redemption (failing on the closed localhost port instead of DLEQ).
        let out_skip = host
            .dispatch(CashuWorkerRequest::ReceiveToken {
                token_str: token_no_dleq.to_string(),
                signing_keys_hex: Vec::new(),
                preimages: Vec::new(),
                verify_dleq: false,
            })
            .await;
        match out_skip {
            CashuWorkerOutcome::Err { error } => {
                assert!(
                    !error.message.contains("Token DLEQ verification failed"),
                    "verify_dleq=false must not fail with DLEQ error, got: {}",
                    error.message
                );
            }
            other => panic!("expected mint network Err on closed port, got {other:?}"),
        }

        host.close_sync();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
