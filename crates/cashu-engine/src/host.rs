//! Stateful CDK 0.18.9 wallet engine host and typed RPC dispatcher.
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
    nut12, BlindSignature, BlindedMessage, CheckStateRequest, Conditions, CurrencyUnit, Id,
    KeySetInfo, MeltOptions, MeltQuoteState, MintInfo, MintQuoteState, P2PKWitness, PaymentMethod,
    PreMintSecrets, Proof, ProofDleq, ProofState, PublicKey as CdkPublicKey,
    SecretKey as CdkSecretKey, SigFlag, SpendingConditions, State, SwapRequest, Token, Witness,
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
    KeysetLoadPolicy, OperationData, ReceiveOperationData, ReceiveSagaState, SendSagaState,
    Transaction, TransactionDirection, TransactionStatus, Wallet as CdkWalletTrait, WalletSaga,
    WalletSagaState,
};
use nostrblue_protocol::cashu_types::{
    canonicalize_escrow_mint_url, cashu_unit_sort_key, is_auth_unit, normalize_cashu_unit,
    strip_cashu_uri_prefix, CashuDleqData,
    CashuEngineError, CashuErrorKind, CashuFinalizeMeltsDto, CashuHealthStoreSnapshotDto,
    CashuKeysetInfoDto, CashuMeltFeePreviewDto, CashuMeltOutcomeDto, CashuMeltQuoteDto,
    CashuMeltQuoteState, CashuMintInfoDto, CashuMintQuoteDto, CashuMintQuoteState,
    CashuMintRestoreDto, CashuMintedQuotesDto, CashuMppLegInput, CashuMppLegResult,
    CashuNativePendingTxDto, CashuNonSpentPartitionDto, CashuOnchainFeeOptionDto, CashuP2pkLockDto,
    CashuPendingSendSagaDto, CashuProofDto, CashuProofInfoDto, CashuProofState,
    CashuProofStateEntry, CashuReceiveResultDto, CashuSagaRecoveryDto, CashuSendResultDto,
    CashuSpendingConditionsSpec, CashuTokenPreviewDto, CashuWorkerOutcome, CashuWorkerRequest,
    CashuWorkerResponse,
};
use zeroize::{Zeroize, Zeroizing};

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
    seed: Option<Zeroizing<[u8; 64]>>,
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
        self.seed = None;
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
            CashuWorkerRequest::AddMint { mint_url, units } => {
                self.handle_add_mint(&mint_url, &units).await?;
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
            CashuWorkerRequest::GetBalancesByUnit => {
                let repo = self.require_repo()?;
                let balances = repo
                    .get_balances()
                    .await
                    .map_err(|e| cdk_err_to_engine("Failed to get balances by unit", e))?;
                let mut grouped: HashMap<(String, String), u64> = HashMap::new();
                for (k, amt) in balances {
                    if k.unit == CurrencyUnit::Auth {
                        continue;
                    }
                    let mint_norm = normalize_mint_url(&k.mint_url.to_string());
                    let unit_norm = normalize_cashu_unit(&k.unit.to_string());
                    if is_auth_unit(&unit_norm) {
                        continue;
                    }
                    let entry = grouped.entry((mint_norm, unit_norm)).or_insert(0);
                    *entry = entry.saturating_add(u64::from(amt));
                }
                let mut out: Vec<(String, String, u64)> = grouped
                    .into_iter()
                    .map(|((m, u), a)| (m, u, a))
                    .collect();
                out.sort_by(|a, b| {
                    a.0.cmp(&b.0)
                        .then_with(|| cashu_unit_sort_key(&a.1).cmp(&cashu_unit_sort_key(&b.1)))
                });
                Ok(CashuWorkerResponse::UnitBalances { balances: out })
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
                unit,
                amount,
                proofs,
                include_fee,
            } => {
                self.handle_estimate_send_fee(&mint_url, &unit, amount, &proofs, include_fee)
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
                expected_sats,
            } => {
                self.handle_sweep_escrow_token(
                    &token_str,
                    &external_sigs,
                    &trade_secret_hex,
                    mint_url_hint.as_deref(),
                    &signing_keys_hex,
                    expected_sats,
                )
                .await
            }
            CashuWorkerRequest::CreateMintQuote {
                mint_url,
                unit,
                amount,
                description,
            } => {
                let norm_unit = normalize_cashu_unit(&unit);
                if is_auth_unit(&norm_unit) {
                    return Err(CashuEngineError::generic(
                        "Cannot create monetary mint quote for auth unit",
                    ));
                }
                let wallet = self.get_or_create_wallet(&mint_url, &norm_unit).await?;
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
                unit,
            } => {
                self.handle_check_mint_quote_status(
                    &mint_url,
                    &quote_id,
                    key_search_method.as_deref(),
                    unit.as_deref(),
                )
                .await
            }
            CashuWorkerRequest::MintFromQuote {
                mint_url,
                quote_id,
                unit,
            } => {
                let resolved_unit = self
                    .resolve_mint_quote_unit(&quote_id, unit.as_deref())
                    .await;
                let wallet = self.get_or_create_wallet(&mint_url, &resolved_unit).await?;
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
                unit,
                invoice,
                is_bolt12,
                amountless_msat,
                mpp_amount_msat,
            } => {
                let norm_unit = normalize_cashu_unit(&unit);
                if is_auth_unit(&norm_unit) {
                    return Err(CashuEngineError::generic(
                        "Cannot create monetary melt quote for auth unit",
                    ));
                }
                let wallet = self.get_or_create_wallet(&mint_url, &norm_unit).await?;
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
            CashuWorkerRequest::CheckMeltQuoteStatus {
                mint_url,
                quote_id,
                unit,
            } => {
                let resolved_unit = self
                    .resolve_melt_quote_unit(&quote_id, unit.as_deref())
                    .await;
                let wallet = self.get_or_create_wallet(&mint_url, &resolved_unit).await?;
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
                unit,
            } => {
                self.handle_execute_melt(&mint_url, &quote_id, &proofs, unit.as_deref())
                    .await
            }
            CashuWorkerRequest::ExecuteMppMelt { legs } => self.handle_execute_mpp_melt(legs).await,
            CashuWorkerRequest::CreateOnchainDepositQuote {
                mint_url,
                unit,
                amount,
            } => {
                let norm_unit = normalize_cashu_unit(&unit);
                if is_auth_unit(&norm_unit) {
                    return Err(CashuEngineError::generic(
                        "Cannot create on-chain deposit quote for auth unit",
                    ));
                }
                let wallet = self.get_or_create_wallet(&mint_url, &norm_unit).await?;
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
            CashuWorkerRequest::CheckOnchainDeposit {
                mint_url,
                quote_id,
                unit,
            } => {
                let resolved_unit = self
                    .resolve_mint_quote_unit(&quote_id, unit.as_deref())
                    .await;
                let wallet = self.get_or_create_wallet(&mint_url, &resolved_unit).await?;
                let quote = wallet
                    .check_mint_quote_status(&quote_id)
                    .await
                    .map_err(|e| cdk_err_to_engine("Failed to check on-chain deposit", e))?;
                Ok(CashuWorkerResponse::MintQuote {
                    quote: mint_quote_to_dto(&quote, &mint_url),
                })
            }
            CashuWorkerRequest::MintOnchainDeposit {
                mint_url,
                quote_id,
                unit,
            } => {
                let resolved_unit = self
                    .resolve_mint_quote_unit(&quote_id, unit.as_deref())
                    .await;
                let wallet = self.get_or_create_wallet(&mint_url, &resolved_unit).await?;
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
                unit,
                address,
                amount_sats,
            } => {
                let norm_unit = normalize_cashu_unit(&unit);
                if is_auth_unit(&norm_unit) {
                    return Err(CashuEngineError::generic(
                        "Cannot fetch on-chain melt options for auth unit",
                    ));
                }
                let wallet = self.get_or_create_wallet(&mint_url, &norm_unit).await?;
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
                unit,
                address,
                amount_sats,
                fee_option,
            } => {
                self.handle_select_onchain_melt_quote(
                    &mint_url,
                    &unit,
                    &address,
                    amount_sats,
                    &fee_option,
                )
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
                let mut total_sats = 0u64;
                let mut by_unit_map: HashMap<String, u64> = HashMap::new();
                for wallet in wallets {
                    if wallet.unit == CurrencyUnit::Auth {
                        continue;
                    }
                    let still_pending = wallet
                        .check_all_pending_proofs()
                        .await
                        .map_err(|e| cdk_err_to_engine("Failed to check pending proofs", e))?;
                    let amt = u64::from(still_pending);
                    let unit_norm = normalize_cashu_unit(&wallet.unit.to_string());
                    if unit_norm == "sat" {
                        total_sats = total_sats.saturating_add(amt);
                    }
                    if amt > 0 {
                        let entry = by_unit_map.entry(unit_norm).or_insert(0);
                        *entry = entry.saturating_add(amt);
                    }
                }
                let mut by_unit: Vec<(String, u64)> = by_unit_map.into_iter().collect();
                by_unit.sort_by_key(|(u, _)| cashu_unit_sort_key(u));
                Ok(CashuWorkerResponse::PendingProofsChecked {
                    total_sats,
                    by_unit,
                })
            }
            CashuWorkerRequest::RecoverIncompleteSagas { mint_urls } => {
                self.handle_recover_incomplete_sagas(&mint_urls).await
            }
            CashuWorkerRequest::ReleaseOrphanedMintQuoteReservations { mint_url } => {
                self.release_orphaned_mint_quote_reservations(mint_url.as_deref())
                    .await;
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
                let mut change_by_unit: Vec<(String, Vec<CashuProofDto>)> = Vec::new();
                for wallet in wallets {
                    if wallet.unit == CurrencyUnit::Auth {
                        continue;
                    }
                    let finalized = wallet
                        .finalize_pending_melts()
                        .await
                        .map_err(|e| cdk_err_to_engine("Failed to finalize pending melts", e))?;
                    quotes_finalized += finalized.len();
                    if let Ok(unspent) = wallet.get_unspent_proofs().await {
                        let dtos: Vec<CashuProofDto> =
                            unspent.iter().map(cdk_proof_to_dto).collect();
                        if !dtos.is_empty() {
                            let unit_norm = normalize_cashu_unit(&wallet.unit.to_string());
                            if unit_norm == "sat" {
                                change_proofs.extend(dtos.iter().cloned());
                            }
                            change_by_unit.push((unit_norm, dtos));
                        }
                    }
                }
                Ok(CashuWorkerResponse::FinalizeMelts {
                    result: CashuFinalizeMeltsDto {
                        quotes_finalized,
                        change_proofs,
                        change_by_unit,
                    },
                })
            }
            CashuWorkerRequest::RestoreWalletProofs { mint_url } => {
                self.handle_restore_wallet_proofs(&mint_url).await
            }
            CashuWorkerRequest::GetUnspentProofs { mint_url, unit } => {
                let norm_unit = unit
                    .as_deref()
                    .map(normalize_cashu_unit)
                    .unwrap_or_else(|| "sat".to_string());
                let wallet = self.get_wallet(&mint_url, &norm_unit).await?;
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
                    if w.unit == CurrencyUnit::Auth {
                        continue;
                    }
                    let mint_norm = normalize_mint_url(&w.mint_url.to_string());
                    let unit = normalize_cashu_unit(&w.unit.to_string());
                    if is_auth_unit(&unit) {
                        continue;
                    }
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

        // Always drop the previous repository and seed before rebuilding so a failed
        // re-init can never leave stale state behind.
        self.repo = None;
        self.seed = None;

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
        let retained_seed = Zeroizing::new(seed);
        let mut builder = WalletRepositoryBuilder::new()
            .localstore(localstore.erased())
            .seed(seed);
        seed.zeroize();

        #[cfg(target_arch = "wasm32")]
        {
            builder = builder.with_rate_limiting_disabled();
        }

        #[cfg(not(target_arch = "wasm32"))]
        let parsed_proxy = match proxy_url.as_deref() {
            Some(proxy_spec) => parse_native_proxy_url(proxy_spec)?,
            None => None,
        };

        #[cfg(not(target_arch = "wasm32"))]
        if let Some(ref parsed) = parsed_proxy
            && !parsed.onion_only
        {
            log::info!("Configuring Cashu WalletRepository with full native proxy");
            builder = builder.proxy_url(parsed.url.clone());
        } else if parsed_proxy.as_ref().is_some_and(|p| p.onion_only) {
            log::info!("Configuring Cashu WalletRepository with .onion-only native proxy");
        }

        let repo = builder
            .build()
            .await
            .map_err(|e| cdk_err_to_engine("Failed to create WalletRepository", e))?;

        // On WASM, re-bind every pre-loaded wallet to plain `HttpClient` /
        // `AuthHttpClient` so `cdk-common`'s `TokenBucket::ensure_started()`
        // never invokes `tokio::task::spawn_local` outside a LocalSet.
        // On native with any proxy configured (full or `.onion`-only), re-bind
        // every pre-loaded wallet to `ProxyHttpOnlyConnector` + proxied
        // `AuthHttpClient` so NUT-17 subscriptions poll over proxied HTTP
        // instead of dialing unproxied clearnet WebSockets (`tokio_tungstenite`),
        // and `.onion`-only routing honors the host matcher.
        #[cfg(target_arch = "wasm32")]
        for existing in repo.get_wallets().await {
            let cfg = wallet_config_for_mint(&existing.mint_url, proxy_url.as_deref())?;
            repo.set_mint_config(existing.mint_url.clone(), existing.unit.clone(), cfg)
                .await
                .map_err(|e| {
                    cdk_err_to_engine(
                        &format!("Failed to configure WASM HTTP connector for {}", existing.mint_url),
                        e,
                    )
                })?;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if parsed_proxy.is_some() {
            for existing in repo.get_wallets().await {
                let cfg = wallet_config_for_mint(&existing.mint_url, proxy_url.as_deref())?;
                repo.set_mint_config(existing.mint_url.clone(), existing.unit.clone(), cfg)
                    .await
                    .map_err(|e| {
                        cdk_err_to_engine(
                            &format!(
                                "Failed to configure proxied HTTP connector for {}",
                                existing.mint_url
                            ),
                            e,
                        )
                    })?;
            }
        }

        let repo_arc = Arc::new(repo);
        self.repo = Some(repo_arc);
        self.proxy_url = proxy_url;
        self.seed = Some(retained_seed);

        // Supplement WalletRepository hydration strictly from localstore (zero network I/O):
        // discovers receive-only, deprecated, or non-sat units held in proofs, quotes, sagas,
        // or cached mint metadata/keysets so multi-unit balances and recovery are immediately
        // available on cold boot without blocking on unreachable mints.
        let mut discovered_units: HashMap<String, HashSet<CurrencyUnit>> = HashMap::new();
        {
            let db = self.require_localstore()?.erased();
            let record = |map: &mut HashMap<String, HashSet<CurrencyUnit>>,
                          mint: &str,
                          unit: CurrencyUnit| {
                if unit == CurrencyUnit::Auth || is_auth_unit(&unit.to_string()) {
                    return;
                }
                map.entry(normalize_mint_url(mint))
                    .or_default()
                    .insert(unit);
            };
            if let Ok(proofs) = db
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
            {
                for info in proofs {
                    record(&mut discovered_units, &info.mint_url.to_string(), info.unit);
                }
            }
            if let Ok(quotes) = db.get_mint_quotes().await {
                for q in quotes {
                    record(&mut discovered_units, &q.mint_url.to_string(), q.unit);
                }
            }
            if let Ok(quotes) = db.get_melt_quotes().await {
                for q in quotes {
                    if let Some(m) = q.mint_url {
                        record(&mut discovered_units, &m.to_string(), q.unit);
                    }
                }
            }
            if let Ok(sagas) = db.get_incomplete_sagas().await {
                for s in sagas {
                    record(&mut discovered_units, &s.mint_url.to_string(), s.unit);
                }
            }
            for mint_url in &initial_mints {
                let norm = normalize_mint_url(mint_url);
                discovered_units.entry(norm.clone()).or_default();
                if let Ok(parsed) = parse_mint_url(&norm) {
                    if let Ok(Some(info)) = db.get_mint(parsed.clone()).await {
                        for u in info.supported_units() {
                            record(&mut discovered_units, &norm, u.clone());
                        }
                    }
                    if let Ok(Some(keysets)) = db.get_mint_keysets(parsed).await {
                        for ks in keysets {
                            record(&mut discovered_units, &norm, ks.unit);
                        }
                    }
                }
            }
        }

        let repo = self.require_repo()?;
        for (norm, mut units) in discovered_units {
            let Ok(parsed) = parse_mint_url(&norm) else {
                continue;
            };
            if units.is_empty() && !repo.has_mint(&parsed).await {
                units.insert(CurrencyUnit::Sat);
            }
            for unit in units {
                if repo.get_wallet(&parsed, &unit).await.is_ok() {
                    continue;
                }
                let cfg = wallet_config_for_mint(&parsed, self.proxy_url.as_deref())?;
                if let Err(e) = repo
                    .get_or_create_wallet(parsed.clone(), unit.clone(), Some(cfg))
                    .await
                {
                    log::warn!("Failed to register wallet ({norm}, {unit}) during init: {e}");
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

    async fn fetch_mint_info_respecting_proxy(
        &self,
        parsed: &MintUrl,
        proxy_override: Option<&str>,
    ) -> Result<MintInfo, CashuEngineError> {
        let proxy = proxy_override.or(self.proxy_url.as_deref());
        let bypass_repo = should_bypass_repo_fetch_mint_info(
            proxy_override,
            self.proxy_url.as_deref(),
            &parsed.to_string(),
        );
        if !bypass_repo
            && let Some(repo) = &self.repo
        {
            return repo
                .fetch_mint_info(parsed)
                .await
                .map_err(|e| cdk_err_to_engine("Failed to fetch mint info", e));
        }
        let client = read_only_mint_http_client(parsed, proxy)?;
        client
            .get_mint_info()
            .await
            .map_err(|e| cdk_err_to_engine("Failed to fetch mint info", e))
    }

    async fn handle_fetch_mint_info(
        &self,
        mint_url: &str,
        read_only: bool,
        proxy_override: Option<&str>,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let norm = normalize_mint_url(mint_url);
        let parsed = parse_mint_url(&norm)?;
        let info_opt: Option<MintInfo> = if !read_only
            && proxy_override.is_none()
            && let Ok(wallet) = self.get_any_existing_wallet_for_mint(&norm).await
        {
            wallet
                .fetch_mint_info()
                .await
                .map_err(|e| cdk_err_to_engine("Failed to fetch mint info", e))?
        } else {
            Some(
                self.fetch_mint_info_respecting_proxy(&parsed, proxy_override)
                    .await?,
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
            && let Ok(wallet) = self.get_any_existing_wallet_for_mint(&norm).await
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
        known_keyset_to_mint: HashMap<String, String>,
        proxy_override: Option<&str>,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let norm_new = normalize_mint_url(new_mint_url);
        let mut known_entries: Vec<(String, String)> = known_keyset_to_mint.into_iter().collect();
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
                    known_entries.push((ks.id.to_string(), mint_url.clone()));
                }
            }
        }
        if known_entries.is_empty() {
            return Ok(CashuWorkerResponse::KeysetCollisions {
                collisions: Vec::new(),
            });
        }
        let parsed = parse_mint_url(&norm_new)?;
        let proxy = proxy_override.or(self.proxy_url.as_deref());
        let new_ids: Vec<String> = if let Some(repo) = &self.repo
            && repo.has_mint(&parsed).await
            && let Ok(wallet) = self.get_any_existing_wallet_for_mint(&norm_new).await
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
        let collisions = find_keyset_collisions(&norm_new, &known_entries, &new_ids);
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
        unit: &str,
        amount: u64,
        proofs: &[CashuProofDto],
        include_fee: bool,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        if proofs.is_empty() {
            return Err(CashuEngineError::generic("No tokens found for this mint"));
        }
        let all_proofs = dtos_to_cdk_proofs(proofs)?;
        let explicit_unit = (!unit.trim().is_empty()).then(|| normalize_cashu_unit(unit));
        let display_unit = explicit_unit.as_deref().unwrap_or("sat");
        let total_available: u64 = all_proofs
            .iter()
            .map(|p| u64::from(p.amount))
            .try_fold(0u64, |acc, amt| acc.checked_add(amt))
            .ok_or_else(|| CashuEngineError::generic("Balance overflow"))?;
        if total_available < amount {
            return Err(CashuEngineError::new(
                CashuErrorKind::InsufficientFunds,
                format!("Insufficient funds. Available: {total_available} {display_unit}"),
            ));
        }
        if amount == 0 {
            return Ok(CashuWorkerResponse::U64 { value: 0 });
        }
        let wallet = {
            let mut inferred_unit: Option<String> = None;
            if let (Ok(db), Ok(parsed_url), Some(first_proof)) = (
                self.require_localstore().map(|ls| ls.erased()),
                MintUrl::from_str(&normalize_mint_url(mint_url)),
                all_proofs.first(),
            ) && let Ok(Some(keysets)) = db.get_mint_keysets(parsed_url).await
                && let Some(ks) = keysets.iter().find(|k| k.id == first_proof.keyset_id)
            {
                inferred_unit = Some(normalize_cashu_unit(&ks.unit.to_string()));
            }
            match inferred_unit.or(explicit_unit) {
                Some(u) if !is_auth_unit(&u) => self.get_or_create_wallet(mint_url, &u).await?,
                _ => self.get_any_wallet_for_mint_or_sat(mint_url).await?,
            }
        };
        let now = crate::now_secs();
        let keysets = wallet
            .keysets(KeysetLoadPolicy::CacheThenNetwork)
            .await
            .map_err(|e| cdk_err_to_engine("Failed to load mint keysets", e))?;
        let unexpired_active: Vec<_> = keysets
            .iter()
            .filter(|k| {
                k.active == Some(true)
                    && !k.final_expiry.is_some_and(|exp| exp > 0 && exp <= now)
            })
            .collect();
        let active_keyset_ids: Vec<Id> = unexpired_active.iter().map(|k| k.id).collect();
        let fees_and_amounts = wallet
            .get_keyset_fees_and_amounts()
            .await
            .map_err(|e| cdk_err_to_engine("Failed to load keyset fees", e))?;
        let active_id = unexpired_active
            .iter()
            .min_by_key(|k| k.input_fee_ppk)
            .map(|k| k.id)
            .ok_or_else(|| CashuEngineError::generic("Mint has no active unexpired keysets"))?;
        let active_fee_and_amounts = fees_and_amounts
            .get(&active_id)
            .ok_or_else(|| CashuEngineError::generic("Missing fee schedule for active keyset"))?;

        let send_fee = if include_fee {
            let send_split = Amount::from(amount)
                .split_with_fee(active_fee_and_amounts)
                .map_err(|e| {
                    CashuEngineError::generic(format!("Failed to estimate send split: {e}"))
                })?;
            wallet
                .get_keyset_count_fee(&active_id, send_split.len() as u64)
                .await
                .map_err(|e| cdk_err_to_engine("Failed to estimate send fee", e))?
        } else {
            Amount::ZERO
        };
        let target_with_send_fee = Amount::from(amount)
            .checked_add(send_fee)
            .ok_or_else(|| CashuEngineError::generic("Send amount + fee overflow"))?;

        let selected = Wallet::select_proofs(
            target_with_send_fee,
            all_proofs,
            &active_keyset_ids,
            &fees_and_amounts,
            include_fee,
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
            if include_fee {
                u64::from(selected_input_fee)
            } else {
                0
            }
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
        let unit_norm = normalize_cashu_unit(unit);
        if is_auth_unit(&unit_norm) {
            return Err(CashuEngineError::generic(
                "Cannot send monetary tokens for auth unit",
            ));
        }
        if !proofs.is_empty() {
            self.inject_proofs_inner(&norm_mint, &unit_norm, proofs, true)
                .await?;
        }
        let wallet = self.get_or_create_wallet(&norm_mint, &unit_norm).await?;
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
        let swap_fee_sats = u64::from(prepared.swap_fee());
        let send_fee_sats = u64::from(prepared.send_fee());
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
        let mut partition = self.non_spent_partition(&norm_mint, &unit_norm).await?;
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
                swap_fee_sats,
                send_fee_sats,
                non_spent: partition,
                unit: unit_norm,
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
        let saga_unit = normalize_cashu_unit(&saga.unit.to_string());
        let wallet = self.get_or_create_wallet(mint_url, &saga_unit).await?;
        let reclaimed = wallet
            .revoke_send(op_id)
            .await
            .map_err(|e| cdk_err_to_engine("Failed to reclaim unclaimed send", e))?;
        Ok(CashuWorkerResponse::RevokedSend {
            reclaimed_amount: u64::from(reclaimed),
            unit: saga_unit,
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
        let unit_norm = normalize_cashu_unit(unit);
        if is_auth_unit(&unit_norm) {
            return Err(CashuEngineError::generic(
                "Cannot send monetary tokens for auth unit",
            ));
        }
        if !proofs.is_empty() {
            self.inject_proofs_inner(&norm_mint, &unit_norm, proofs, true)
                .await?;
        }
        let wallet = self.get_or_create_wallet(&norm_mint, &unit_norm).await?;
        let cdk_proofs = if proofs.is_empty() {
            let part = self.non_spent_partition(&norm_mint, &unit_norm).await?;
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
        let partition = self.non_spent_partition(&norm_mint, &unit_norm).await?;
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
        expected_sats: Option<u64>,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let raw_hint = mint_url_hint
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CashuEngineError::generic(
                    "Authorized trade Cashu mint URL is required to sweep an escrow token.",
                )
            })?;
        let expected_mint = canonicalize_escrow_mint_url(raw_hint)
            .map_err(CashuEngineError::generic)?;

        let token = Token::from_str(token_str.trim())
            .map_err(|e| CashuEngineError::generic(format!("Invalid Cashu token: {e}")))?;

        // Fail closed offline BEFORE touching any network/wallet state:
        // 1. Token must explicitly declare unit `sat` (never absent / `msat` / `usd`).
        if token.unit() != Some(CurrencyUnit::Sat) {
            return Err(CashuEngineError::generic(format!(
                "Cashu escrow token must explicitly use unit 'sat' (got {:?}).",
                token.unit()
            )));
        }
        // 2. Token mint URL must exist, pass canonical URL validation, and match the trade's authorized mint.
        let token_mint_raw = token.mint_url().map_err(|e| {
            CashuEngineError::generic(format!(
                "Could not determine Cashu mint URL from escrow token: {e}"
            ))
        })?;
        let token_mint = canonicalize_escrow_mint_url(&token_mint_raw.to_string())
            .map_err(CashuEngineError::generic)?;
        if token_mint != expected_mint {
            return Err(CashuEngineError::generic(format!(
                "Cashu escrow token mint '{token_mint}' does not match trade mint '{expected_mint}'."
            )));
        }
        // 3. Reject empty tokens and duplicate proof secrets before trusting token value.
        let token_secrets = token.token_secrets();
        if token_secrets.is_empty() {
            return Err(CashuEngineError::generic(
                "Cashu token contains no proofs.",
            ));
        }
        let mut seen_secrets: HashSet<&Secret> = HashSet::with_capacity(token_secrets.len());
        for sec in &token_secrets {
            if !seen_secrets.insert(*sec) {
                return Err(CashuEngineError::generic(
                    "Cashu escrow token contains duplicate proof secrets.",
                ));
            }
        }
        // 4. Enforce exact expected trade satoshi amount when provided.
        let total_sats = u64::from(
            token
                .value()
                .map_err(|e| CashuEngineError::generic(format!("Invalid Cashu token value: {e}")))?,
        );
        if let Some(expected) = expected_sats
            && expected > 0
            && total_sats != expected
        {
            return Err(CashuEngineError::generic(format!(
                "Cashu escrow token amount ({total_sats} sats) does not match expected order amount ({expected} sats)."
            )));
        }

        let unit = "sat";
        let norm_mint = normalize_mint_url(&expected_mint);
        let wallet = self.get_or_create_wallet(&norm_mint, unit).await?;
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
            unit,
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
    /// Executes a `ReceiveSaga`-compatible 2-step WAL (`ProofsPending` ->
    /// `SwapRequested`) directly against `wallet.mint_connector().post_swap`:
    /// - Rejects incoming proofs already present in localstore in `Spent`,
    ///   `Unspent`, `Reserved`, or `Pending` states (allowing only absent or
    ///   explicit sender self-reclaim from `PendingSpent`).
    /// - Pre-signs and locally verifies inputs, stripping `p2pk_e` (NUT-28
    ///   privacy) and `dleq` before staging as `State::Pending`.
    /// - Derives deterministic NUT-13 outputs via `PreMintSecrets::from_seed`
    ///   preserving exact positional order for `ReceiveSaga` replay recovery.
    /// - Never stages foreign proofs as `State::Unspent`: on ambiguous failure
    ///   `recover_incomplete_sagas()` either recovers outputs or removes the
    ///   pending inputs via `RemovePendingProofs`.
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
        let seed = self
            .seed
            .as_deref()
            .ok_or_else(|| CashuEngineError::generic("Cashu engine seed not initialized"))?;

        let input_ys: Vec<CdkPublicKey> = proofs
            .iter()
            .map(|p| p.y())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| CashuEngineError::generic(format!("Invalid proof Y point: {e}")))?;
        if input_ys.iter().collect::<HashSet<_>>().len() != input_ys.len() {
            return Err(CashuEngineError::generic("Duplicate proofs in token"));
        }

        // Step 1: Fail closed if any incoming Y already exists in localstore in
        // a non-reclaimable state (only absent or sender self-reclaim from
        // `PendingSpent` is permitted).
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
        for info in &existing_infos {
            match info.state {
                State::Spent => {
                    return Err(CashuEngineError::new(
                        CashuErrorKind::TokenAlreadySpent,
                        "Token already spent",
                    ));
                }
                State::Unspent => {
                    return Err(CashuEngineError::generic(
                        "Token proofs are already unspent in this wallet",
                    ));
                }
                State::Reserved | State::Pending => {
                    return Err(CashuEngineError::generic(
                        "Token proofs are already involved in an active wallet operation",
                    ));
                }
                State::PendingSpent => {
                    // Explicit sender self-reclaim of an expired outgoing HTLC token;
                    // preserved in `existing_by_y` for definitive-error restoration.
                }
            }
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

        // Step 2: Verify DLEQ if present on any input proof, gather wallet-derived
        // P2PK keys, pre-sign and locally verify inputs, then strip `p2pk_e` and `dleq`.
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

        for proof in &mut proofs {
            proof.p2pk_e = None;
            proof.dleq = None;
        }

        // Step 3: Compute fees, output amount, active keyset, and split count.
        let proofs_amount_u64 = proofs
            .iter()
            .map(|p| u64::from(p.amount))
            .try_fold(0u64, u64::checked_add)
            .ok_or_else(|| CashuEngineError::generic("Input proof amount overflow"))?;
        let proofs_amount = Amount::from(proofs_amount_u64);
        let fee_breakdown = wallet
            .get_proofs_fee(&proofs)
            .await
            .map_err(|e| cdk_err_to_engine("Failed calculating input proof fees", e))?;
        let output_amount = proofs_amount
            .checked_sub(fee_breakdown.total)
            .filter(|amt| *amt > Amount::ZERO)
            .ok_or_else(|| {
                CashuEngineError::new(
                    CashuErrorKind::InsufficientFunds,
                    "HTLC refund amount does not cover mint input fees",
                )
            })?;
        let active_keyset = wallet
            .active_keyset()
            .await
            .map_err(|e| cdk_err_to_engine("Failed loading active keyset", e))?;
        let active_keyset_id = active_keyset.id;
        let active_keys = active_keyset.keys;
        let fee_and_amounts = wallet
            .get_keyset_fees_and_amounts_by_id(active_keyset_id)
            .await
            .map_err(|e| cdk_err_to_engine("Failed loading keyset fee schedule", e))?;
        let split = output_amount
            .split_targeted(&SplitTarget::None, &fee_and_amounts)
            .map_err(|e| {
                CashuEngineError::generic(format!("Failed splitting HTLC refund output: {e}"))
            })?;
        let count = u32::try_from(split.len())
            .map_err(|_| CashuEngineError::generic("HTLC refund output count overflow"))?;
        if count == 0 {
            return Err(CashuEngineError::generic(
                "HTLC refund produced zero outputs",
            ));
        }

        // Step 4: Stage signed inputs as `State::Pending` bound to `operation_id`
        // and persist `WalletSaga` in `ReceiveSagaState::ProofsPending`.
        let operation_id = uuid::Uuid::new_v4();
        let staged_infos: Vec<ProofInfo> = proofs
            .iter()
            .cloned()
            .map(|p| {
                ProofInfo::new_with_operations(
                    p,
                    wallet.mint_url.clone(),
                    State::Pending,
                    wallet.unit.clone(),
                    Some(operation_id),
                    None,
                )
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| {
                CashuEngineError::generic(format!("Failed staging HTLC refund proofs: {e}"))
            })?;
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

        let mut saga = WalletSaga::new(
            operation_id,
            WalletSagaState::Receive(ReceiveSagaState::ProofsPending),
            Amount::ZERO,
            wallet.mint_url.clone(),
            wallet.unit.clone(),
            OperationData::Receive(ReceiveOperationData {
                token: None,
                counter_start: None,
                counter_end: None,
                amount: Some(proofs_amount),
                blinded_messages: None,
            }),
        );
        if let Err(e) = wallet.localstore.add_saga(saga.clone()).await {
            rollback_staged_htlc_refund(wallet, existing_by_y, newly_inserted_ys, None).await;
            return Err(CashuEngineError::new(
                CashuErrorKind::Database,
                format!("Failed persisting HTLC receive saga: {e}"),
            ));
        }

        // Step 5: Atomically reserve NUT-13 counter range.
        let counter_end = match wallet
            .localstore
            .increment_keyset_counter(&active_keyset_id, count)
            .await
        {
            Ok(end) => end,
            Err(e) => {
                rollback_staged_htlc_refund(
                    wallet,
                    existing_by_y,
                    newly_inserted_ys,
                    Some(&operation_id),
                )
                .await;
                return Err(CashuEngineError::new(
                    CashuErrorKind::Database,
                    format!("Failed reserving keyset counter for HTLC refund: {e}"),
                ));
            }
        };
        let Some(counter_start) = counter_end.checked_sub(count) else {
            rollback_staged_htlc_refund(
                wallet,
                existing_by_y,
                newly_inserted_ys,
                Some(&operation_id),
            )
            .await;
            return Err(CashuEngineError::new(
                CashuErrorKind::Database,
                "Keyset counter underflow while reserving HTLC refund outputs",
            ));
        };

        // Step 6: Build deterministic outputs via `PreMintSecrets::from_seed`.
        // CRITICAL: Never reorder `premint.secrets` (keep exact 1:1 positional
        // counter order for CDK `ReceiveSaga` replay recovery via `restore_batch`).
        let premint = match PreMintSecrets::from_seed(
            active_keyset_id,
            counter_start,
            seed,
            output_amount,
            &SplitTarget::None,
            &fee_and_amounts,
        ) {
            Ok(pm) if pm.len() == count as usize => pm,
            Ok(_) => {
                rollback_staged_htlc_refund(
                    wallet,
                    existing_by_y,
                    newly_inserted_ys,
                    Some(&operation_id),
                )
                .await;
                return Err(CashuEngineError::generic(
                    "Derived output count did not match reserved counter range",
                ));
            }
            Err(e) => {
                rollback_staged_htlc_refund(
                    wallet,
                    existing_by_y,
                    newly_inserted_ys,
                    Some(&operation_id),
                )
                .await;
                return Err(CashuEngineError::generic(format!(
                    "Failed deriving deterministic outputs for HTLC refund: {e}"
                )));
            }
        };
        let blinded_messages = premint.blinded_messages();

        // Step 7: Advance saga to `SwapRequested` and persist pending transaction
        // BEFORE submitting `post_swap` (WAL).
        saga.update_state(WalletSagaState::Receive(ReceiveSagaState::SwapRequested));
        if let OperationData::Receive(ref mut data) = saga.data {
            data.counter_start = Some(counter_start);
            data.counter_end = Some(counter_end);
            data.blinded_messages = Some(blinded_messages.clone());
        }
        match wallet.localstore.update_saga(saga).await {
            Ok(true) => {}
            Ok(false) => {
                rollback_staged_htlc_refund(
                    wallet,
                    existing_by_y,
                    newly_inserted_ys,
                    Some(&operation_id),
                )
                .await;
                return Err(CashuEngineError::generic(
                    "Concurrent update while preparing HTLC receive saga",
                ));
            }
            Err(e) => {
                rollback_staged_htlc_refund(
                    wallet,
                    existing_by_y,
                    newly_inserted_ys,
                    Some(&operation_id),
                )
                .await;
                return Err(CashuEngineError::new(
                    CashuErrorKind::Database,
                    format!("Failed updating HTLC receive saga state: {e}"),
                ));
            }
        }

        let pending_tx = Transaction {
            mint_url: wallet.mint_url.clone(),
            direction: TransactionDirection::Incoming,
            amount: output_amount,
            fee: fee_breakdown.total,
            unit: wallet.unit.clone(),
            ys: input_ys.clone(),
            timestamp: crate::now_secs(),
            memo,
            metadata: HashMap::new(),
            quote_id: None,
            payment_request: None,
            payment_proof: None,
            payment_method: None,
            saga_id: Some(operation_id),
            status: TransactionStatus::Pending,
        };
        if let Err(e) = wallet.localstore.add_transaction(pending_tx.clone()).await {
            rollback_staged_htlc_refund(
                wallet,
                existing_by_y,
                newly_inserted_ys,
                Some(&operation_id),
            )
            .await;
            return Err(CashuEngineError::new(
                CashuErrorKind::Database,
                format!("Failed recording pending HTLC receive transaction: {e}"),
            ));
        }

        // Step 8: Submit swap directly to the mint connector.
        let swap_request = SwapRequest::new(proofs, blinded_messages);
        let swap_response = match wallet.mint_connector().post_swap(swap_request).await {
            Ok(resp) => resp,
            Err(err) => {
                if err.is_definitive_failure() {
                    let mut failed_tx = pending_tx;
                    failed_tx.status = TransactionStatus::Failed;
                    let _ = wallet.localstore.add_transaction(failed_tx).await;
                    rollback_staged_htlc_refund(
                        wallet,
                        existing_by_y,
                        newly_inserted_ys,
                        Some(&operation_id),
                    )
                    .await;
                }
                // On ambiguous failure, preserve the `SwapRequested` saga,
                // `State::Pending` inputs, and `Pending` tx so
                // `recover_incomplete_sagas()` cleanly resolves or deletes them.
                return Err(cdk_err_to_engine(
                    "Failed to reclaim expired HTLC token",
                    err,
                ));
            }
        };

        // Step 9: Validate response signatures BEFORE unblinding or deleting saga.
        // On invalid response, leave saga intact because the mint may have already
        // spent the inputs.
        validate_swap_response_signatures(
            wallet,
            &swap_response.signatures,
            &premint.blinded_messages(),
        )
        .await
        .map_err(|e| cdk_err_to_engine("Mint response signature validation failed", e))?;

        let recv_proofs = cdk::dhke::construct_proofs(
            swap_response.signatures,
            premint.rs(),
            premint.secrets(),
            &active_keys,
        )
        .map_err(|e| {
            CashuEngineError::generic(format!("Failed constructing reclaimed HTLC proofs: {e}"))
        })?;

        let new_proofs: Vec<CashuProofDto> = recv_proofs.iter().map(cdk_proof_to_dto).collect();
        let amount_received: u64 = recv_proofs
            .iter()
            .map(|p| u64::from(p.amount))
            .fold(0u64, u64::saturating_add);
        let actual_fee = proofs_amount
            .checked_sub(Amount::from(amount_received))
            .unwrap_or(fee_breakdown.total);

        let recv_proof_infos: Vec<ProofInfo> = recv_proofs
            .into_iter()
            .zip(&premint.secrets)
            .map(|(proof, pm)| {
                ProofInfo::new(
                    proof,
                    wallet.mint_url.clone(),
                    State::Unspent,
                    wallet.unit.clone(),
                )
                .map(|info| match pm.derivation_index {
                    Some(idx) => info.with_derivation_index(idx),
                    None => info,
                })
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| {
                CashuEngineError::generic(format!("Failed wrapping reclaimed HTLC proofs: {e}"))
            })?;

        wallet
            .localstore
            .update_proofs(recv_proof_infos, input_ys)
            .await
            .map_err(|e| {
                CashuEngineError::new(
                    CashuErrorKind::Database,
                    format!("Failed saving reclaimed HTLC proofs to localstore: {e}"),
                )
            })?;

        let mut completed_tx = pending_tx;
        completed_tx.amount = Amount::from(amount_received);
        completed_tx.fee = actual_fee;
        completed_tx.status = TransactionStatus::Completed;
        let _ = wallet.localstore.add_transaction(completed_tx).await;

        if let Err(e) = wallet.localstore.delete_saga(&operation_id).await {
            log::warn!(
                "Failed deleting completed HTLC receive saga {operation_id}: {e} (will clean up on recovery)"
            );
        }

        Ok(CashuWorkerResponse::ReceiveResult {
            result: CashuReceiveResultDto {
                amount: amount_received,
                mint_url: norm_mint.to_string(),
                unit: unit_str.to_string(),
                new_proofs,
            },
        })
    }

    async fn recover_mint_quote_with_key_search(
        wallet: &Wallet,
        quote_id: &str,
        method: PaymentMethod,
    ) -> Result<MintQuote, CashuEngineError> {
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
        recovered.ok_or_else(|| {
            CashuEngineError::new(
                CashuErrorKind::UnknownQuote,
                "Failed to recover mint quote",
            )
        })
    }

    async fn handle_check_mint_quote_status(
        &mut self,
        mint_url: &str,
        quote_id: &str,
        key_search_method: Option<&str>,
        unit_hint: Option<&str>,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let resolved_unit = self.resolve_mint_quote_unit(quote_id, unit_hint).await;
        let wallet = self.get_or_create_wallet(mint_url, &resolved_unit).await?;
        match wallet.check_mint_quote_status(quote_id).await {
            Ok(quote) => {
                if quote.secret_key.is_none() && key_search_method.is_some() {
                    let requires_signing_key = !quote.payment_method.is_bolt11()
                        || wallet
                            .load_mint_info()
                            .await
                            .map(|info| info.nuts.nut20.supported)
                            .unwrap_or(true);
                    if requires_signing_key {
                        let recovered = Self::recover_mint_quote_with_key_search(
                            &wallet,
                            quote_id,
                            quote.payment_method.clone(),
                        )
                        .await?;
                        return Ok(CashuWorkerResponse::MintQuote {
                            quote: mint_quote_to_dto(&recovered, mint_url),
                        });
                    }
                }
                Ok(CashuWorkerResponse::MintQuote {
                    quote: mint_quote_to_dto(&quote, mint_url),
                })
            }
            Err(cdk::Error::UnknownQuote) if key_search_method.is_some() => {
                let method = parse_mint_quote_payment_method(key_search_method.unwrap_or("bolt11"));
                let recovered =
                    Self::recover_mint_quote_with_key_search(&wallet, quote_id, method).await?;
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

        let now = crate::now_secs();
        let keysets = wallet
            .keysets(KeysetLoadPolicy::CacheThenNetwork)
            .await
            .map_err(|e| cdk_err_to_engine("Failed to load mint keysets", e))?;
        let unexpired_active: Vec<_> = keysets
            .iter()
            .filter(|k| {
                k.active == Some(true)
                    && !k.final_expiry.is_some_and(|exp| exp > 0 && exp <= now)
            })
            .collect();
        let active_keyset_ids: Vec<Id> = unexpired_active.iter().map(|k| k.id).collect();
        let fees_and_amounts = wallet
            .get_keyset_fees_and_amounts()
            .await
            .map_err(|e| cdk_err_to_engine("Failed to load keyset fees", e))?;
        let active_id = unexpired_active
            .iter()
            .min_by_key(|k| k.input_fee_ppk)
            .map(|k| k.id)
            .ok_or_else(|| CashuEngineError::generic("Mint has no active unexpired keysets"))?;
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
                unit: normalize_cashu_unit(&quote_unit),
            },
        })
    }

    async fn handle_execute_melt(
        &mut self,
        mint_url: &str,
        quote_id: &str,
        proofs: &[CashuProofDto],
        unit_hint: Option<&str>,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let norm_mint = normalize_mint_url(mint_url);
        let resolved_unit = self.resolve_melt_quote_unit(quote_id, unit_hint).await;
        if is_auth_unit(&resolved_unit) {
            return Err(CashuEngineError::generic(
                "Cannot execute monetary melt for auth unit",
            ));
        }
        if !proofs.is_empty() {
            self.inject_proofs_inner(&norm_mint, &resolved_unit, proofs, true)
                .await?;
        }
        let wallet = self.get_or_create_wallet(&norm_mint, &resolved_unit).await?;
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
            self.non_spent_partition(&norm_mint, &resolved_unit).await?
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
                unit: resolved_unit,
            },
        })
    }

    async fn handle_execute_mpp_melt(
        &self,
        legs: Vec<CashuMppLegInput>,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let mut wallets = Vec::with_capacity(legs.len());
        for leg in legs {
            let norm = normalize_mint_url(&leg.mint_url);
            let leg_unit = self
                .resolve_melt_quote_unit(&leg.quote_id, Some(&leg.unit))
                .await;
            if is_auth_unit(&leg_unit) {
                return Err(CashuEngineError::generic(
                    "Cannot execute MPP melt for auth unit",
                ));
            }
            let wallet = self
                .get_or_create_wallet(&norm, &leg_unit)
                .await
                .map_err(|e| {
                    CashuEngineError::new(
                        e.kind,
                        format!("MPP: wallet not found for {norm} ({leg_unit}): {}", e.message),
                    )
                })?;
            wallets.push((norm, leg.quote_id, leg_unit, wallet));
        }

        // Prepare all legs first; roll back any already-prepared leg on error so
        // no proofs leak in `State::Reserved` (PreparedMelt has no Drop impl).
        let mut prepared_melts: Vec<(
            String,
            String,
            String,
            Vec<CashuProofDto>,
            cdk::wallet::PreparedMelt<'_>,
        )> = Vec::with_capacity(wallets.len());
        for (norm, quote_id, leg_unit, wallet) in &wallets {
            match wallet.prepare_melt(quote_id, HashMap::new()).await {
                Ok(prepared) => {
                    let proofs_used: Vec<CashuProofDto> =
                        prepared.proofs().iter().map(cdk_proof_to_dto).collect();
                    prepared_melts.push((
                        norm.clone(),
                        quote_id.clone(),
                        leg_unit.clone(),
                        proofs_used,
                        prepared,
                    ));
                }
                Err(e) => {
                    for (prev_mint, _, _, _, prev) in prepared_melts {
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
        let confirm_futures = prepared_melts.into_iter().map(
            |(norm, quote_id, leg_unit, proofs_used, prepared)| async move {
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
                        unit: leg_unit,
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
                        unit: leg_unit,
                    },
                }
            },
        );
        let results = futures::future::join_all(confirm_futures).await;
        Ok(CashuWorkerResponse::MppMeltResults { legs: results })
    }

    async fn handle_select_onchain_melt_quote(
        &mut self,
        mint_url: &str,
        unit: &str,
        address: &str,
        amount_sats: u64,
        fee_option: &CashuOnchainFeeOptionDto,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let norm_unit = normalize_cashu_unit(unit);
        if is_auth_unit(&norm_unit) {
            return Err(CashuEngineError::generic(
                "Cannot select on-chain melt quote for auth unit",
            ));
        }
        let wallet = self.get_or_create_wallet(mint_url, &norm_unit).await?;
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
        let mut out = CashuSagaRecoveryDto::default();
        if let Some(repo) = &self.repo {
            let wallets = repo.get_wallets().await;
            let filter_set: HashSet<String> =
                mint_urls.iter().map(|m| normalize_mint_url(m)).collect();
            let initial_issue_sagas: Vec<(String, CurrencyUnit)> = match &self.localstore {
                Some(ls) => ls
                    .erased()
                    .get_incomplete_sagas()
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|s| matches!(s.state, WalletSagaState::Issue(_)))
                    .map(|s| (normalize_mint_url(&s.mint_url.to_string()), s.unit))
                    .collect(),
                None => Vec::new(),
            };
            for wallet in &wallets {
                let norm = normalize_mint_url(&wallet.mint_url.to_string());
                if !filter_set.is_empty() && !filter_set.contains(&norm) {
                    continue;
                }
                out.wallets_checked += 1;
                let had_issue_saga = initial_issue_sagas
                    .iter()
                    .any(|(m, u)| mint_matches(m, &norm) && *u == wallet.unit);
                let (pre_unspent_secrets, preserved_non_unspent) = if had_issue_saga {
                    let pre_secrets: HashSet<String> = wallet
                        .get_unspent_proofs()
                        .await
                        .map(|ps| ps.into_iter().map(|p| p.secret.to_string()).collect())
                        .unwrap_or_default();
                    let preserved: HashMap<
                        CdkPublicKey,
                        (State, Option<uuid::Uuid>, String),
                    > = match &self.localstore {
                        Some(ls) => ls
                            .erased()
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
                            .collect(),
                        None => HashMap::new(),
                    };
                    (pre_secrets, preserved)
                } else {
                    (HashSet::new(), HashMap::new())
                };
                let pre_pending_sends: HashSet<uuid::Uuid> = wallet
                    .get_pending_sends()
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .collect();
                let mut saga_errored = false;
                let mut saga_reported_failed = false;
                match wallet.recover_incomplete_sagas().await {
                    Ok(report) => {
                        // CDK 0.18.9 `recover_or_complete_send` reports `RecoveryAction::Recovered`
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
                        if report.failed > 0 {
                            saga_reported_failed = true;
                        }
                    }
                    Err(e) => {
                        log::warn!("CDK saga recovery failed for {}: {e}", wallet.mint_url);
                        out.failed += 1;
                        saga_errored = true;
                    }
                }

                // Fallback: if `cdk-0.18.9` `IssueSaga` positional-zip replay failed on
                // locked or non-deterministic outputs (or left an Issue saga incomplete),
                // invoke `wallet.restore()` while preserving non-unspent proof states.
                let issue_saga_still_incomplete = if had_issue_saga {
                    match &self.localstore {
                        Some(ls) => ls
                            .erased()
                            .get_incomplete_sagas()
                            .await
                            .unwrap_or_default()
                            .iter()
                            .any(|s| {
                                matches!(s.state, WalletSagaState::Issue(_))
                                    && mint_matches(&s.mint_url.to_string(), &norm)
                                    && s.unit == wallet.unit
                            }),
                        None => false,
                    }
                } else {
                    false
                };
                if had_issue_saga
                    && (saga_errored || saga_reported_failed || issue_saga_still_incomplete)
                {
                    log::warn!(
                        "IssueSaga replay incomplete/failed for {} ({}); attempting wallet.restore() fallback",
                        wallet.mint_url,
                        wallet.unit
                    );
                    match wallet.restore().await {
                        Ok(_restored) => {
                            if !preserved_non_unspent.is_empty()
                                && let Some(ls) = &self.localstore
                            {
                                let db = ls.erased();
                                let ys: Vec<CdkPublicKey> =
                                    preserved_non_unspent.keys().copied().collect();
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
                                        && let Err(e) =
                                            db.update_proofs(restored_infos, vec![]).await
                                    {
                                        log::warn!(
                                            "Failed to restore preserved non-unspent proof states after IssueSaga restore fallback on {norm}: {e}"
                                        );
                                    }
                                }
                            }
                            let preserved_secrets: HashSet<&str> = preserved_non_unspent
                                .values()
                                .map(|(_, _, sec)| sec.as_str())
                                .collect();
                            let recovered_new = wallet
                                .get_unspent_proofs()
                                .await
                                .map(|post_proofs| {
                                    post_proofs
                                        .iter()
                                        .filter(|p| {
                                            let sec = p.secret.to_string();
                                            !pre_unspent_secrets.contains(&sec)
                                                && !preserved_secrets.contains(sec.as_str())
                                        })
                                        .count()
                                })
                                .unwrap_or(0);
                            if recovered_new > 0 {
                                log::info!(
                                    "IssueSaga restore fallback recovered {} proof(s) on {} ({})",
                                    recovered_new,
                                    wallet.mint_url,
                                    wallet.unit
                                );
                                out.recovered += 1;
                                if saga_errored {
                                    out.failed = out.failed.saturating_sub(1);
                                }
                            }
                        }
                        Err(restore_err) => {
                            log::warn!(
                                "IssueSaga wallet.restore() fallback failed for {} ({}): {restore_err}",
                                wallet.mint_url,
                                wallet.unit
                            );
                        }
                    }
                }
            }
        }
        // Unconditionally release any orphaned MintQuote reservations left behind
        // by completed/compensated sagas so quotes never stay permanently locked.
        self.release_orphaned_mint_quote_reservations(None).await;
        Ok(CashuWorkerResponse::SagaRecovery { result: out })
    }

    /// CDK 0.18.8 PR #2968 workaround: release any `MintQuote` whose
    /// `used_by_operation` references a saga ID no longer in `get_incomplete_sagas()`,
    /// optionally scoped strictly to `mint_url` (normalized).
    async fn release_orphaned_mint_quote_reservations(&self, mint_url: Option<&str>) {
        let Some(ls) = &self.localstore else {
            return;
        };
        let mint_filter = mint_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(normalize_mint_url);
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
            if let Some(ref target_mint) = mint_filter
                && !mint_matches(&quote.mint_url.to_string(), target_mint)
            {
                continue;
            }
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
        let mut minted_by_unit_map: HashMap<String, u64> = HashMap::new();
        let db = self.require_localstore()?.erased();
        for wallet in wallets {
            if wallet.unit == CurrencyUnit::Auth {
                continue;
            }
            let unit_norm = normalize_cashu_unit(&wallet.unit.to_string());
            if is_auth_unit(&unit_norm) {
                continue;
            }
            let pre_secrets: HashSet<String> = wallet
                .get_unspent_proofs()
                .await
                .map(|ps| ps.into_iter().map(|p| p.secret.to_string()).collect())
                .unwrap_or_default();
            let mut wallet_minted = 0u64;
            match wallet.mint_unissued_quotes().await {
                Ok(amount) => {
                    wallet_minted = wallet_minted.saturating_add(u64::from(amount));
                }
                Err(e) => {
                    log::warn!(
                        "Mint pending quotes failed for {} ({unit_norm}): {e}",
                        wallet.mint_url
                    );
                }
            }
            // Both Web `IndexedDbDatabase` and native `PreservingRedbDatabase`
            // implement CDK PR #2814 in `get_unissued_mint_quotes`, so
            // `wallet.mint_unissued_quotes()` above already covers unpaid,
            // partially-issued (`amount_paid > amount_issued`), BOLT12, and
            // NUT-30 on-chain quotes without double-polling.
            // Populate `completed_quote_ids` from authoritative POST-mint quote
            // state in localstore (not pre-mint status), preserving unexpired
            // reusable BOLT12 and NUT-30 on-chain mint quotes.
            if let Ok(post_quotes) = db.get_mint_quotes().await {
                let now = crate::now_secs();
                for q in post_quotes {
                    if q.mint_url != wallet.mint_url || q.unit != wallet.unit {
                        continue;
                    }
                    if is_mint_quote_completed_for_pruning(&q, now)
                        && !out.completed_quote_ids.contains(&q.id)
                    {
                        out.completed_quote_ids.push(q.id);
                    }
                }
            }
            if wallet_minted > 0 {
                if unit_norm == "sat" {
                    out.total_sats = out.total_sats.saturating_add(wallet_minted);
                }
                let entry = minted_by_unit_map.entry(unit_norm.clone()).or_insert(0);
                *entry = entry.saturating_add(wallet_minted);
                if let Ok(post_proofs) = wallet.get_unspent_proofs().await {
                    let newly_minted: Vec<CashuProofDto> = post_proofs
                        .iter()
                        .filter(|p| !pre_secrets.contains(&p.secret.to_string()))
                        .map(cdk_proof_to_dto)
                        .collect();
                    if !newly_minted.is_empty() {
                        out.minted_proofs.push((unit_norm, newly_minted));
                    }
                }
            }
        }
        out.minted_by_unit = minted_by_unit_map.into_iter().collect();
        out.minted_by_unit
            .sort_by_key(|(u, _)| cashu_unit_sort_key(u));
        Ok(CashuWorkerResponse::MintedQuotes { result: out })
    }

    /// NUT-09 deterministic proof restore across all non-`auth` unit wallets of `mint_url`
    /// with CDK 0.18.8 commit `fdae41d22` safeguard (preserves non-unspent proof
    /// states & `used_by_operation` across `restore_with_opts()`).
    async fn handle_restore_wallet_proofs(
        &mut self,
        mint_url: &str,
    ) -> Result<CashuWorkerResponse, CashuEngineError> {
        let norm = normalize_mint_url(mint_url);
        let parsed = parse_mint_url(&norm)?;
        let repo = self.require_repo()?;
        let db = self.require_localstore()?.erased();

        // Discover all non-`auth` units advertised by this mint (already-loaded wallets,
        // localstore mint info / keysets, and live mint info / keysets) so fresh-device
        // NUT-09 seed restore recovers `usd`/`eur`/`msat` proofs alongside `sat`.
        let mut units_to_restore: HashSet<String> = HashSet::new();
        for w in repo.get_wallets().await {
            if mint_matches(&w.mint_url.to_string(), &norm) && w.unit != CurrencyUnit::Auth {
                let u = normalize_cashu_unit(&w.unit.to_string());
                if !is_auth_unit(&u) {
                    units_to_restore.insert(u);
                }
            }
        }
        if let Ok(Some(info)) = db.get_mint(parsed.clone()).await {
            for u in info.supported_units() {
                if *u != CurrencyUnit::Auth {
                    let norm_u = normalize_cashu_unit(&u.to_string());
                    if !is_auth_unit(&norm_u) {
                        units_to_restore.insert(norm_u);
                    }
                }
            }
        }
        if let Ok(Some(keysets)) = db.get_mint_keysets(parsed.clone()).await {
            for ks in keysets {
                if ks.unit != CurrencyUnit::Auth {
                    let norm_u = normalize_cashu_unit(&ks.unit.to_string());
                    if !is_auth_unit(&norm_u) {
                        units_to_restore.insert(norm_u);
                    }
                }
            }
        }
        if let Ok(info) = self.fetch_mint_info_respecting_proxy(&parsed, None).await {
            for u in info.supported_units() {
                if *u != CurrencyUnit::Auth {
                    let norm_u = normalize_cashu_unit(&u.to_string());
                    if !is_auth_unit(&norm_u) {
                        units_to_restore.insert(norm_u);
                    }
                }
            }
        }
        if let Ok(client) = read_only_mint_http_client(&parsed, self.proxy_url.as_deref())
            && let Ok(ks_resp) = client.get_mint_keysets().await
        {
            for ks in ks_resp.keysets {
                if ks.unit != CurrencyUnit::Auth {
                    let norm_u = normalize_cashu_unit(&ks.unit.to_string());
                    if !is_auth_unit(&norm_u) {
                        units_to_restore.insert(norm_u);
                    }
                }
            }
        }
        if units_to_restore.is_empty() {
            units_to_restore.insert("sat".to_string());
        }
        let mut sorted_units: Vec<String> = units_to_restore.into_iter().collect();
        sorted_units.sort_by_key(|u| cashu_unit_sort_key(u));

        let mut wallets: Vec<Wallet> = Vec::with_capacity(sorted_units.len());
        for u in &sorted_units {
            match self.get_or_create_wallet(&norm, u).await {
                Ok(w) => wallets.push(w),
                Err(e) => {
                    log::warn!("Failed instantiating wallet ({norm}, {u}) for restore: {e}");
                }
            }
        }
        if wallets.is_empty() {
            wallets.push(self.get_or_add_wallet_sat(&norm).await?);
        }

        let mut out = CashuMintRestoreDto::default();
        let mut unspent_by_unit_map: HashMap<String, u64> = HashMap::new();

        for wallet in wallets {
            if wallet.unit == CurrencyUnit::Auth {
                continue;
            }
            let unit_norm = normalize_cashu_unit(&wallet.unit.to_string());
            if is_auth_unit(&unit_norm) {
                continue;
            }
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
                    out.errors.push(format!("{norm} ({unit_norm}): {e}"));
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
            let mut restored_unspent = 0u64;
            if let Ok(post_proofs) = wallet.get_unspent_proofs().await {
                let newly_restored: Vec<CashuProofDto> = post_proofs
                    .iter()
                    .filter(|p| {
                        let sec = p.secret.to_string();
                        !pre_secrets.contains(&sec) && !preserved_secrets.contains(sec.as_str())
                    })
                    .map(cdk_proof_to_dto)
                    .collect();
                restored_unspent = newly_restored
                    .iter()
                    .map(|p| p.amount)
                    .fold(0u64, u64::saturating_add);
                if !newly_restored.is_empty() {
                    out.restored_by_unit
                        .push((unit_norm.clone(), newly_restored));
                }
            }
            if restored_unspent > 0 {
                let entry = unspent_by_unit_map.entry(unit_norm.clone()).or_insert(0);
                *entry = entry.saturating_add(restored_unspent);
            }
            if unit_norm == "sat" {
                out.total_unspent_sats = out
                    .total_unspent_sats
                    .saturating_add(restored_unspent);
                out.total_scanned_unspent_sats = out
                    .total_scanned_unspent_sats
                    .saturating_add(u64::from(recovered.unspent));
            }
        }

        out.unspent_by_unit = unspent_by_unit_map.into_iter().collect();
        out.unspent_by_unit
            .sort_by_key(|(u, _)| cashu_unit_sort_key(u));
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
                    unit: normalize_cashu_unit(&saga.unit.to_string()),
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
            if wallet.unit == CurrencyUnit::Auth {
                continue;
            }
            if let Ok(list) = wallet.list_transactions(None).await {
                for tx in list {
                    if tx.status != TransactionStatus::Pending {
                        continue;
                    }
                    txs.push(CashuNativePendingTxDto {
                        mint_url: normalize_mint_url(&wallet.mint_url.to_string()),
                        quote_id: tx.quote_id,
                        direction_incoming: tx.direction == TransactionDirection::Incoming,
                        unit: normalize_cashu_unit(&tx.unit.to_string()),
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

    async fn handle_add_mint(
        &self,
        mint_url: &str,
        explicit_units: &[String],
    ) -> Result<(), CashuEngineError> {
        let repo = self.require_repo()?;
        let norm = normalize_mint_url(mint_url);
        let parsed = parse_mint_url(&norm)?;
        let mut units: HashSet<CurrencyUnit> = HashSet::new();
        for raw in explicit_units {
            let norm_u = normalize_cashu_unit(raw);
            if !is_auth_unit(&norm_u) {
                let parsed_u = parse_currency_unit(&norm_u);
                if parsed_u != CurrencyUnit::Auth {
                    units.insert(parsed_u);
                }
            }
        }
        if units.is_empty() {
            let cached_info = if let Ok(ls) = self.require_localstore() {
                ls.erased().get_mint(parsed.clone()).await.ok().flatten()
            } else {
                None
            };
            let info_opt = match cached_info {
                Some(info) => Some(info),
                None => self.fetch_mint_info_respecting_proxy(&parsed, None).await.ok(),
            };
            if let Some(info) = info_opt {
                for u in info.supported_units() {
                    if *u != CurrencyUnit::Auth && !is_auth_unit(&u.to_string()) {
                        units.insert(u.clone());
                    }
                }
            }
            if let Ok(ls) = self.require_localstore()
                && let Ok(Some(keysets)) = ls.erased().get_mint_keysets(parsed.clone()).await
            {
                for ks in keysets {
                    if ks.unit != CurrencyUnit::Auth && !is_auth_unit(&ks.unit.to_string()) {
                        units.insert(ks.unit);
                    }
                }
            }
        }
        if units.is_empty() {
            units.insert(CurrencyUnit::Sat);
        }
        for unit in units {
            if repo.get_wallet(&parsed, &unit).await.is_ok() {
                continue;
            }
            let cfg = wallet_config_for_mint(&parsed, self.proxy_url.as_deref())?;
            // Offline-capable wallet registration so offline balance/proof reads
            // and unreachable mints never block or fail with UnknownWallet.
            repo.get_or_create_wallet(parsed.clone(), unit, Some(cfg))
                .await
                .map_err(|e| cdk_err_to_engine("Failed to add mint", e))?;
        }
        Ok(())
    }

    async fn resolve_mint_quote_unit(&self, quote_id: &str, hint: Option<&str>) -> String {
        if let Ok(ls) = self.require_localstore()
            && let Ok(Some(q)) = ls.erased().get_mint_quote(quote_id).await
            && q.unit != CurrencyUnit::Auth
        {
            let norm = normalize_cashu_unit(&q.unit.to_string());
            if !is_auth_unit(&norm) {
                return norm;
            }
        }
        hint.map(normalize_cashu_unit)
            .filter(|u| !is_auth_unit(u))
            .unwrap_or_else(|| "sat".to_string())
    }

    async fn resolve_melt_quote_unit(&self, quote_id: &str, hint: Option<&str>) -> String {
        if let Ok(ls) = self.require_localstore()
            && let Ok(Some(q)) = ls.erased().get_melt_quote(quote_id).await
            && q.unit != CurrencyUnit::Auth
        {
            let norm = normalize_cashu_unit(&q.unit.to_string());
            if !is_auth_unit(&norm) {
                return norm;
            }
        }
        hint.map(normalize_cashu_unit)
            .filter(|u| !is_auth_unit(u))
            .unwrap_or_else(|| "sat".to_string())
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
        let cfg = wallet_config_for_mint(&parsed, self.proxy_url.as_deref())?;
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

#[cfg(not(target_arch = "wasm32"))]
const ONION_HOST_MATCHER: &str = r"(?i)\.onion\.?$";

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct ParsedNativeProxy {
    url: url::Url,
    onion_only: bool,
}

#[cfg(not(target_arch = "wasm32"))]
fn url_host_is_onion(raw_url: &str) -> bool {
    url::Url::parse(raw_url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
        .is_some_and(|h| {
            let trimmed = h.trim_end_matches('.');
            trimmed.ends_with(".onion") && trimmed.len() > ".onion".len()
        })
}

/// Decide whether `fetch_mint_info` MUST bypass `WalletRepository::fetch_mint_info`
/// and route through `read_only_mint_http_client` instead (`W1-P1-04`).
///
/// CDK's `WalletRepository::fetch_mint_info` builds a temporary `HttpClient` from
/// `repo.proxy_config` alone (which is intentionally unset in `.onion`-only mode
/// and has no per-request `proxy_override`), so any configured proxy, override,
/// or `.onion` target must use `read_only_mint_http_client`.
fn should_bypass_repo_fetch_mint_info(
    proxy_override: Option<&str>,
    configured_proxy: Option<&str>,
    mint_url: &str,
) -> bool {
    if proxy_override.is_some() || configured_proxy.is_some() {
        return true;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if url_host_is_onion(mint_url) {
        return true;
    }
    #[cfg(target_arch = "wasm32")]
    let _ = mint_url;
    false
}

/// Native `MintConnector` wrapper that delegates all HTTP, auth, and OIDC calls
/// to a proxy-configured `HttpClient` while rejecting direct WebSocket upgrades
/// (`WsError::NotSupported`) whenever the target must traverse a proxy.
///
/// CDK's `SubscriptionManager` catches `PubsubError::NotSupported` and falls
/// back cleanly to HTTP polling over the proxied `reqwest` client, preventing
/// `cdk-http-client`'s unproxied `tokio_tungstenite::connect_async` from
/// leaking real IP/DNS on Desktop and FOSS Android.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
struct ProxyHttpOnlyConnector {
    inner: HttpClient,
    onion_only: bool,
}

#[cfg(not(target_arch = "wasm32"))]
#[async_trait::async_trait]
impl MintConnector for ProxyHttpOnlyConnector {
    fn auth_connector(
        &self,
        mint_url: MintUrl,
        cat: Option<cdk_common::AuthToken>,
    ) -> Arc<dyn cdk::wallet::AuthMintConnector + Send + Sync> {
        self.inner.auth_connector(mint_url, cat)
    }

    fn oidc_client(&self, openid_discovery: String, client_id: Option<String>) -> cdk::OidcClient {
        self.inner.oidc_client(openid_discovery, client_id)
    }

    async fn connect_websocket(
        &self,
        url: &str,
        headers: &[(&str, &str)],
    ) -> Result<
        (
            cdk_common::ws_client::WsSender,
            cdk_common::ws_client::WsReceiver,
        ),
        cdk_common::ws_client::WsError,
    > {
        if !self.onion_only || url_host_is_onion(url) {
            return Err(cdk_common::ws_client::WsError::NotSupported(
                "Direct WebSocket disabled while native proxy is active; using proxied HTTP polling"
                    .to_string(),
            ));
        }
        self.inner.connect_websocket(url, headers).await
    }

    async fn fetch_lnurl_pay_request(
        &self,
        url: &str,
    ) -> Result<cdk::wallet::LnurlPayResponse, cdk::Error> {
        self.inner.fetch_lnurl_pay_request(url).await
    }

    async fn fetch_lnurl_invoice(
        &self,
        url: &str,
    ) -> Result<cdk::wallet::LnurlPayInvoiceResponse, cdk::Error> {
        self.inner.fetch_lnurl_invoice(url).await
    }

    async fn get_mint_keys(&self) -> Result<Vec<cdk::nuts::KeySet>, cdk::Error> {
        self.inner.get_mint_keys().await
    }

    async fn get_mint_keyset(&self, keyset_id: Id) -> Result<cdk::nuts::KeySet, cdk::Error> {
        self.inner.get_mint_keyset(keyset_id).await
    }

    async fn get_mint_keysets(&self) -> Result<cdk::nuts::KeysetResponse, cdk::Error> {
        self.inner.get_mint_keysets().await
    }

    async fn post_mint_quote(
        &self,
        request: cdk_common::MintQuoteRequest,
    ) -> Result<cdk_common::MintQuoteResponse<String>, cdk::Error> {
        self.inner.post_mint_quote(request).await
    }

    async fn post_mint(
        &self,
        method: &PaymentMethod,
        request: cdk::nuts::MintRequest<String>,
    ) -> Result<cdk::nuts::MintResponse, cdk::Error> {
        self.inner.post_mint(method, request).await
    }

    async fn post_batch_check_mint_quote_status(
        &self,
        method: &PaymentMethod,
        request: cdk::nuts::BatchCheckMintQuoteRequest<String>,
    ) -> Result<Vec<cdk_common::MintQuoteResponse<String>>, cdk::Error> {
        self.inner
            .post_batch_check_mint_quote_status(method, request)
            .await
    }

    async fn post_batch_mint(
        &self,
        method: &PaymentMethod,
        request: cdk::nuts::BatchMintRequest<String>,
    ) -> Result<cdk::nuts::MintResponse, cdk::Error> {
        self.inner.post_batch_mint(method, request).await
    }

    async fn post_melt_quote(
        &self,
        request: cdk_common::MeltQuoteRequest,
    ) -> Result<cdk_common::MeltQuoteCreateResponse<String>, cdk::Error> {
        self.inner.post_melt_quote(request).await
    }

    async fn get_mint_quote_status(
        &self,
        method: PaymentMethod,
        quote_id: &str,
    ) -> Result<cdk_common::MintQuoteResponse<String>, cdk::Error> {
        self.inner.get_mint_quote_status(method, quote_id).await
    }

    async fn get_melt_quote_status(
        &self,
        method: PaymentMethod,
        quote_id: &str,
    ) -> Result<cdk_common::MeltQuoteResponse<String>, cdk::Error> {
        self.inner.get_melt_quote_status(method, quote_id).await
    }

    async fn post_melt(
        &self,
        method: &PaymentMethod,
        request: cdk::nuts::MeltRequest<String>,
    ) -> Result<cdk_common::MeltQuoteResponse<String>, cdk::Error> {
        self.inner.post_melt(method, request).await
    }

    async fn post_swap(
        &self,
        request: SwapRequest,
    ) -> Result<cdk::nuts::SwapResponse, cdk::Error> {
        self.inner.post_swap(request).await
    }

    async fn get_mint_info(&self) -> Result<MintInfo, cdk::Error> {
        self.inner.get_mint_info().await
    }

    async fn post_check_state(
        &self,
        request: CheckStateRequest,
    ) -> Result<cdk::nuts::CheckStateResponse, cdk::Error> {
        self.inner.post_check_state(request).await
    }

    async fn post_restore(
        &self,
        request: cdk::nuts::RestoreRequest,
    ) -> Result<cdk::nuts::RestoreResponse, cdk::Error> {
        self.inner.post_restore(request).await
    }

    async fn get_auth_wallet(&self) -> Option<cdk::wallet::AuthWallet> {
        self.inner.get_auth_wallet().await
    }

    async fn set_auth_wallet(&self, wallet: Option<cdk::wallet::AuthWallet>) {
        self.inner.set_auth_wallet(wallet).await;
    }
}

pub(crate) fn wallet_config_for_mint(
    mint_url: &MintUrl,
    proxy_url: Option<&str>,
) -> Result<WalletConfig, CashuEngineError> {
    let config = WalletConfig::new()
        .with_target_proof_count(5)
        .with_metadata_cache_ttl(Some(std::time::Duration::from_secs(3600)));
    #[cfg(target_arch = "wasm32")]
    {
        let _ = proxy_url;
        Ok(config
            .with_mint_connector(Arc::new(HttpClient::new(mint_url.clone(), None)))
            .with_auth_connector(Arc::new(cdk::wallet::AuthHttpClient::new(
                mint_url.clone(),
                None,
            ))))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Some(spec) = proxy_url
            && let Some(parsed) = parse_native_proxy_url(spec)?
        {
            let host_matcher = parsed.onion_only.then_some(ONION_HOST_MATCHER);
            let inner =
                HttpClient::with_proxy(mint_url.clone(), parsed.url.clone(), host_matcher, false)
                    .map_err(|e| cdk_err_to_engine("Failed to configure proxied mint client", e))?;
            let auth = cdk::wallet::AuthHttpClient::with_proxy(
                mint_url.clone(),
                parsed.url,
                host_matcher,
                false,
                None,
            )
            .map_err(|e| cdk_err_to_engine("Failed to configure proxied mint auth client", e))?;
            let connector = ProxyHttpOnlyConnector {
                inner,
                onion_only: parsed.onion_only,
            };
            return Ok(config
                .with_mint_connector(Arc::new(connector))
                .with_auth_connector(Arc::new(auth)));
        }
        Ok(config)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_native_proxy_url(proxy_spec: &str) -> Result<Option<ParsedNativeProxy>, CashuEngineError> {
    let trimmed = proxy_spec.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let (normalized, onion_only) = if let Some(rest) = trimmed.strip_prefix("onion://") {
        (format!("socks5h://{rest}"), true)
    } else if let Some(rest) = trimmed.strip_prefix("socks5://") {
        (format!("socks5h://{rest}"), false)
    } else if trimmed.contains("://") {
        (trimmed.to_string(), false)
    } else {
        (format!("socks5h://{trimmed}"), false)
    };
    let parsed = url::Url::parse(&normalized).map_err(|e| {
        CashuEngineError::generic(format!(
            "Invalid proxy URL for Cashu (failing closed): {e}"
        ))
    })?;
    if parsed.host_str().is_none() || parsed.port_or_known_default().is_none() {
        return Err(CashuEngineError::generic(
            "Invalid proxy URL for Cashu (must include host and port)".to_string(),
        ));
    }
    Ok(Some(ParsedNativeProxy {
        url: parsed,
        onion_only,
    }))
}

fn read_only_mint_http_client(
    mint_url: &MintUrl,
    proxy_url: Option<&str>,
) -> Result<HttpClient, CashuEngineError> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let parsed_proxy = match proxy_url {
            Some(spec) => parse_native_proxy_url(spec)?,
            None => None,
        };
        if let Some(parsed) = parsed_proxy {
            let host_matcher = parsed.onion_only.then_some(ONION_HOST_MATCHER);
            return HttpClient::with_proxy(mint_url.clone(), parsed.url, host_matcher, false)
                .map_err(|e| cdk_err_to_engine("Failed to configure proxied mint client", e));
        }
        if url_host_is_onion(&mint_url.to_string()) {
            return Err(CashuEngineError::generic(
                "Onion (.onion) Cashu mints require an active Tor/SOCKS5 proxy (refusing clearnet DNS leak)"
                    .to_string(),
            ));
        }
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
        .filter(|list| !list.is_empty())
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
        .filter(|list| !list.is_empty())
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
    let mint_methods: Vec<(String, String)> = if mint_info.nuts.nut04.disabled {
        Vec::new()
    } else {
        mint_info
            .nuts
            .nut04
            .methods
            .iter()
            .filter(|m| m.unit != CurrencyUnit::Auth && !is_auth_unit(&m.unit.to_string()))
            .map(|m| {
                (
                    m.method.to_string().to_ascii_lowercase(),
                    normalize_cashu_unit(&m.unit.to_string()),
                )
            })
            .collect()
    };
    let melt_methods: Vec<(String, String)> = if mint_info.nuts.nut05.disabled {
        Vec::new()
    } else {
        mint_info
            .nuts
            .nut05
            .methods
            .iter()
            .filter(|m| m.unit != CurrencyUnit::Auth && !is_auth_unit(&m.unit.to_string()))
            .map(|m| {
                (
                    m.method.to_string().to_ascii_lowercase(),
                    normalize_cashu_unit(&m.unit.to_string()),
                )
            })
            .collect()
    };
    let mpp_methods: Vec<(String, String)> = mint_info
        .nuts
        .nut15
        .methods
        .iter()
        .filter(|m| m.unit != CurrencyUnit::Auth && !is_auth_unit(&m.unit.to_string()))
        .map(|m| {
            (
                m.method.to_string().to_ascii_lowercase(),
                normalize_cashu_unit(&m.unit.to_string()),
            )
        })
        .collect();
    let mut unit_set: HashSet<String> = HashSet::new();
    for (_, u) in mint_methods
        .iter()
        .chain(melt_methods.iter())
        .chain(mpp_methods.iter())
    {
        if !is_auth_unit(u) {
            unit_set.insert(u.clone());
        }
    }
    for u in mint_info.supported_units() {
        if *u != CurrencyUnit::Auth {
            let norm = normalize_cashu_unit(&u.to_string());
            if !is_auth_unit(&norm) {
                unit_set.insert(norm);
            }
        }
    }
    let mut supported_units: Vec<String> = unit_set.into_iter().collect();
    supported_units.sort_by_key(|u| cashu_unit_sort_key(u));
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
        mint_methods,
        melt_methods,
        mpp_methods,
        supported_units,
    }
}

/// Returns `true` when a mint quote is safe to mark completed / prune after minting:
/// - Single-use BOLT11 quotes are completed once `Issued` with no unminted balance.
/// - Reusable non-BOLT11 quotes (BOLT12 offers, NUT-30 on-chain deposit addresses)
///   remain active until expired (`expiry > 0 && expiry <= now_secs`) with no
///   unminted balance (`amount_paid <= amount_issued`).
fn is_mint_quote_completed_for_pruning(quote: &MintQuote, now_secs: u64) -> bool {
    if quote.amount_paid > quote.amount_issued {
        return false;
    }
    if quote.payment_method.is_bolt11() {
        quote.state == MintQuoteState::Issued
    } else {
        quote.expiry > 0 && quote.expiry <= now_secs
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
        payment_method: quote.payment_method.to_string().to_ascii_lowercase(),
        unit: normalize_cashu_unit(&quote.unit.to_string()),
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
        payment_method: quote.payment_method.to_string().to_ascii_lowercase(),
        unit: normalize_cashu_unit(&quote.unit.to_string()),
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
    let signing_keys = parse_signing_keys(signing_keys_hex);
    let mut our_xonly: HashSet<cdk::secp256k1::XOnlyPublicKey> = HashSet::new();
    for raw in our_pubkeys_hex {
        let trimmed = raw.trim();
        if let Ok(pk) = CdkPublicKey::from_hex(trimmed) {
            our_xonly.insert(pk.x_only_public_key());
        } else if let Ok(xonly) = cdk::secp256k1::XOnlyPublicKey::from_str(trimmed) {
            our_xonly.insert(xonly);
        }
    }
    for sk in &signing_keys {
        our_xonly.insert(sk.public_key().x_only_public_key());
    }

    entries.iter().find_map(|(secret, p2pk_e)| {
        let nut10 = cdk::nuts::nut10::Secret::try_from((*secret).clone()).ok()?;
        let conditions =
            Conditions::try_from(nut10.secret_data().tags().cloned().unwrap_or_default()).ok();

        let mut slot_pubkeys: Vec<(u8, CdkPublicKey)> = Vec::new();
        let mut next_slot: usize = match nut10.kind() {
            cdk::nuts::nut10::Kind::P2PK => {
                let data_pk = CdkPublicKey::from_str(nut10.secret_data().data()).ok()?;
                slot_pubkeys.push((0, data_pk));
                1
            }
            cdk::nuts::nut10::Kind::HTLC => 1,
        };
        if let Some(cond) = conditions {
            if let Some(pks) = cond.pubkeys {
                for pk in pks {
                    if next_slot >= cdk::nuts::nut10::MAX_LOCKING_SLOTS {
                        break;
                    }
                    slot_pubkeys.push((next_slot as u8, pk));
                    next_slot += 1;
                }
            }
            if let Some(rpks) = cond.refund_keys {
                for pk in rpks {
                    if next_slot >= cdk::nuts::nut10::MAX_LOCKING_SLOTS {
                        break;
                    }
                    slot_pubkeys.push((next_slot as u8, pk));
                    next_slot += 1;
                }
            }
        }
        let (_, first_pk) = slot_pubkeys.first()?;
        let is_ours = match *p2pk_e {
            Some(ek) => slot_pubkeys.iter().any(|(slot, pk)| {
                signing_keys.iter().any(|sk| {
                    cdk::nuts::nut28::ecdh_kdf(sk, &ek, *slot)
                        .ok()
                        .and_then(|r| cdk::nuts::nut28::derive_signing_key_bip340(sk, &r, pk).ok())
                        .is_some()
                })
            }),
            None => slot_pubkeys
                .iter()
                .any(|(_, pk)| our_xonly.contains(&pk.x_only_public_key())),
        };
        Some(CashuP2pkLockDto {
            lock_pubkey_hex: first_pk.to_hex(),
            is_ours,
            is_p2bk: p2pk_e.is_some(),
        })
    })
}

async fn rollback_staged_htlc_refund(
    wallet: &Wallet,
    existing_by_y: HashMap<CdkPublicKey, ProofInfo>,
    newly_inserted_ys: Vec<CdkPublicKey>,
    operation_id: Option<&uuid::Uuid>,
) {
    let restored: Vec<ProofInfo> = existing_by_y.into_values().collect();
    let _ = wallet
        .localstore
        .update_proofs(restored, newly_inserted_ys)
        .await;
    if let Some(op_id) = operation_id {
        let _ = wallet.localstore.delete_saga(op_id).await;
    }
}

/// Validate mint-returned blind signatures against the requested blinded messages
/// (count, exact amount, keyset ID, and DLEQ when present).
async fn validate_swap_response_signatures(
    wallet: &Wallet,
    signatures: &[BlindSignature],
    blinded_messages: &[BlindedMessage],
) -> Result<(), cdk::Error> {
    if signatures.len() != blinded_messages.len() {
        return Err(cdk::Error::InvalidMintResponse(format!(
            "mint signatures ({}) does not match secrets sent ({})",
            signatures.len(),
            blinded_messages.len()
        )));
    }
    for (sig, bm) in signatures.iter().zip(blinded_messages) {
        if sig.amount != bm.amount {
            return Err(cdk::Error::InvalidMintResponse(format!(
                "mint signature amount ({}) does not match requested amount ({})",
                sig.amount, bm.amount
            )));
        }
        if sig.keyset_id != bm.keyset_id {
            return Err(cdk::Error::InvalidMintResponse(format!(
                "mint signature keyset ({}) does not match requested keyset ({})",
                sig.keyset_id, bm.keyset_id
            )));
        }
        let keys = wallet.keyset(sig.keyset_id).await?.keys;
        let key = keys.amount_key(sig.amount).ok_or(cdk::Error::AmountKey)?;
        match sig.verify_dleq(key, bm.blinded_secret) {
            Ok(_) | Err(nut12::Error::MissingDleqProof) => {}
            Err(_) => return Err(cdk::Error::CouldNotVerifyDleq),
        }
    }
    Ok(())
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
fn p2bk_slot(kind: cdk::nuts::nut10::Kind, index: usize) -> Result<u8, CashuEngineError> {
    let slot = match kind {
        cdk::nuts::nut10::Kind::P2PK => index,
        cdk::nuts::nut10::Kind::HTLC => index.saturating_add(1),
    };
    let invalid_slot = || {
        cdk_err_to_engine(
            "P2BK proof exceeds maximum locking slots",
            cdk::Error::NUT11(cdk::nuts::nut11::Error::TooManyPubkeys {
                slots: slot.saturating_add(1),
            }),
        )
    };
    if slot >= cdk::nuts::nut10::MAX_LOCKING_SLOTS {
        return Err(invalid_slot());
    }
    u8::try_from(slot).map_err(|_| invalid_slot())
}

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

        if proof.p2pk_e.is_some()
            && let Some(last_index) = pubkeys.len().checked_sub(1)
        {
            p2bk_slot(nut10.kind(), last_index)?;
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
                let slot = p2bk_slot(nut10.kind(), i)?;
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
/// Returns `Ok(true)` strictly when NO proof in the batch uses P2BK (`p2pk_e.is_some()`),
/// `Kind::HTLC`, or `SigFlag::SigAll`, AND at least one `Kind::P2PK` proof actually has
/// overlapping x-only keys across `{data} ∪ pubkeys ∪ refund_keys` (caller must then pass
/// `&[]` for `p2pk_signing_keys` to `ReceiveOptions`). Returns `Ok(false)` otherwise so
/// standard P2PK, P2BK, HTLC, and `SigAll` tokens pass through CDK with full signing keys.
fn presign_p2pk_proofs_dedup(
    proofs: &mut [Proof],
    signing_keys: &[CdkSecretKey],
) -> Result<bool, CashuEngineError> {
    if signing_keys.is_empty() {
        return Ok(false);
    }
    // Upfront scan before mutating any proof witnesses: defer to CDK whenever any
    // proof uses P2BK, HTLC, or SigAll, or when no P2PK proof has overlapping keys.
    let mut has_overlapping_p2pk = false;
    for proof in proofs.iter() {
        if proof.p2pk_e.is_some() {
            return Ok(false);
        }
        let Ok(nut10) = cdk::nuts::nut10::Secret::try_from(proof.secret.clone()) else {
            continue;
        };
        match nut10.kind() {
            cdk::nuts::nut10::Kind::HTLC => return Ok(false),
            cdk::nuts::nut10::Kind::P2PK => {}
        }
        let Ok(cond) =
            Conditions::try_from(nut10.secret_data().tags().cloned().unwrap_or_default())
        else {
            return Ok(false);
        };
        if cond.sig_flag == SigFlag::SigAll {
            return Ok(false);
        }
        let mut seen = HashSet::new();
        if let Ok(data_pk) = CdkPublicKey::from_str(nut10.secret_data().data()) {
            seen.insert(data_pk.x_only_public_key());
        }
        if let Some(pks) = cond.pubkeys {
            for pk in pks {
                if !seen.insert(pk.x_only_public_key()) {
                    has_overlapping_p2pk = true;
                }
            }
        }
        if let Some(rpks) = cond.refund_keys {
            for pk in rpks {
                if !seen.insert(pk.x_only_public_key()) {
                    has_overlapping_p2pk = true;
                }
            }
        }
    }
    if !has_overlapping_p2pk {
        return Ok(false);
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

/// Detect both exact keyset ID collisions and NUT-13 truncated 31-bit
/// (`u32::from(Id)`) keyset ID collisions between candidate `new_ids` on
/// `new_mint_url` and `known_entries` (`(keyset_id, mint_url)`) from any
/// distinct mint.
fn find_keyset_collisions(
    new_mint_url: &str,
    known_entries: &[(String, String)],
    new_ids: &[String],
) -> Vec<(String, String)> {
    let norm_new = normalize_mint_url(new_mint_url);
    let mut other_exact: HashMap<String, String> = HashMap::new();
    let mut other_by_u32: HashMap<u32, (String, String)> = HashMap::new();
    for (known_id_str, known_mint) in known_entries {
        if mint_matches(known_mint, &norm_new) {
            continue;
        }
        let norm_known_id = known_id_str.trim().to_ascii_lowercase();
        other_exact
            .entry(norm_known_id.clone())
            .or_insert_with(|| known_mint.clone());
        if let Ok(parsed_id) = Id::from_str(&norm_known_id) {
            other_by_u32
                .entry(u32::from(parsed_id))
                .or_insert_with(|| (parsed_id.to_string(), known_mint.clone()));
        }
    }

    let mut collisions = Vec::new();
    let mut seen_new_ids: HashSet<String> = HashSet::new();
    for keyset_id in new_ids {
        let norm_new_id = keyset_id.trim().to_ascii_lowercase();
        if !seen_new_ids.insert(norm_new_id.clone()) {
            continue;
        }
        if let Some(existing_mint) = other_exact.get(&norm_new_id) {
            collisions.push((keyset_id.clone(), existing_mint.clone()));
            continue;
        }
        if let Ok(parsed_new) = Id::from_str(&norm_new_id) {
            let short_id = u32::from(parsed_new);
            if let Some((existing_id, existing_mint)) = other_by_u32.get(&short_id) {
                collisions.push((
                    format!(
                        "{keyset_id} (NUT-13 u32={short_id} collides with {existing_id})"
                    ),
                    existing_mint.clone(),
                ));
            }
        }
    }
    collisions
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
        assert!(presign_p2pk_proofs_dedup(&mut proofs, std::slice::from_ref(&seller_sk)).unwrap());
        assert_eq!(proofs[0].witness.as_ref().unwrap().signatures().unwrap().len(), 2);
        proofs[0]
            .verify_p2pk()
            .expect("cooperative 2-of-3 buyer+seller sweep must verify");

        // 2. Dispute resolution (daemon + seller) before locktime
        let dispute = make_escrow_proof(future_locktime);
        let daemon_sig = daemon_sk.sign(dispute.secret.as_bytes()).unwrap().to_string();
        let mut proofs = vec![dispute.clone()];
        attach_dedup_external_sigs(&mut proofs, &[(dispute.secret.to_string(), daemon_sig)]);
        assert!(presign_p2pk_proofs_dedup(&mut proofs, std::slice::from_ref(&seller_sk)).unwrap());
        assert_eq!(proofs[0].witness.as_ref().unwrap().signatures().unwrap().len(), 2);
        proofs[0]
            .verify_p2pk()
            .expect("dispute 2-of-3 daemon+seller sweep must verify");

        // 3. Post-locktime seller refund (seller alone — key is in BOTH pubkeys AND refund_keys!)
        let refund = make_escrow_proof(past_locktime);
        let mut proofs = vec![refund];
        assert!(presign_p2pk_proofs_dedup(&mut proofs, std::slice::from_ref(&seller_sk)).unwrap());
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
        assert!(presign_p2pk_proofs_dedup(&mut proofs, std::slice::from_ref(&seller_sk)).unwrap());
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
        presign_and_verify_expired_htlc_proofs(&mut expired, std::slice::from_ref(&refund_sk), &[], now)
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
            .dispatch(CashuWorkerRequest::ReleaseOrphanedMintQuoteReservations { mint_url: None })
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

    #[test]
    fn presign_p2pk_defers_for_p2bk_htlc_sigall_and_mixed_batches() {
        let buyer_sk = CdkSecretKey::generate();
        let seller_sk = CdkSecretKey::generate();
        let daemon_sk = CdkSecretKey::generate();
        let eph_sk = CdkSecretKey::generate();
        let ks = Id::from_str("009a1f293253e41e").unwrap();
        let preimage = "ab".repeat(32);

        let make_overlapping_escrow = |sig_flag: SigFlag| -> Proof {
            let cond = SpendingConditions::new_p2pk(
                buyer_sk.public_key(),
                Some(Conditions {
                    locktime: Some(4_102_444_800),
                    pubkeys: Some(vec![seller_sk.public_key(), daemon_sk.public_key()]),
                    refund_keys: Some(vec![seller_sk.public_key()]),
                    num_sigs: Some(2),
                    sig_flag,
                    num_sigs_refund: Some(1),
                }),
            );
            Proof::new(
                Amount::from(100),
                ks,
                Secret::try_from(cond).unwrap(),
                CdkSecretKey::generate().public_key(),
            )
        };

        // 1. P2BK proof (even if pubkeys overlap) must return Ok(false) and leave witness None.
        let mut p2bk_proof = make_overlapping_escrow(SigFlag::SigInputs);
        p2bk_proof.p2pk_e = Some(eph_sk.public_key());
        let mut batch = vec![p2bk_proof.clone()];
        assert!(!presign_p2pk_proofs_dedup(&mut batch, std::slice::from_ref(&seller_sk)).unwrap());
        assert!(batch[0].witness.is_none());

        // 2. Kind::HTLC (SigInputs with receiver pubkey) must return Ok(false).
        let htlc_sig_inputs = Proof::new(
            Amount::from(100),
            ks,
            Secret::try_from(
                SpendingConditions::new_htlc(
                    preimage.clone(),
                    Some(Conditions {
                        locktime: Some(4_102_444_800),
                        pubkeys: Some(vec![seller_sk.public_key()]),
                        refund_keys: Some(vec![seller_sk.public_key()]),
                        num_sigs: Some(1),
                        sig_flag: SigFlag::SigInputs,
                        num_sigs_refund: Some(1),
                    }),
                )
                .unwrap(),
            )
            .unwrap(),
            CdkSecretKey::generate().public_key(),
        );
        let mut batch = vec![htlc_sig_inputs.clone()];
        assert!(!presign_p2pk_proofs_dedup(&mut batch, std::slice::from_ref(&seller_sk)).unwrap());
        assert!(batch[0].witness.is_none());

        // 3. Kind::HTLC (SigAll) must return Ok(false).
        let htlc_sig_all = Proof::new(
            Amount::from(100),
            ks,
            Secret::try_from(
                SpendingConditions::new_htlc(
                    preimage,
                    Some(Conditions {
                        locktime: None,
                        pubkeys: Some(vec![seller_sk.public_key()]),
                        refund_keys: None,
                        num_sigs: Some(1),
                        sig_flag: SigFlag::SigAll,
                        num_sigs_refund: None,
                    }),
                )
                .unwrap(),
            )
            .unwrap(),
            CdkSecretKey::generate().public_key(),
        );
        let mut batch = vec![htlc_sig_all];
        assert!(!presign_p2pk_proofs_dedup(&mut batch, std::slice::from_ref(&seller_sk)).unwrap());
        assert!(batch[0].witness.is_none());

        // 4. Kind::P2PK with SigFlag::SigAll (even overlapping) must return Ok(false).
        let mut batch = vec![make_overlapping_escrow(SigFlag::SigAll)];
        assert!(!presign_p2pk_proofs_dedup(&mut batch, std::slice::from_ref(&seller_sk)).unwrap());
        assert!(batch[0].witness.is_none());

        // 5. Plain non-overlapping P2PK SigInputs must return Ok(false) (defers cleanly to CDK).
        let plain_p2pk = Proof::new(
            Amount::from(100),
            ks,
            Secret::try_from(SpendingConditions::new_p2pk(seller_sk.public_key(), None)).unwrap(),
            CdkSecretKey::generate().public_key(),
        );
        let mut batch = vec![plain_p2pk];
        assert!(!presign_p2pk_proofs_dedup(&mut batch, std::slice::from_ref(&seller_sk)).unwrap());
        assert!(batch[0].witness.is_none());

        // 6. Mixed batch (overlapping P2PK + P2BK) must return Ok(false) without mutating any witness.
        let mut mixed_p2bk = vec![make_overlapping_escrow(SigFlag::SigInputs), p2bk_proof];
        assert!(!presign_p2pk_proofs_dedup(&mut mixed_p2bk, std::slice::from_ref(&seller_sk)).unwrap());
        assert!(mixed_p2bk[0].witness.is_none());
        assert!(mixed_p2bk[1].witness.is_none());

        // 7. Mixed batch (overlapping P2PK + HTLC) must return Ok(false) without mutating any witness.
        let mut mixed_htlc = vec![make_overlapping_escrow(SigFlag::SigInputs), htlc_sig_inputs];
        assert!(!presign_p2pk_proofs_dedup(&mut mixed_htlc, std::slice::from_ref(&seller_sk)).unwrap());
        assert!(mixed_htlc[0].witness.is_none());
        assert!(mixed_htlc[1].witness.is_none());

        // 8. Pure overlapping 2-of-3 escrow P2PK SigInputs returns Ok(true) and verifies.
        let mut escrow = vec![make_overlapping_escrow(SigFlag::SigInputs)];
        assert!(presign_p2pk_proofs_dedup(&mut escrow, &[buyer_sk, seller_sk]).unwrap());
        assert_eq!(escrow[0].witness.as_ref().unwrap().signatures().unwrap().len(), 2);
        escrow[0]
            .verify_p2pk()
            .expect("overlapping 2-of-3 escrow must verify");
    }

    #[test]
    fn extract_p2pk_lock_preview_supports_p2bk_parity_multisig_and_htlc_slots() {
        let find_key_with_parity = |want_even: bool| -> CdkSecretKey {
            for b in 1u8..=255 {
                let mut raw = [0u8; 32];
                raw[31] = b;
                raw[0] = 0x42;
                let sk = CdkSecretKey::from_slice(&raw).unwrap();
                let is_even = sk.public_key().to_bytes()[0] == 0x02;
                if is_even == want_even {
                    return sk;
                }
            }
            panic!("failed to find secp256k1 key with parity even={want_even}");
        };
        let even_target_pk = |sk: &CdkSecretKey| -> CdkPublicKey {
            let xonly = sk.public_key().x_only_public_key();
            CdkPublicKey::from_hex(format!("02{}", hex::encode(xonly.serialize()))).unwrap()
        };

        let sk_even = find_key_with_parity(true);
        let sk_odd = find_key_with_parity(false);
        let other_sk = CdkSecretKey::generate();
        let wrong_sk = CdkSecretKey::generate();
        let eph_sk = CdkSecretKey::generate();

        // 1. Even-parity sk locked to 02<x> via P2BK slot 0
        let target_even = even_target_pk(&sk_even);
        let r0_even = cdk::nuts::nut28::ecdh_kdf(&eph_sk, &target_even, 0).unwrap();
        let blinded_even = cdk::nuts::nut28::blind_public_key(&target_even, &r0_even).unwrap();
        let sec_even = Secret::try_from(SpendingConditions::new_p2pk(blinded_even, None)).unwrap();
        let preview = extract_p2pk_lock_preview(
            &[(&sec_even, Some(eph_sk.public_key()))],
            &[],
            &[sk_even.to_secret_hex()],
        )
        .expect("even P2BK preview");
        assert!(preview.is_p2bk);
        assert!(preview.is_ours);
        let preview_wrong = extract_p2pk_lock_preview(
            &[(&sec_even, Some(eph_sk.public_key()))],
            &[],
            &[wrong_sk.to_secret_hex()],
        )
        .expect("wrong key preview");
        assert!(!preview_wrong.is_ours);

        // 2. Odd-parity sk locked to 02<x> via P2BK slot 0 (Nostr/NIP-61 x-only parity case)
        let target_odd = even_target_pk(&sk_odd);
        assert_ne!(sk_odd.public_key(), target_odd);
        let r0_odd = cdk::nuts::nut28::ecdh_kdf(&eph_sk, &target_odd, 0).unwrap();
        let blinded_odd = cdk::nuts::nut28::blind_public_key(&target_odd, &r0_odd).unwrap();
        let sec_odd = Secret::try_from(SpendingConditions::new_p2pk(blinded_odd, None)).unwrap();
        let preview_odd = extract_p2pk_lock_preview(
            &[(&sec_odd, Some(eph_sk.public_key()))],
            &[],
            &[sk_odd.to_secret_hex()],
        )
        .expect("odd P2BK preview");
        assert!(preview_odd.is_p2bk);
        assert!(
            preview_odd.is_ours,
            "odd-parity secret key locked to 02<x> must be recognized via derive_signing_key_bip340"
        );

        // 3. P2BK 2-of-2 multisig where our key is in slot 1 (conditions.pubkeys)
        let r0_other = cdk::nuts::nut28::ecdh_kdf(&eph_sk, &other_sk.public_key(), 0).unwrap();
        let blinded_slot0 =
            cdk::nuts::nut28::blind_public_key(&other_sk.public_key(), &r0_other).unwrap();
        let r1_odd = cdk::nuts::nut28::ecdh_kdf(&eph_sk, &target_odd, 1).unwrap();
        let blinded_slot1 = cdk::nuts::nut28::blind_public_key(&target_odd, &r1_odd).unwrap();
        let sec_multisig = Secret::try_from(SpendingConditions::new_p2pk(
            blinded_slot0,
            Some(Conditions {
                locktime: None,
                pubkeys: Some(vec![blinded_slot1]),
                refund_keys: None,
                num_sigs: Some(2),
                sig_flag: SigFlag::SigInputs,
                num_sigs_refund: None,
            }),
        ))
        .unwrap();
        let preview_ms = extract_p2pk_lock_preview(
            &[(&sec_multisig, Some(eph_sk.public_key()))],
            &[],
            &[sk_odd.to_secret_hex()],
        )
        .expect("multisig slot 1 P2BK preview");
        assert!(preview_ms.is_p2bk);
        assert!(preview_ms.is_ours);

        // 4. HTLC + P2BK where our key is in slot 1 (HTLC skips slot 0 hash)
        let preimage = "55".repeat(32);
        let sec_htlc = Secret::try_from(
            SpendingConditions::new_htlc(
                preimage,
                Some(Conditions {
                    locktime: Some(1_700_000_000),
                    pubkeys: Some(vec![blinded_slot1]),
                    refund_keys: None,
                    num_sigs: Some(1),
                    sig_flag: SigFlag::SigInputs,
                    num_sigs_refund: None,
                }),
            )
            .unwrap(),
        )
        .unwrap();
        let preview_htlc = extract_p2pk_lock_preview(
            &[(&sec_htlc, Some(eph_sk.public_key()))],
            &[],
            &[sk_odd.to_secret_hex()],
        )
        .expect("HTLC+P2BK slot 1 preview");
        assert!(preview_htlc.is_p2bk);
        assert!(preview_htlc.is_ours);
        let preview_htlc_wrong = extract_p2pk_lock_preview(
            &[(&sec_htlc, Some(eph_sk.public_key()))],
            &[],
            &[wrong_sk.to_secret_hex()],
        )
        .expect("HTLC+P2BK wrong key preview");
        assert!(!preview_htlc_wrong.is_ours);
    }

    #[cfg(feature = "native")]
    #[tokio::test]
    async fn expired_htlc_refund_wal_stages_pending_and_never_strands_unspent() {
        use cdk_common::wallet::TransactionId;

        let dir = std::env::temp_dir().join(format!(
            "nostrblue-host-c3-wal-{}",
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
                seed_hex: "33".repeat(64),
                account_pubkey_hex: Some("dd".repeat(32)),
                seed_tag: Some("htlc0001".into()),
                initial_mints: Vec::new(),
                proxy_url: None,
                data_dir: Some(dir_str),
                legacy_claimed_on_host: false,
                legacy_per_account_claimed_on_host: false,
            })
            .await;
        assert!(matches!(init, CashuWorkerOutcome::Ok { .. }), "{init:?}");

        let mint_sk = CdkSecretKey::generate();
        let mut key_map = std::collections::BTreeMap::new();
        key_map.insert(Amount::from(1), mint_sk.public_key());
        key_map.insert(Amount::from(2), CdkSecretKey::generate().public_key());
        key_map.insert(Amount::from(4), CdkSecretKey::generate().public_key());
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

        // Build an expired HTLC proof with P2BK-blinded refund key at slot 1.
        let refund_sk = CdkSecretKey::generate();
        let eph_sk = CdkSecretKey::generate();
        let r1 = cdk::nuts::nut28::ecdh_kdf(&eph_sk, &refund_sk.public_key(), 1).unwrap();
        let blinded_refund =
            cdk::nuts::nut28::blind_public_key(&refund_sk.public_key(), &r1).unwrap();
        let past = crate::now_secs().saturating_sub(3600);
        let htlc_cond = SpendingConditions::new_htlc(
            "77".repeat(32),
            Some(Conditions {
                locktime: Some(past),
                pubkeys: None,
                refund_keys: Some(vec![blinded_refund]),
                num_sigs: None,
                sig_flag: SigFlag::SigInputs,
                num_sigs_refund: Some(1),
            }),
        )
        .unwrap();
        let mut htlc_proof = Proof::new(
            Amount::from(4),
            ks_id,
            Secret::try_from(htlc_cond).unwrap(),
            CdkSecretKey::generate().public_key(),
        );
        htlc_proof.p2pk_e = Some(eph_sk.public_key());
        let input_y = htlc_proof.y().unwrap();
        let token = Token::new(
            mint_url.clone(),
            vec![htlc_proof],
            Some("expired htlc".into()),
            CurrencyUnit::Sat,
        );

        let out = host
            .dispatch(CashuWorkerRequest::ReceiveToken {
                token_str: token.to_string(),
                signing_keys_hex: vec![refund_sk.to_secret_hex()],
                preimages: Vec::new(),
                verify_dleq: false,
            })
            .await;
        assert!(
            matches!(out, CashuWorkerOutcome::Err { .. }),
            "closed port swap must fail: {out:?}"
        );

        // Foreign HTLC proof MUST NEVER be staged as State::Unspent.
        let unspent = db
            .get_proofs(None, None, Some(vec![State::Unspent]), None)
            .await
            .unwrap();
        assert!(unspent.is_empty(), "foreign proof must never be State::Unspent");

        let stored = db.get_proofs_by_ys(vec![input_y]).await.unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].state, State::Pending);
        assert!(stored[0].used_by_operation.is_some());
        assert!(
            stored[0].proof.p2pk_e.is_none(),
            "p2pk_e must be stripped before staging/swapping"
        );
        assert!(stored[0].proof.dleq.is_none());

        let sagas = db.get_incomplete_sagas().await.unwrap();
        assert_eq!(sagas.len(), 1);
        assert_eq!(
            sagas[0].state,
            WalletSagaState::Receive(ReceiveSagaState::SwapRequested)
        );
        match &sagas[0].data {
            OperationData::Receive(data) => {
                assert_eq!(data.counter_start, Some(0));
                assert_eq!(data.counter_end, Some(1));
                assert_eq!(data.blinded_messages.as_ref().map(Vec::len), Some(1));
            }
            other => panic!("expected Receive operation data, got {other:?}"),
        }
        let tx = db
            .get_transaction(TransactionId::from_saga_id(sagas[0].id))
            .await
            .unwrap()
            .expect("pending receive transaction");
        assert_eq!(tx.status, TransactionStatus::Pending);

        // Re-submitting a proof already in State::Pending must fail closed before mutating localstore.
        let dup_out = host
            .dispatch(CashuWorkerRequest::ReceiveToken {
                token_str: token.to_string(),
                signing_keys_hex: vec![refund_sk.to_secret_hex()],
                preimages: Vec::new(),
                verify_dleq: false,
            })
            .await;
        assert!(matches!(dup_out, CashuWorkerOutcome::Err { .. }));
        assert_eq!(db.get_incomplete_sagas().await.unwrap().len(), 1);

        // Re-submitting a proof already in State::Reserved must also fail closed.
        let reserved_htlc = Proof::new(
            Amount::from(2),
            ks_id,
            Secret::try_from(
                SpendingConditions::new_htlc(
                    "88".repeat(32),
                    Some(Conditions {
                        locktime: Some(past),
                        pubkeys: None,
                        refund_keys: None,
                        num_sigs: None,
                        sig_flag: SigFlag::SigInputs,
                        num_sigs_refund: None,
                    }),
                )
                .unwrap(),
            )
            .unwrap(),
            CdkSecretKey::generate().public_key(),
        );
        let reserved_y = reserved_htlc.y().unwrap();
        let reserved_info = ProofInfo::new(
            reserved_htlc.clone(),
            mint_url.clone(),
            State::Reserved,
            CurrencyUnit::Sat,
        )
        .unwrap();
        db.update_proofs(vec![reserved_info], vec![]).await.unwrap();
        let reserved_token = Token::new(mint_url, vec![reserved_htlc], None, CurrencyUnit::Sat);
        let res_out = host
            .dispatch(CashuWorkerRequest::ReceiveToken {
                token_str: reserved_token.to_string(),
                signing_keys_hex: Vec::new(),
                preimages: Vec::new(),
                verify_dleq: false,
            })
            .await;
        assert!(matches!(res_out, CashuWorkerOutcome::Err { .. }));
        let still_reserved = db.get_proofs_by_ys(vec![reserved_y]).await.unwrap();
        assert_eq!(still_reserved.len(), 1);
        assert_eq!(still_reserved[0].state, State::Reserved);

        host.close_sync();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "native")]
    #[tokio::test]
    async fn expired_htlc_refund_ambiguous_error_then_saga_recovery_deletes_foreign_proof() {
        use std::io::{Read, Write};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!(
            "nostrblue-host-c3-recover-{}",
            uuid::Uuid::new_v4()
        ));
        let dir_str = dir.to_string_lossy().into_owned();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind mock mint");
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).expect("set nonblocking");
        let mint_url_str = format!("http://127.0.0.1:{port}");
        let mint_url: MintUrl = mint_url_str.parse().unwrap();

        let mint_sk = CdkSecretKey::generate();
        let mut key_map = std::collections::BTreeMap::new();
        key_map.insert(Amount::from(4), mint_sk.public_key());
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

        let refund_sk = CdkSecretKey::generate();
        let past = crate::now_secs().saturating_sub(3600);
        let htlc_cond = SpendingConditions::new_htlc(
            "99".repeat(32),
            Some(Conditions {
                locktime: Some(past),
                pubkeys: None,
                refund_keys: Some(vec![refund_sk.public_key()]),
                num_sigs: None,
                sig_flag: SigFlag::SigInputs,
                num_sigs_refund: Some(1),
            }),
        )
        .unwrap();
        let htlc_proof = Proof::new(
            Amount::from(4),
            ks_id,
            Secret::try_from(htlc_cond).unwrap(),
            CdkSecretKey::generate().public_key(),
        );
        let input_y = htlc_proof.y().unwrap();
        let checkstate_body = serde_json::to_string(&cdk::nuts::CheckStateResponse {
            states: vec![ProofState {
                y: input_y,
                state: State::Unspent,
                witness: None,
            }],
        })
        .unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);
        let server = std::thread::spawn(move || {
            while !stop_srv.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut buf = Vec::new();
                        let mut chunk = [0u8; 1024];
                        let mut header_end = None;
                        while header_end.is_none() {
                            match stream.read(&mut chunk) {
                                Ok(0) | Err(_) => break,
                                Ok(n) => {
                                    buf.extend_from_slice(&chunk[..n]);
                                    header_end = buf.windows(4).position(|w| w == b"\r\n\r\n");
                                }
                            }
                        }
                        let req_head = String::from_utf8_lossy(&buf);
                        let is_checkstate = req_head
                            .lines()
                            .next()
                            .is_some_and(|line| line.contains("/v1/checkstate"));
                        let resp = if is_checkstate {
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                checkstate_body.len(),
                                checkstate_body
                            )
                        } else {
                            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                                .to_string()
                        };
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.flush();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        let mut host = CashuEngineHost::new();
        let init = host
            .dispatch(CashuWorkerRequest::Init {
                seed_hex: "44".repeat(64),
                account_pubkey_hex: Some("ee".repeat(32)),
                seed_tag: Some("htlc0002".into()),
                initial_mints: Vec::new(),
                proxy_url: None,
                data_dir: Some(dir_str),
                legacy_claimed_on_host: false,
                legacy_per_account_claimed_on_host: false,
            })
            .await;
        assert!(matches!(init, CashuWorkerOutcome::Ok { .. }), "{init:?}");

        let db = host.require_localstore().expect("localstore").erased();
        db.add_mint(mint_url.clone(), Some(MintInfo::default()))
            .await
            .unwrap();
        db.add_mint_keysets(mint_url.clone(), vec![ks_info])
            .await
            .unwrap();
        db.add_keys(keyset).await.unwrap();

        let token = Token::new(mint_url, vec![htlc_proof], None, CurrencyUnit::Sat);
        let out = host
            .dispatch(CashuWorkerRequest::ReceiveToken {
                token_str: token.to_string(),
                signing_keys_hex: vec![refund_sk.to_secret_hex()],
                preimages: Vec::new(),
                verify_dleq: false,
            })
            .await;
        assert!(matches!(out, CashuWorkerOutcome::Err { .. }), "{out:?}");

        // Recovery must compensate via ReceiveSaga::RemovePendingProofs (deleting the
        // foreign pending proof rather than releasing it as State::Unspent).
        let rec = host
            .dispatch(CashuWorkerRequest::RecoverIncompleteSagas {
                mint_urls: vec![mint_url_str],
            })
            .await;
        match rec {
            CashuWorkerOutcome::Ok {
                response: CashuWorkerResponse::SagaRecovery { result },
            } => {
                assert_eq!(result.compensated, 1);
                assert_eq!(result.failed, 0);
            }
            other => panic!("expected SagaRecovery with compensated=1, got {other:?}"),
        }

        let remaining = db.get_proofs(None, None, None, None).await.unwrap();
        assert!(
            remaining.is_empty(),
            "foreign HTLC proof must be deleted by recovery, never left State::Unspent"
        );
        assert!(db.get_incomplete_sagas().await.unwrap().is_empty());

        stop.store(true, Ordering::Relaxed);
        let _ = server.join();
        host.close_sync();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "native")]
    #[tokio::test]
    async fn validate_swap_response_signatures_checks_count_amount_keyset_and_dleq() {
        let dir = std::env::temp_dir().join(format!(
            "nostrblue-host-c3-sigs-{}",
            uuid::Uuid::new_v4()
        ));
        let dir_str = dir.to_string_lossy().into_owned();
        let mint_url_str = "https://sig-check-mint.invalid".to_string();
        let mint_url: MintUrl = mint_url_str.parse().unwrap();

        let mut host = CashuEngineHost::new();
        let init = host
            .dispatch(CashuWorkerRequest::Init {
                seed_hex: "55".repeat(64),
                account_pubkey_hex: Some("ff".repeat(32)),
                seed_tag: Some("sigc0001".into()),
                initial_mints: Vec::new(),
                proxy_url: None,
                data_dir: Some(dir_str),
                legacy_claimed_on_host: false,
                legacy_per_account_claimed_on_host: false,
            })
            .await;
        assert!(matches!(init, CashuWorkerOutcome::Ok { .. }), "{init:?}");

        let mint_sk = CdkSecretKey::generate();
        let mut key_map = std::collections::BTreeMap::new();
        key_map.insert(Amount::from(2), mint_sk.public_key());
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
            .unwrap();
        db.add_mint_keysets(mint_url, vec![ks_info])
            .await
            .unwrap();
        db.add_keys(keyset).await.unwrap();

        let wallet = host
            .get_or_create_wallet(&mint_url_str, "sat")
            .await
            .unwrap();
        let (blinded_point, _r) = cdk::dhke::blind_message(b"test-secret", None).unwrap();
        let bm = BlindedMessage::new(Amount::from(2), ks_id, blinded_point);
        let c_ = cdk::dhke::sign_message(&mint_sk, &blinded_point).unwrap();
        let valid_sig = BlindSignature::new(Amount::from(2), c_, ks_id, &blinded_point, &mint_sk)
            .unwrap();

        // 1. Valid signature with DLEQ passes.
        assert!(
            validate_swap_response_signatures(&wallet, std::slice::from_ref(&valid_sig), std::slice::from_ref(&bm))
                .await
                .is_ok()
        );

        // 2. Valid signature without DLEQ passes (MissingDleqProof compatibility).
        let mut no_dleq = valid_sig.clone();
        no_dleq.dleq = None;
        assert!(
            validate_swap_response_signatures(&wallet, &[no_dleq], std::slice::from_ref(&bm))
                .await
                .is_ok()
        );

        // 3. Signature count mismatch fails.
        assert!(matches!(
            validate_swap_response_signatures(&wallet, &[], std::slice::from_ref(&bm)).await,
            Err(cdk::Error::InvalidMintResponse(_))
        ));

        // 4. Amount mismatch fails.
        let mut bad_amount = valid_sig.clone();
        bad_amount.amount = Amount::from(1);
        bad_amount.dleq = None;
        assert!(matches!(
            validate_swap_response_signatures(&wallet, &[bad_amount], std::slice::from_ref(&bm))
                .await,
            Err(cdk::Error::InvalidMintResponse(_))
        ));

        // 5. Keyset mismatch fails.
        let mut bad_ks = valid_sig.clone();
        bad_ks.keyset_id = Id::from_str("009a1f293253e41e").unwrap();
        bad_ks.dleq = None;
        assert!(matches!(
            validate_swap_response_signatures(&wallet, &[bad_ks], std::slice::from_ref(&bm)).await,
            Err(cdk::Error::InvalidMintResponse(_))
        ));

        // 6. Invalid DLEQ fails with CouldNotVerifyDleq.
        let mut bad_dleq = valid_sig;
        bad_dleq.dleq.as_mut().unwrap().e = CdkSecretKey::generate();
        assert!(matches!(
            validate_swap_response_signatures(&wallet, &[bad_dleq], &[bm]).await,
            Err(cdk::Error::CouldNotVerifyDleq)
        ));

        host.close_sync();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn find_keyset_collisions_detects_exact_and_nut13_u32_collisions() {
        const MOD: u64 = (1u64 << 31) - 1;
        let base_id = Id::from_str("009a1f293253e41e").unwrap();
        let base_bytes = base_id.to_bytes();
        let base_int = u64::from_be_bytes(base_bytes[..8].try_into().unwrap());
        let colliding_int = if base_int >= MOD {
            base_int - MOD
        } else {
            base_int + MOD
        };
        let u32_colliding_id = Id::from_bytes(&colliding_int.to_be_bytes()).unwrap();
        assert_ne!(base_id, u32_colliding_id);
        assert_eq!(u32::from(base_id), u32::from(u32_colliding_id));

        let unrelated_id = Id::from_str("00ad268c4d1f5826").unwrap();
        assert_ne!(u32::from(base_id), u32::from(unrelated_id));

        let known = vec![
            (base_id.to_string(), "https://mint-existing.example".to_string()),
            // Same-mint entry must NOT mask a collision against `mint-existing`
            // nor trigger a self-collision on its own unrelated keyset.
            (
                unrelated_id.to_string(),
                "https://MINT-NEW.example/".to_string(),
            ),
        ];

        // 1. Exact ID collision (even with uppercase hex) across distinct mints.
        let exact = find_keyset_collisions(
            "https://mint-new.example",
            &known,
            &[base_id.to_string().to_ascii_uppercase()],
        );
        assert_eq!(exact.len(), 1);
        assert_eq!(exact[0].1, "https://mint-existing.example");

        // 2. Distinct keyset ID colliding on NUT-13 truncated u32 across distinct mints.
        let truncated = find_keyset_collisions(
            "https://mint-new.example",
            &known,
            &[u32_colliding_id.to_string()],
        );
        assert_eq!(truncated.len(), 1);
        assert!(truncated[0].0.contains(&u32_colliding_id.to_string()));
        assert!(truncated[0].0.contains(&base_id.to_string()));
        assert_eq!(truncated[0].1, "https://mint-existing.example");

        // 3. Same mint's own keyset does not collide with itself.
        let same_mint = find_keyset_collisions(
            "https://mint-new.example",
            &known,
            &[unrelated_id.to_string()],
        );
        assert!(same_mint.is_empty());
    }

    #[test]
    fn mint_quote_pruning_keeps_unexpired_reusable_bolt12_and_onchain_quotes() {
        let now = 1_750_000_000u64;
        let mint_url: MintUrl = "https://mint.example".parse().unwrap();
        let make_quote = |method: PaymentMethod,
                          state: MintQuoteState,
                          expiry: u64,
                          paid: u64,
                          issued: u64| {
            let mut q = MintQuote::new(
                "q-test".to_string(),
                mint_url.clone(),
                method,
                Some(Amount::from(100)),
                CurrencyUnit::Sat,
                "req".to_string(),
                expiry,
                None,
            );
            q.state = state;
            q.amount_paid = Amount::from(paid);
            q.amount_issued = Amount::from(issued);
            q
        };

        // BOLT11: issued with no unminted balance -> prune; paid/unpaid -> keep
        assert!(is_mint_quote_completed_for_pruning(
            &make_quote(PaymentMethod::BOLT11, MintQuoteState::Issued, now + 600, 100, 100),
            now
        ));
        assert!(!is_mint_quote_completed_for_pruning(
            &make_quote(PaymentMethod::BOLT11, MintQuoteState::Paid, now + 600, 100, 0),
            now
        ));

        // BOLT12 & On-chain: unexpired (future expiry or 0 = no expiry) -> MUST KEEP even after first mint
        for method in [PaymentMethod::BOLT12, PaymentMethod::Known(KnownMethod::Onchain)] {
            assert!(!is_mint_quote_completed_for_pruning(
                &make_quote(method.clone(), MintQuoteState::Issued, now + 3600, 100, 100),
                now
            ));
            assert!(!is_mint_quote_completed_for_pruning(
                &make_quote(method.clone(), MintQuoteState::Issued, 0, 100, 100),
                now
            ));
            // Expired BUT still has unminted balance -> MUST KEEP so remaining sats can be minted
            assert!(!is_mint_quote_completed_for_pruning(
                &make_quote(method.clone(), MintQuoteState::Paid, now - 10, 200, 100),
                now
            ));
            // Expired AND fully issued -> safe to prune
            assert!(is_mint_quote_completed_for_pruning(
                &make_quote(method, MintQuoteState::Issued, now - 10, 100, 100),
                now
            ));
        }
    }

    #[test]
    fn spec_to_spending_conditions_normalizes_empty_key_vecs_to_none() {
        let pk = CdkSecretKey::generate().public_key();
        let future = crate::now_secs().saturating_add(3600);

        // 1. Standalone empty Some(vec![]) produces bare P2PK with no Conditions
        let bare_spec = CashuSpendingConditionsSpec {
            data_pubkey_hex: pk.to_hex(),
            locktime: None,
            pubkeys_hex: Some(Vec::new()),
            refund_keys_hex: Some(Vec::new()),
            num_sigs: None,
            sig_all: false,
            num_sigs_refund: None,
        };
        let bare_cond = spec_to_spending_conditions(&bare_spec).expect("empty vecs normalize");
        let bare_secret = cdk::nuts::nut10::Secret::try_from(
            Secret::try_from(bare_cond).expect("nut10 secret"),
        )
        .expect("parse nut10");
        assert!(
            bare_secret
                .secret_data()
                .tags()
                .is_none_or(|tags| tags.is_empty()),
            "empty pubkeys/refund vecs must not emit empty NUT-10 tags"
        );

        // 2. With locktime + empty Some(vec![]), Conditions succeeds without empty tags
        let locked_spec = CashuSpendingConditionsSpec {
            data_pubkey_hex: pk.to_hex(),
            locktime: Some(future),
            pubkeys_hex: Some(Vec::new()),
            refund_keys_hex: Some(Vec::new()),
            num_sigs: None,
            sig_all: false,
            num_sigs_refund: None,
        };
        let locked_cond =
            spec_to_spending_conditions(&locked_spec).expect("locked empty vecs normalize");
        let locked_secret = cdk::nuts::nut10::Secret::try_from(
            Secret::try_from(locked_cond).expect("nut10 secret"),
        )
        .expect("parse nut10");
        let tags = locked_secret
            .secret_data()
            .tags()
            .cloned()
            .unwrap_or_default();
        assert!(
            !tags.iter().any(|t| t.first().map(String::as_str) == Some("pubkeys")),
            "empty pubkeys tag must not be emitted: {tags:?}"
        );
        assert!(
            !tags.iter().any(|t| t.first().map(String::as_str) == Some("refund")),
            "empty refund tag must not be emitted: {tags:?}"
        );
    }

    #[cfg(feature = "native")]
    #[tokio::test]
    async fn release_orphaned_mint_quote_reservations_scopes_by_mint_and_preserves_active_sagas() {
        use cdk_common::wallet::{IssueSagaState, MintOperationData};

        let dir = std::env::temp_dir().join(format!(
            "nostrblue-host-h4-scope-{}",
            uuid::Uuid::new_v4()
        ));
        let dir_str = dir.to_string_lossy().into_owned();
        let mint_a: MintUrl = "https://mint-a.invalid".parse().unwrap();
        let mint_b: MintUrl = "https://mint-b.invalid".parse().unwrap();

        let mut host = CashuEngineHost::new();
        let init = host
            .dispatch(CashuWorkerRequest::Init {
                seed_hex: "66".repeat(64),
                account_pubkey_hex: Some("12".repeat(32)),
                seed_tag: Some("h4sc0001".into()),
                initial_mints: Vec::new(),
                proxy_url: None,
                data_dir: Some(dir_str),
                legacy_claimed_on_host: false,
                legacy_per_account_claimed_on_host: false,
            })
            .await;
        assert!(matches!(init, CashuWorkerOutcome::Ok { .. }), "{init:?}");

        let db = host.require_localstore().expect("localstore").erased();
        let op_a_orphan = uuid::Uuid::new_v4();
        let op_a_active = uuid::Uuid::new_v4();
        let op_b_orphan = uuid::Uuid::new_v4();

        let mut qa_orphan = MintQuote::new(
            "qa-orphan".into(),
            mint_a.clone(),
            PaymentMethod::BOLT11,
            Some(Amount::from(50)),
            CurrencyUnit::Sat,
            "lnbc50".into(),
            0,
            None,
        );
        qa_orphan.used_by_operation = Some(op_a_orphan.to_string());

        let mut qa_active = MintQuote::new(
            "qa-active".into(),
            mint_a.clone(),
            PaymentMethod::BOLT11,
            Some(Amount::from(60)),
            CurrencyUnit::Sat,
            "lnbc60".into(),
            0,
            None,
        );
        qa_active.used_by_operation = Some(op_a_active.to_string());

        let mut qb_orphan = MintQuote::new(
            "qb-orphan".into(),
            mint_b.clone(),
            PaymentMethod::BOLT11,
            Some(Amount::from(70)),
            CurrencyUnit::Sat,
            "lnbc70".into(),
            0,
            None,
        );
        qb_orphan.used_by_operation = Some(op_b_orphan.to_string());

        db.add_mint_quote(qa_orphan).await.unwrap();
        db.add_mint_quote(qa_active).await.unwrap();
        db.add_mint_quote(qb_orphan).await.unwrap();

        let active_saga = WalletSaga::new(
            op_a_active,
            WalletSagaState::Issue(IssueSagaState::SecretsPrepared),
            Amount::from(60),
            mint_a.clone(),
            CurrencyUnit::Sat,
            OperationData::Mint(MintOperationData::new_single(
                "qa-active".into(),
                Amount::from(60),
                None,
                None,
                None,
            )),
        );
        db.add_saga(active_saga).await.unwrap();

        // Release scoped strictly to mint_a (with trailing slash + uppercase to test normalization)
        let res = host
            .dispatch(CashuWorkerRequest::ReleaseOrphanedMintQuoteReservations {
                mint_url: Some("https://MINT-A.invalid/".into()),
            })
            .await;
        assert!(matches!(res, CashuWorkerOutcome::Ok { .. }), "{res:?}");

        assert_eq!(
            db.get_mint_quote("qa-orphan").await.unwrap().unwrap().used_by_operation,
            None,
            "orphaned reservation on targeted mint_a must be released"
        );
        assert_eq!(
            db.get_mint_quote("qa-active").await.unwrap().unwrap().used_by_operation,
            Some(op_a_active.to_string()),
            "active saga reservation on mint_a must remain protected"
        );
        assert_eq!(
            db.get_mint_quote("qb-orphan").await.unwrap().unwrap().used_by_operation,
            Some(op_b_orphan.to_string()),
            "reservation on unrelated mint_b must not be touched by mint_a-scoped release"
        );

        // Unscoped release clears mint_b's orphan while still preserving mint_a's active saga
        let res_all = host
            .dispatch(CashuWorkerRequest::ReleaseOrphanedMintQuoteReservations { mint_url: None })
            .await;
        assert!(matches!(res_all, CashuWorkerOutcome::Ok { .. }));
        assert_eq!(
            db.get_mint_quote("qb-orphan").await.unwrap().unwrap().used_by_operation,
            None
        );
        assert_eq!(
            db.get_mint_quote("qa-active").await.unwrap().unwrap().used_by_operation,
            Some(op_a_active.to_string())
        );

        host.close_sync();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "native")]
    #[tokio::test]
    async fn handle_recover_incomplete_sagas_unconditionally_releases_orphaned_reservations() {
        use cdk_common::wallet::{IssueSagaState, MintOperationData};

        let dir = std::env::temp_dir().join(format!(
            "nostrblue-host-p1-20-saga-release-{}",
            uuid::Uuid::new_v4()
        ));
        let dir_str = dir.to_string_lossy().into_owned();
        let mint_a: MintUrl = "https://mint-a.invalid".parse().unwrap();

        let mut host = CashuEngineHost::new();
        let init = host
            .dispatch(CashuWorkerRequest::Init {
                seed_hex: "67".repeat(64),
                account_pubkey_hex: Some("13".repeat(32)),
                seed_tag: Some("p1200001".into()),
                initial_mints: Vec::new(),
                proxy_url: None,
                data_dir: Some(dir_str),
                legacy_claimed_on_host: false,
                legacy_per_account_claimed_on_host: false,
            })
            .await;
        assert!(matches!(init, CashuWorkerOutcome::Ok { .. }), "{init:?}");

        let db = host.require_localstore().expect("localstore").erased();
        let op_orphan = uuid::Uuid::new_v4();
        let op_active = uuid::Uuid::new_v4();

        let mut q_orphan = MintQuote::new(
            "q-orphan-p120".into(),
            mint_a.clone(),
            PaymentMethod::BOLT11,
            Some(Amount::from(50)),
            CurrencyUnit::Sat,
            "lnbc50".into(),
            0,
            None,
        );
        q_orphan.used_by_operation = Some(op_orphan.to_string());

        let mut q_active = MintQuote::new(
            "q-active-p120".into(),
            mint_a.clone(),
            PaymentMethod::BOLT11,
            Some(Amount::from(60)),
            CurrencyUnit::Sat,
            "lnbc60".into(),
            0,
            None,
        );
        q_active.used_by_operation = Some(op_active.to_string());

        db.add_mint_quote(q_orphan).await.unwrap();
        db.add_mint_quote(q_active).await.unwrap();

        let active_saga = WalletSaga::new(
            op_active,
            WalletSagaState::Issue(IssueSagaState::SecretsPrepared),
            Amount::from(60),
            mint_a.clone(),
            CurrencyUnit::Sat,
            OperationData::Mint(MintOperationData::new_single(
                "q-active-p120".into(),
                Amount::from(60),
                None,
                None,
                None,
            )),
        );
        db.add_saga(active_saga).await.unwrap();

        // Dispatch RecoverIncompleteSagas with zero wallets loaded — orphan reservation must still be released.
        let outcome = host
            .dispatch(CashuWorkerRequest::RecoverIncompleteSagas {
                mint_urls: Vec::new(),
            })
            .await;
        assert!(matches!(outcome, CashuWorkerOutcome::Ok { .. }), "{outcome:?}");

        assert_eq!(
            db.get_mint_quote("q-orphan-p120")
                .await
                .unwrap()
                .unwrap()
                .used_by_operation,
            None,
            "handle_recover_incomplete_sagas must unconditionally release orphaned quote reservations"
        );
        assert_eq!(
            db.get_mint_quote("q-active-p120")
                .await
                .unwrap()
                .unwrap()
                .used_by_operation,
            Some(op_active.to_string()),
            "active saga quote reservation must remain protected"
        );

        host.close_sync();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "native")]
    #[tokio::test]
    async fn handle_sweep_escrow_token_rejects_mismatched_mint_non_sat_unit_and_wrong_amount_offline() {
        let mut host = CashuEngineHost::new();
        let ks = Id::from_str("009a1f293253e41e").unwrap();
        let trade_sk = CdkSecretKey::generate();
        let mint_a: MintUrl = "https://mint-a.invalid".parse().unwrap();
        let mint_b: MintUrl = "https://mint-b.invalid".parse().unwrap();
        let proof_100 = Proof::new(
            Amount::from(100),
            ks,
            Secret::new("escrow-sweep-test-secret"),
            CdkSecretKey::generate().public_key(),
        );

        let sat_tok = Token::new(mint_a.clone(), vec![proof_100.clone()], None, CurrencyUnit::Sat)
            .to_string();
        let usd_tok = Token::new(mint_a.clone(), vec![proof_100.clone()], None, CurrencyUnit::Usd)
            .to_string();
        let wrong_mint_tok =
            Token::new(mint_b, vec![proof_100], None, CurrencyUnit::Sat).to_string();

        // Missing authorized mint hint fails closed before touching repo/network.
        let missing_hint = host
            .handle_sweep_escrow_token(&sat_tok, &[], &trade_sk.to_secret_hex(), None, &[], Some(100))
            .await
            .unwrap_err();
        assert!(missing_hint.message.contains("Authorized trade Cashu mint URL"));

        // Non-sat unit fails closed.
        let non_sat = host
            .handle_sweep_escrow_token(
                &usd_tok,
                &[],
                &trade_sk.to_secret_hex(),
                Some("https://mint-a.invalid"),
                &[],
                Some(100),
            )
            .await
            .unwrap_err();
        assert!(non_sat.message.contains("explicitly use unit 'sat'"));

        // Mismatched mint fails closed.
        let bad_mint = host
            .handle_sweep_escrow_token(
                &wrong_mint_tok,
                &[],
                &trade_sk.to_secret_hex(),
                Some("https://mint-a.invalid"),
                &[],
                Some(100),
            )
            .await
            .unwrap_err();
        assert!(bad_mint.message.contains("does not match trade mint"));

        // Amount mismatch fails closed.
        let bad_amt = host
            .handle_sweep_escrow_token(
                &sat_tok,
                &[],
                &trade_sk.to_secret_hex(),
                Some("https://mint-a.invalid"),
                &[],
                Some(200),
            )
            .await
            .unwrap_err();
        assert!(bad_amt.message.contains("does not match expected order amount"));
    }

    #[cfg(feature = "native")]
    #[tokio::test]
    async fn check_mint_quote_status_triggers_nut20_key_search_for_keyless_local_quote() {
        use core::time::Duration;
        use std::io::{Read, Write};
        use std::sync::atomic::{AtomicBool, Ordering};

        let dir = std::env::temp_dir().join(format!(
            "nostrblue-host-m2-nut20-{}",
            uuid::Uuid::new_v4()
        ));
        let dir_str = dir.to_string_lossy().into_owned();

        let seed_bytes = [0x77u8; 64];
        let seed_hex = hex::encode(seed_bytes);
        let derived_sk = cdk::nuts::nut20::derive_quote_locking_keys(&seed_bytes, 0..1)
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        let derived_pk = derived_sk.public_key();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind mock mint");
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).expect("set nonblocking");
        let mint_url_str = format!("http://127.0.0.1:{port}");
        let mint_url: MintUrl = mint_url_str.parse().unwrap();

        let mut mint_info = MintInfo::default();
        mint_info.nuts.nut20.supported = true;
        let info_body = serde_json::to_string(&mint_info).unwrap();
        let quote_resp = cdk::nuts::MintQuoteBolt11Response {
            quote: "q-keyless-local".to_string(),
            request: "lnbc100n1ptest".to_string(),
            amount: Some(Amount::from(100)),
            unit: Some(CurrencyUnit::Sat),
            method: PaymentMethod::BOLT11,
            amount_paid: Amount::from(100),
            amount_issued: Amount::ZERO,
            updated_at: crate::now_secs(),
            state: MintQuoteState::Paid,
            expiry: Some(crate::now_secs().saturating_add(3600)),
            pubkey: Some(derived_pk),
        };
        let quote_body = serde_json::to_string(&quote_resp).unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);
        let server = std::thread::spawn(move || {
            while !stop_srv.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut buf = Vec::new();
                        let mut chunk = [0u8; 1024];
                        let mut header_end = None;
                        while header_end.is_none() {
                            match stream.read(&mut chunk) {
                                Ok(0) | Err(_) => break,
                                Ok(n) => {
                                    buf.extend_from_slice(&chunk[..n]);
                                    header_end = buf.windows(4).position(|w| w == b"\r\n\r\n");
                                }
                            }
                        }
                        let req_line = String::from_utf8_lossy(&buf)
                            .lines()
                            .next()
                            .unwrap_or("")
                            .to_string();
                        let body = if req_line.contains("/v1/info") {
                            info_body.as_str()
                        } else if req_line.contains("/v1/mint/quote/bolt11/q-keyless-local") {
                            quote_body.as_str()
                        } else {
                            "{}"
                        };
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.flush();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        let mut host = CashuEngineHost::new();
        let init = host
            .dispatch(CashuWorkerRequest::Init {
                seed_hex,
                account_pubkey_hex: Some("34".repeat(32)),
                seed_tag: Some("m2nut201".into()),
                initial_mints: Vec::new(),
                proxy_url: None,
                data_dir: Some(dir_str),
                legacy_claimed_on_host: false,
                legacy_per_account_claimed_on_host: false,
            })
            .await;
        assert!(matches!(init, CashuWorkerOutcome::Ok { .. }), "{init:?}");

        // Seed a local quote with secret_key: None and a NUT-20-capable MintInfo.
        let db = host.require_localstore().expect("localstore").erased();
        db.add_mint(mint_url.clone(), Some(mint_info)).await.unwrap();
        let local_quote = MintQuote::new(
            "q-keyless-local".into(),
            mint_url,
            PaymentMethod::BOLT11,
            Some(Amount::from(100)),
            CurrencyUnit::Sat,
            "lnbc100n1ptest".into(),
            crate::now_secs().saturating_add(3600),
            None,
        );
        db.add_mint_quote(local_quote).await.unwrap();

        let out = host
            .dispatch(CashuWorkerRequest::CheckMintQuoteStatus {
                mint_url: mint_url_str,
                quote_id: "q-keyless-local".into(),
                key_search_method: Some("bolt11".into()),
                unit: None,
            })
            .await;
        match out {
            CashuWorkerOutcome::Ok {
                response: CashuWorkerResponse::MintQuote { quote },
            } => {
                assert!(
                    quote.has_secret_key,
                    "NUT-20 key search must re-attach signing key to keyless local quote"
                );
                assert_eq!(quote.payment_method, "bolt11");
            }
            other => panic!("expected MintQuote with recovered secret key, got {other:?}"),
        }
        assert!(
            db.get_mint_quote("q-keyless-local")
                .await
                .unwrap()
                .unwrap()
                .secret_key
                .is_some(),
            "persisted local quote must retain recovered NUT-20 secret key"
        );

        stop.store(true, Ordering::Relaxed);
        let _ = server.join();
        host.close_sync();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "native")]
    #[tokio::test]
    async fn restore_wallet_proofs_reports_strictly_newly_discovered_unspent_sats() {
        use core::time::Duration;
        use std::io::{Read, Write};
        use std::sync::atomic::{AtomicBool, Ordering};

        let dir = std::env::temp_dir().join(format!(
            "nostrblue-host-m3-restore-{}",
            uuid::Uuid::new_v4()
        ));
        let dir_str = dir.to_string_lossy().into_owned();

        let seed_bytes = [0x88u8; 64];
        let seed_hex = hex::encode(seed_bytes);
        let mint_sk = CdkSecretKey::generate();
        let mut key_map = std::collections::BTreeMap::new();
        key_map.insert(Amount::from(8), mint_sk.public_key());
        let keys = cdk::nuts::Keys::new(key_map);
        let ks_id = Id::v1_from_keys(&keys);
        let keyset = cdk::nuts::KeySet {
            id: ks_id,
            unit: CurrencyUnit::Sat,
            active: Some(true),
            keys: keys.clone(),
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

        // Precompute NUT-13 counter 0 blinded message, mint signature, and unblinded proof.
        let pm0 = PreMintSecrets::restore_batch(ks_id, &seed_bytes, 0, 1).unwrap();
        let bm0 = pm0.blinded_messages()[0].clone();
        let c0_ = cdk::dhke::sign_message(&mint_sk, &bm0.blinded_secret).unwrap();
        let sig0 =
            BlindSignature::new(Amount::from(8), c0_, ks_id, &bm0.blinded_secret, &mint_sk)
                .unwrap();
        let proof0 = cdk::dhke::construct_proofs(
            vec![sig0.clone()],
            pm0.rs(),
            pm0.secrets(),
            &keys,
        )
        .unwrap()
        .remove(0);
        let proof0_y = proof0.y().unwrap();
        let bm0_b_hex = bm0.blinded_secret.to_hex();

        let keysets_body = serde_json::to_string(&cdk::nuts::KeysetResponse {
            keysets: vec![ks_info.clone()],
        })
        .unwrap();
        let keys_body = serde_json::to_string(&cdk::nuts::KeysResponse {
            keysets: vec![keyset.clone()],
        })
        .unwrap();
        let restore_hit_body = serde_json::to_string(&cdk::nuts::RestoreResponse {
            outputs: vec![bm0],
            signatures: vec![sig0],
        })
        .unwrap();
        let restore_empty_body = serde_json::to_string(&cdk::nuts::RestoreResponse {
            outputs: Vec::new(),
            signatures: Vec::new(),
        })
        .unwrap();
        let checkstate_body = serde_json::to_string(&cdk::nuts::CheckStateResponse {
            states: vec![ProofState {
                y: proof0_y,
                state: State::Unspent,
                witness: None,
            }],
        })
        .unwrap();
        let info_body = serde_json::to_string(&MintInfo::default()).unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind mock mint");
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).expect("set nonblocking");
        let mint_url_str = format!("http://127.0.0.1:{port}");
        let mint_url: MintUrl = mint_url_str.parse().unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);
        let server = std::thread::spawn(move || {
            while !stop_srv.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut buf = Vec::new();
                        let mut chunk = [0u8; 4096];
                        let mut header_end = None;
                        while header_end.is_none() {
                            match stream.read(&mut chunk) {
                                Ok(0) | Err(_) => break,
                                Ok(n) => {
                                    buf.extend_from_slice(&chunk[..n]);
                                    header_end = buf.windows(4).position(|w| w == b"\r\n\r\n");
                                }
                            }
                        }
                        if let Some(h_end) = header_end {
                            let header_str = String::from_utf8_lossy(&buf[..h_end]);
                            let content_len: usize = header_str
                                .lines()
                                .find_map(|line| {
                                    let (k, v) = line.split_once(':')?;
                                    k.trim()
                                        .eq_ignore_ascii_case("content-length")
                                        .then(|| v.trim().parse::<usize>().ok())?
                                })
                                .unwrap_or(0);
                            let total_needed = h_end + 4 + content_len;
                            while buf.len() < total_needed {
                                match stream.read(&mut chunk) {
                                    Ok(0) | Err(_) => break,
                                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                                }
                            }
                        }
                        let full = String::from_utf8_lossy(&buf);
                        let req_line = full.lines().next().unwrap_or("");
                        let body = if req_line.contains("/v1/restore") {
                            if full.contains(&bm0_b_hex) {
                                restore_hit_body.as_str()
                            } else {
                                restore_empty_body.as_str()
                            }
                        } else if req_line.contains("/v1/checkstate") {
                            checkstate_body.as_str()
                        } else if req_line.contains("/v1/keysets") {
                            keysets_body.as_str()
                        } else if req_line.contains("/v1/keys") {
                            keys_body.as_str()
                        } else {
                            info_body.as_str()
                        };
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.flush();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        let mut host = CashuEngineHost::new();
        let init = host
            .dispatch(CashuWorkerRequest::Init {
                seed_hex,
                account_pubkey_hex: Some("56".repeat(32)),
                seed_tag: Some("m3rest01".into()),
                initial_mints: Vec::new(),
                proxy_url: None,
                data_dir: Some(dir_str),
                legacy_claimed_on_host: false,
                legacy_per_account_claimed_on_host: false,
            })
            .await;
        assert!(matches!(init, CashuWorkerOutcome::Ok { .. }), "{init:?}");

        let db = host.require_localstore().expect("localstore").erased();
        db.add_mint(mint_url.clone(), Some(MintInfo::default()))
            .await
            .unwrap();
        db.add_mint_keysets(mint_url.clone(), vec![ks_info])
            .await
            .unwrap();
        db.add_keys(keyset).await.unwrap();

        // 1. Pre-seed proof0 as already Unspent locally -> Restore must report 0 newly restored sats.
        let pre_info =
            ProofInfo::new(proof0, mint_url.clone(), State::Unspent, CurrencyUnit::Sat).unwrap();
        db.update_proofs(vec![pre_info], vec![]).await.unwrap();

        let res_existing = host
            .dispatch(CashuWorkerRequest::RestoreWalletProofs {
                mint_url: mint_url_str.clone(),
            })
            .await;
        match res_existing {
            CashuWorkerOutcome::Ok {
                response: CashuWorkerResponse::MintRestore { result },
            } => {
                assert_eq!(
                    result.total_unspent_sats, 0,
                    "pre-existing proofs must not be misreported as newly restored"
                );
                assert!(result.restored_by_unit.is_empty());
                assert_eq!(result.total_scanned_unspent_sats, 8);
            }
            other => panic!("expected MintRestore with 0 newly restored sats, got {other:?}"),
        }

        // 2. Remove proof0 from localstore -> Restore now discovers it as newly restored (8 sats).
        db.update_proofs(vec![], vec![proof0_y]).await.unwrap();
        let res_new = host
            .dispatch(CashuWorkerRequest::RestoreWalletProofs {
                mint_url: mint_url_str,
            })
            .await;
        match res_new {
            CashuWorkerOutcome::Ok {
                response: CashuWorkerResponse::MintRestore { result },
            } => {
                assert_eq!(result.total_unspent_sats, 8);
                assert_eq!(result.restored_by_unit.len(), 1);
                assert_eq!(result.total_scanned_unspent_sats, 8);
            }
            other => panic!("expected MintRestore with 8 newly restored sats, got {other:?}"),
        }

        stop.store(true, Ordering::Relaxed);
        let _ = server.join();
        host.close_sync();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "native")]
    #[tokio::test]
    async fn estimate_send_fee_respects_include_fee_and_excludes_expired_keysets() {
        let dir = std::env::temp_dir().join(format!(
            "nostrblue-host-m6-fee-{}",
            uuid::Uuid::new_v4()
        ));
        let dir_str = dir.to_string_lossy().into_owned();
        let mint_url_str = "https://fee-estimate-mint.invalid".to_string();
        let mint_url: MintUrl = mint_url_str.parse().unwrap();

        let mut host = CashuEngineHost::new();
        let init = host
            .dispatch(CashuWorkerRequest::Init {
                seed_hex: "99".repeat(64),
                account_pubkey_hex: Some("78".repeat(32)),
                seed_tag: Some("m6fee001".into()),
                initial_mints: Vec::new(),
                proxy_url: None,
                data_dir: Some(dir_str),
                legacy_claimed_on_host: false,
                legacy_per_account_claimed_on_host: false,
            })
            .await;
        assert!(matches!(init, CashuWorkerOutcome::Ok { .. }), "{init:?}");

        let now = crate::now_secs();
        let build_ks = |fee_ppk: u64, final_expiry: Option<u64>| {
            let mut key_map = std::collections::BTreeMap::new();
            for pow in [1u64, 2, 4, 8, 16] {
                key_map.insert(Amount::from(pow), CdkSecretKey::generate().public_key());
            }
            let keys = cdk::nuts::Keys::new(key_map);
            let id = Id::v1_from_keys(&keys);
            let ks = cdk::nuts::KeySet {
                id,
                unit: CurrencyUnit::Sat,
                active: Some(true),
                keys,
                input_fee_ppk: fee_ppk,
                final_expiry,
            };
            let info = KeySetInfo {
                id,
                unit: CurrencyUnit::Sat,
                active: true,
                input_fee_ppk: fee_ppk,
                final_expiry,
            };
            (id, ks, info)
        };

        // Expired keyset has 0 fee (would be preferred if not filtered), active unexpired has 1000 ppk (1 sat/proof).
        let (_expired_id, expired_ks, expired_info) = build_ks(0, Some(now.saturating_sub(60)));
        let (live_id, live_ks, live_info) = build_ks(1000, Some(now.saturating_add(86_400)));

        let db = host.require_localstore().expect("localstore").erased();
        db.add_mint(mint_url.clone(), Some(MintInfo::default()))
            .await
            .unwrap();
        db.add_mint_keysets(mint_url, vec![expired_info, live_info])
            .await
            .unwrap();
        db.add_keys(expired_ks).await.unwrap();
        db.add_keys(live_ks).await.unwrap();

        let mk_dto = |amt: u64, sec: &str| CashuProofDto {
            id: live_id.to_string(),
            amount: amt,
            secret: sec.to_string(),
            c: CdkSecretKey::generate().public_key().to_hex(),
            witness: None,
            dleq: None,
            p2pk_e: None,
            state: CashuProofState::Unspent,
        };
        // Exact 8-sat proof + 16-sat proof on the 1000-ppk (1 sat/proof) active keyset.
        let proofs = vec![mk_dto(8, "s-8"), mk_dto(16, "s-16")];

        // 1. include_fee = false, exact 8-sat proof available -> no swap, 0 fee.
        let est_no_fee = host
            .dispatch(CashuWorkerRequest::EstimateSendFee {
                mint_url: mint_url_str.clone(),
                unit: "sat".into(),
                amount: 8,
                proofs: proofs.clone(),
                include_fee: false,
            })
            .await;
        assert!(
            matches!(
                est_no_fee,
                CashuWorkerOutcome::Ok {
                    response: CashuWorkerResponse::U64 { value: 0 }
                }
            ),
            "exact send with include_fee=false must estimate 0 fee, got {est_no_fee:?}"
        );

        // 2. include_fee = true, amount = 8 -> needs send_fee (>0 from live 1000-ppk keyset,
        //    proving expired 0-fee keyset was excluded) AND requires a swap.
        let est_with_fee = host
            .dispatch(CashuWorkerRequest::EstimateSendFee {
                mint_url: mint_url_str,
                unit: "sat".into(),
                amount: 8,
                proofs,
                include_fee: true,
            })
            .await;
        match est_with_fee {
            CashuWorkerOutcome::Ok {
                response: CashuWorkerResponse::U64 { value },
            } => {
                assert!(
                    value >= 2,
                    "include_fee=true on live 1000-ppk keyset must include send_fee (proving expired 0-fee keyset was excluded), got {value}"
                );
            }
            other => panic!("expected non-zero fee estimate, got {other:?}"),
        }

        host.close_sync();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn p2bk_slot_enforces_max_locking_slots_and_u8_bounds() {
        use cdk::nuts::nut10::Kind;

        assert_eq!(p2bk_slot(Kind::P2PK, 0).unwrap(), 0);
        assert_eq!(p2bk_slot(Kind::P2PK, 10).unwrap(), 10);
        assert_eq!(p2bk_slot(Kind::HTLC, 0).unwrap(), 1);
        assert_eq!(p2bk_slot(Kind::HTLC, 9).unwrap(), 10);

        for bad_idx in [11, 255, 256, usize::MAX] {
            assert!(
                p2bk_slot(Kind::P2PK, bad_idx).is_err(),
                "P2PK index {bad_idx} must fail MAX_LOCKING_SLOTS / u8 bounds"
            );
        }
        for bad_idx in [10, 254, 255, 256, usize::MAX] {
            assert!(
                p2bk_slot(Kind::HTLC, bad_idx).is_err(),
                "HTLC index {bad_idx} must fail MAX_LOCKING_SLOTS / u8 bounds"
            );
        }
    }

    #[test]
    fn expired_htlc_presign_rejects_p2bk_exceeding_max_locking_slots() {
        let now = crate::now_secs();
        let past = now.saturating_sub(3600);
        let ks = Id::from_str("009a1f293253e41e").unwrap();
        let refund_sk = CdkSecretKey::generate();
        let ephemeral_pk = CdkSecretKey::generate().public_key();

        // HTLC occupies slot 0 with the hash; 10 receiver pubkeys + 1 refund key = 12 slots (> MAX_LOCKING_SLOTS = 11).
        let mut pubkeys_tag = vec!["pubkeys".to_string()];
        for _ in 0..10 {
            pubkeys_tag.push(CdkSecretKey::generate().public_key().to_string());
        }
        let secret_json = serde_json::json!([
            "HTLC",
            {
                "nonce": "deadbeef",
                "data": "11".repeat(32),
                "tags": [
                    pubkeys_tag,
                    ["locktime", past.to_string()],
                    ["refund", refund_sk.public_key().to_string()],
                    ["n_sigs_refund", "1"],
                ]
            }
        ]);
        let secret = Secret::new(secret_json.to_string());
        let mut proof = Proof::new(
            Amount::from(64),
            ks,
            secret,
            CdkSecretKey::generate().public_key(),
        );
        proof.p2pk_e = Some(ephemeral_pk);

        let err = presign_and_verify_expired_htlc_proofs(
            &mut [proof],
            &[refund_sk],
            &[],
            now,
        )
        .unwrap_err();
        assert!(
            err.message.contains("maximum locking slots"),
            "expected MAX_LOCKING_SLOTS rejection, got: {}",
            err.message
        );
    }

    #[test]
    fn mint_info_to_dto_populates_methods_and_excludes_auth_unit() {
        let mut info = MintInfo::default();
        info.nuts.nut04.disabled = false;
        info.nuts.nut04.methods = vec![
            cdk::nuts::nut04::MintMethodSettings {
                method: PaymentMethod::BOLT11,
                unit: CurrencyUnit::Usd,
                method_name: None,
                min_amount: None,
                max_amount: None,
                options: None,
            },
            cdk::nuts::nut04::MintMethodSettings {
                method: PaymentMethod::BOLT11,
                unit: CurrencyUnit::Sat,
                method_name: None,
                min_amount: None,
                max_amount: None,
                options: None,
            },
            cdk::nuts::nut04::MintMethodSettings {
                method: PaymentMethod::BOLT11,
                unit: CurrencyUnit::Auth,
                method_name: None,
                min_amount: None,
                max_amount: None,
                options: None,
            },
        ];
        info.nuts.nut05.disabled = false;
        info.nuts.nut05.methods = vec![cdk::nuts::nut05::MeltMethodSettings {
            method: PaymentMethod::BOLT11,
            unit: CurrencyUnit::Eur,
            method_name: None,
            min_amount: None,
            max_amount: None,
            options: None,
        }];
        info.nuts.nut15.methods = vec![cdk::nuts::nut15::MppMethodSettings {
            method: PaymentMethod::BOLT11,
            unit: CurrencyUnit::Usd,
        }];

        let dto = mint_info_to_dto(info);
        assert_eq!(dto.supported_units, vec!["sat", "usd", "eur"]);
        assert!(dto.mint_methods.contains(&("bolt11".into(), "sat".into())));
        assert!(dto.mint_methods.contains(&("bolt11".into(), "usd".into())));
        assert!(!dto.mint_methods.iter().any(|(_, u)| u == "auth"));
        assert_eq!(dto.melt_methods, vec![("bolt11".into(), "eur".into())]);
        assert_eq!(dto.mpp_methods, vec![("bolt11".into(), "usd".into())]);
    }

    #[cfg(feature = "native")]
    #[tokio::test]
    async fn init_hydrates_non_sat_units_offline_and_resolves_quote_units() {
        let dir = std::env::temp_dir().join(format!(
            "nostrblue-host-multiunit-init-{}",
            uuid::Uuid::new_v4()
        ));
        let dir_str = dir.to_string_lossy().to_string();
        let seed_hex = "77".repeat(64);
        let mint_url_str = "https://offline-multiunit.mint.invalid".to_string();
        let mint_url = MintUrl::from_str(&mint_url_str).unwrap();
        let sat_ks = Id::from_str("009a1f293253e41e").unwrap();
        let usd_ks = Id::from_str("00ad268c4d1f5826").unwrap();
        let auth_ks = Id::from_str("0011223344556677").unwrap();

        // First boot: seed sat, usd, and auth proofs + USD mint quote + EUR melt quote in localstore.
        {
            let mut host = CashuEngineHost::new();
            let init = host
                .dispatch(CashuWorkerRequest::Init {
                    seed_hex: seed_hex.clone(),
                    account_pubkey_hex: Some("88".repeat(32)),
                    seed_tag: Some("multiunit01".into()),
                    initial_mints: vec![mint_url_str.clone()],
                    proxy_url: None,
                    data_dir: Some(dir_str.clone()),
                    legacy_claimed_on_host: false,
                    legacy_per_account_claimed_on_host: false,
                })
                .await;
            assert!(matches!(init, CashuWorkerOutcome::Ok { .. }), "{init:?}");

            let db = host.require_localstore().unwrap().erased();
            let mk_proof = |ks: Id, amt: u64, sec: &str, unit: CurrencyUnit| {
                let p = Proof::new(
                    Amount::from(amt),
                    ks,
                    Secret::new(sec.to_string()),
                    CdkSecretKey::generate().public_key(),
                );
                ProofInfo::new(p, mint_url.clone(), State::Unspent, unit).unwrap()
            };
            db.update_proofs(
                vec![
                    mk_proof(sat_ks, 250, "sat-proof-1", CurrencyUnit::Sat),
                    mk_proof(usd_ks, 1_250, "usd-proof-1", CurrencyUnit::Usd),
                    mk_proof(auth_ks, 1, "auth-proof-1", CurrencyUnit::Auth),
                ],
                vec![],
            )
            .await
            .unwrap();

            let usd_mint_quote = MintQuote::new(
                "q-usd-mint-1".into(),
                mint_url.clone(),
                PaymentMethod::BOLT11,
                Some(Amount::from(500)),
                CurrencyUnit::Usd,
                "lnbc500n1p...".into(),
                crate::now_secs().saturating_add(3600),
                None,
            );
            db.add_mint_quote(usd_mint_quote).await.unwrap();

            let eur_melt_quote = MeltQuote {
                id: "q-eur-melt-1".into(),
                mint_url: Some(mint_url.clone()),
                unit: CurrencyUnit::Eur,
                amount: Amount::from(300),
                request: "lnbc300n1p...".into(),
                fee_reserve: Amount::from(10),
                state: MeltQuoteState::Unpaid,
                expiry: crate::now_secs().saturating_add(3600),
                payment_proof: None,
                payment_method: PaymentMethod::BOLT11,
                used_by_operation: None,
                version: 0,
                fee_index: None,
                estimated_blocks: None,
            };
            db.add_melt_quote(eur_melt_quote).await.unwrap();
            host.close_sync();
        }

        // Second boot (offline, empty initial_mints): localstore hydration must restore sat + usd + eur
        // wallets without network I/O and exclude CurrencyUnit::Auth from monetary balances.
        let mut host = CashuEngineHost::new();
        let init2 = host
            .dispatch(CashuWorkerRequest::Init {
                seed_hex,
                account_pubkey_hex: Some("88".repeat(32)),
                seed_tag: Some("multiunit01".into()),
                initial_mints: Vec::new(),
                proxy_url: None,
                data_dir: Some(dir_str),
                legacy_claimed_on_host: false,
                legacy_per_account_claimed_on_host: false,
            })
            .await;
        assert!(matches!(init2, CashuWorkerOutcome::Ok { .. }), "{init2:?}");

        // GetBalances must remain strictly sat-only (250 sats, never 250 + 1250 = 1500!).
        match host.dispatch(CashuWorkerRequest::GetBalances).await {
            CashuWorkerOutcome::Ok {
                response: CashuWorkerResponse::Balances { balances },
            } => {
                assert_eq!(balances.len(), 1);
                assert_eq!(balances[0].1, 250);
            }
            other => panic!("expected sat-only Balances, got {other:?}"),
        }

        // GetBalancesByUnit must return both sat (250) and usd (1250), excluding auth.
        match host.dispatch(CashuWorkerRequest::GetBalancesByUnit).await {
            CashuWorkerOutcome::Ok {
                response: CashuWorkerResponse::UnitBalances { balances },
            } => {
                assert!(balances.iter().any(|(_, u, a)| u == "sat" && *a == 250));
                assert!(balances.iter().any(|(_, u, a)| u == "usd" && *a == 1_250));
                assert!(!balances.iter().any(|(_, u, _)| u == "auth"));
            }
            other => panic!("expected UnitBalances, got {other:?}"),
        }

        // Authoritative localstore quote unit resolution overrides missing or stale hints.
        assert_eq!(host.resolve_mint_quote_unit("q-usd-mint-1", None).await, "usd");
        assert_eq!(
            host.resolve_mint_quote_unit("q-usd-mint-1", Some("sat")).await,
            "usd"
        );
        assert_eq!(host.resolve_melt_quote_unit("q-eur-melt-1", None).await, "eur");
        assert_eq!(
            host.resolve_melt_quote_unit("q-eur-melt-1", Some("sat")).await,
            "eur"
        );

        // GetAllWalletsUnspentProofs excludes auth proofs.
        match host
            .dispatch(CashuWorkerRequest::GetAllWalletsUnspentProofs)
            .await
        {
            CashuWorkerOutcome::Ok {
                response: CashuWorkerResponse::AllWalletsProofs { wallets },
            } => {
                assert!(!wallets.iter().any(|(_, u, _)| u == "auth"));
                assert!(wallets
                    .iter()
                    .any(|(_, u, ps)| u == "usd" && ps.iter().map(|p| p.amount).sum::<u64>() == 1_250));
            }
            other => panic!("expected AllWalletsProofs, got {other:?}"),
        }

        host.close_sync();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn native_proxy_parses_socks5_and_onion_and_blocks_direct_ws() {
        let socks5h = parse_native_proxy_url("socks5h://127.0.0.1:9050")
            .expect("socks5h parses")
            .expect("non-empty");
        assert!(!socks5h.onion_only);
        assert_eq!(socks5h.url.scheme(), "socks5h");

        let socks5 = parse_native_proxy_url("socks5://127.0.0.1:9050")
            .expect("socks5 parses")
            .expect("non-empty");
        assert!(!socks5.onion_only);
        assert_eq!(socks5.url.scheme(), "socks5h");

        let onion = parse_native_proxy_url("onion://127.0.0.1:9050")
            .expect("onion parses")
            .expect("non-empty");
        assert!(onion.onion_only);
        assert_eq!(onion.url.scheme(), "socks5h");

        let http_default_port = parse_native_proxy_url("http://proxy.example")
            .expect("http default port parses")
            .expect("non-empty");
        assert!(!http_default_port.onion_only);

        assert!(parse_native_proxy_url("   ").expect("blank is None").is_none());
        assert!(parse_native_proxy_url("socks5h://missing-port").is_err());

        let clearnet_mint = MintUrl::from_str("https://mint.example.com").unwrap();
        let onion_mint = MintUrl::from_str("http://examplemintabcdef.onion").unwrap();
        for spec in [
            "socks5h://127.0.0.1:9050",
            "socks5://127.0.0.1:9050",
            "onion://127.0.0.1:9050",
            "http://127.0.0.1:8080",
        ] {
            read_only_mint_http_client(&clearnet_mint, Some(spec))
                .expect("read_only_mint_http_client must accept native proxy via reqwest");
            wallet_config_for_mint(&clearnet_mint, Some(spec))
                .expect("wallet_config_for_mint must accept native proxy via reqwest");
            wallet_config_for_mint(&onion_mint, Some(spec))
                .expect("wallet_config_for_mint must accept .onion mint with proxy");
        }

        let full_conn = ProxyHttpOnlyConnector {
            inner: HttpClient::with_proxy(
                clearnet_mint,
                socks5h.url,
                None,
                false,
            )
            .unwrap(),
            onion_only: false,
        };
        let ws_err = full_conn
            .connect_websocket("wss://mint.example.com/v1/ws", &[])
            .await
            .expect_err("full proxy must block direct WebSocket");
        assert!(matches!(ws_err, cdk_common::ws_client::WsError::NotSupported(_)));

        let onion_conn = ProxyHttpOnlyConnector {
            inner: HttpClient::with_proxy(
                onion_mint,
                onion.url,
                Some(ONION_HOST_MATCHER),
                false,
            )
            .unwrap(),
            onion_only: true,
        };
        for target in [
            "ws://examplemintabcdef.onion/v1/ws",
            "wss://examplemintabcdef.onion./v1/ws",
        ] {
            let err = onion_conn
                .connect_websocket(target, &[])
                .await
                .expect_err("onion_only proxy must block direct .onion WebSocket");
            assert!(matches!(err, cdk_common::ws_client::WsError::NotSupported(_)));
        }
        assert!(url_host_is_onion("ws://foo.onion/v1/ws"));
        assert!(url_host_is_onion("https://foo.ONION./v1/info"));
        assert!(!url_host_is_onion("https://mint.example.com/v1/info"));
        assert!(!url_host_is_onion("http://onion/v1/info"));
        assert!(!url_host_is_onion("http://.onion/v1/info"));

        // W1-P1-04: bypass `repo.fetch_mint_info` whenever a proxy override, configured
        // proxy (including `.onion`-only), or `.onion` target is present.
        assert!(should_bypass_repo_fetch_mint_info(
            Some("onion://127.0.0.1:9050"),
            None,
            "https://mint.example.com"
        ));
        assert!(should_bypass_repo_fetch_mint_info(
            None,
            Some("onion://127.0.0.1:9050"),
            "https://mint.example.com"
        ));
        assert!(should_bypass_repo_fetch_mint_info(
            None,
            Some("socks5h://127.0.0.1:9050"),
            "https://mint.example.com"
        ));
        assert!(should_bypass_repo_fetch_mint_info(
            None,
            None,
            "http://examplemintabcdef.onion"
        ));
        assert!(!should_bypass_repo_fetch_mint_info(
            None,
            None,
            "https://mint.example.com"
        ));

        // Fail closed on unproxied `.onion` read-only client creation (no clearnet DNS leak).
        let unproxied_onion = MintUrl::from_str("http://examplemintabcdef.onion").unwrap();
        assert!(
            read_only_mint_http_client(&unproxied_onion, None).is_err(),
            "read_only_mint_http_client must refuse unproxied .onion mint"
        );
        assert!(
            read_only_mint_http_client(&unproxied_onion, Some("onion://127.0.0.1:9050")).is_ok(),
            "read_only_mint_http_client must accept proxied .onion mint"
        );
    }
}
