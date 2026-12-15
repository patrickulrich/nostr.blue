#![allow(dead_code, unused_imports, unused_variables)]

use crate::stores::cashu::{PendingNostrEvent, SyncState};
use bitcoin::bip32::DerivationPath;
use cdk_common::common::ProofInfo;
use cdk_common::database::{self, WalletDatabase};
use cdk_common::mint_url::MintUrl;
use cdk_common::nuts::{
    CurrencyUnit, Id, KeySet, KeySetInfo, Keys, MintInfo, PublicKey as CashuPublicKey,
    SpendingConditions, State,
};
use cdk_common::wallet::{
    MeltQuote, MintQuote, Transaction, TransactionDirection, TransactionId,
};
use cdk_common::wallet::{P2PKSigningKey, WalletSaga};
use std::collections::HashMap;
/// Stub type for native targets - cannot be instantiated
#[derive(Clone, Debug)]
pub struct IndexedDbDatabase {
    _private: (),
}
unsafe impl Send for IndexedDbDatabase {}
unsafe impl Sync for IndexedDbDatabase {}
impl IndexedDbDatabase {
    fn make_error(msg: String) -> database::Error {
        database::Error::Database(Box::new(std::io::Error::other(msg)))
    }
    pub async fn new() -> Result<Self, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    pub async fn new_for_seed(_seed_tag: Option<&str>) -> Result<Self, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    pub async fn add_pending_event(
        &self,
        _event: &PendingNostrEvent,
    ) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    pub async fn remove_pending_event(&self, _event_id: &str) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    pub async fn get_all_pending_events(
        &self,
    ) -> Result<Vec<PendingNostrEvent>, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    pub async fn update_pending_event(
        &self,
        _event: &PendingNostrEvent,
    ) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    pub async fn load_sync_state(&self) -> Result<Option<SyncState>, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    pub async fn save_sync_state(&self, _state: &SyncState) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    pub async fn clear_sync_state(&self) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    pub async fn save_pending_mint_secrets(
        &self,
        _secrets: &std::collections::HashMap<String, u64>,
    ) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    pub async fn load_pending_mint_secrets(
        &self,
    ) -> Result<Option<std::collections::HashMap<String, u64>>, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    pub async fn clear_pending_mint_secrets(&self) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    pub async fn save_in_flight_melt_requests(
        &self,
        _requests: &[crate::stores::cashu::types::InFlightMeltRequest],
    ) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    pub async fn load_in_flight_melt_requests(
        &self,
    ) -> Result<Option<Vec<crate::stores::cashu::types::InFlightMeltRequest>>, database::Error>
    {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    pub async fn clear_in_flight_melt_requests(&self) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    pub async fn save_nutzap_settings(
        &self,
        _settings: &crate::stores::cashu::nutzap::NutzapInfo,
    ) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    pub async fn load_nutzap_settings(
        &self,
    ) -> Result<Option<crate::stores::cashu::nutzap::NutzapInfo>, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    pub async fn save_pending_nutzaps(
        &self,
        _nutzaps: &[crate::stores::cashu::nutzap::PendingNutzap],
    ) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    pub async fn load_pending_nutzaps(
        &self,
    ) -> Result<Option<Vec<crate::stores::cashu::nutzap::PendingNutzap>>, database::Error>
    {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
}
#[async_trait::async_trait]
impl WalletDatabase<database::Error> for IndexedDbDatabase {
    async fn add_mint(
        &self,
        _mint_url: MintUrl,
        _mint_info: Option<MintInfo>,
    ) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn remove_mint(&self, _mint_url: MintUrl) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn get_mint(&self, _mint_url: MintUrl) -> Result<Option<MintInfo>, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn get_mints(&self) -> Result<HashMap<MintUrl, Option<MintInfo>>, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn update_mint_url(
        &self,
        _old_mint_url: MintUrl,
        _new_mint_url: MintUrl,
    ) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn add_mint_keysets(
        &self,
        _mint_url: MintUrl,
        _keysets: Vec<KeySetInfo>,
    ) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn get_mint_keysets(
        &self,
        _mint_url: MintUrl,
    ) -> Result<Option<Vec<KeySetInfo>>, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn get_keyset_by_id(
        &self,
        _keyset_id: &Id,
    ) -> Result<Option<KeySetInfo>, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn add_mint_quote(&self, _quote: MintQuote) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn get_mint_quote(
        &self,
        _quote_id: &str,
    ) -> Result<Option<MintQuote>, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn get_mint_quotes(&self) -> Result<Vec<MintQuote>, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn remove_mint_quote(&self, _quote_id: &str) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn add_melt_quote(&self, _quote: MeltQuote) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn get_melt_quote(
        &self,
        _quote_id: &str,
    ) -> Result<Option<MeltQuote>, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn get_melt_quotes(&self) -> Result<Vec<MeltQuote>, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn remove_melt_quote(&self, _quote_id: &str) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn add_keys(&self, _keys: KeySet) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn get_keys(&self, _keyset_id: &Id) -> Result<Option<Keys>, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn remove_keys(&self, _keyset_id: &Id) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn increment_keyset_counter(
        &self,
        _keyset_id: &Id,
        _count: u32,
    ) -> Result<u32, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn increment_derivation_counter(
        &self,
        _namespace: &str,
        _count: u32,
    ) -> Result<u32, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn update_proofs(
        &self,
        _added: Vec<ProofInfo>,
        _removed_ys: Vec<CashuPublicKey>,
    ) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn get_proofs(
        &self,
        _mint_url: Option<MintUrl>,
        _unit: Option<CurrencyUnit>,
        _state: Option<Vec<State>>,
        _spending_conditions: Option<Vec<SpendingConditions>>,
    ) -> Result<Vec<ProofInfo>, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn update_proofs_state(
        &self,
        _ys: Vec<CashuPublicKey>,
        _state: State,
    ) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn add_transaction(&self, _transaction: Transaction) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn get_transaction(
        &self,
        _transaction_id: TransactionId,
    ) -> Result<Option<Transaction>, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn list_transactions(
        &self,
        _mint_url: Option<MintUrl>,
        _direction: Option<TransactionDirection>,
        _unit: Option<CurrencyUnit>,
    ) -> Result<Vec<Transaction>, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn remove_transaction(
        &self,
        _transaction_id: TransactionId,
    ) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn get_balance(
        &self,
        _mint_url: Option<MintUrl>,
        _unit: Option<CurrencyUnit>,
        _state: Option<Vec<State>>,
    ) -> Result<u64, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn get_unissued_mint_quotes(&self) -> Result<Vec<MintQuote>, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn get_proofs_by_ys(
        &self,
        _ys: Vec<CashuPublicKey>,
    ) -> Result<Vec<ProofInfo>, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn add_saga(&self, _saga: WalletSaga) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn get_saga(&self, _id: &uuid::Uuid) -> Result<Option<WalletSaga>, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn update_saga(&self, _saga: WalletSaga) -> Result<bool, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn delete_saga(&self, _id: &uuid::Uuid) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn get_incomplete_sagas(&self) -> Result<Vec<WalletSaga>, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn reserve_proofs(
        &self,
        _ys: Vec<CashuPublicKey>,
        _operation_id: &uuid::Uuid,
    ) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn release_proofs(&self, _operation_id: &uuid::Uuid) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn get_reserved_proofs(
        &self,
        _operation_id: &uuid::Uuid,
    ) -> Result<Vec<ProofInfo>, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn reserve_melt_quote(
        &self,
        _quote_id: &str,
        _operation_id: &uuid::Uuid,
    ) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn release_melt_quote(
        &self,
        _operation_id: &uuid::Uuid,
    ) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn reserve_mint_quote(
        &self,
        _quote_id: &str,
        _operation_id: &uuid::Uuid,
    ) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn release_mint_quote(
        &self,
        _operation_id: &uuid::Uuid,
    ) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn kv_read(
        &self,
        _primary_namespace: &str,
        _secondary_namespace: &str,
        _key: &str,
    ) -> Result<Option<Vec<u8>>, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn kv_list(
        &self,
        _primary_namespace: &str,
        _secondary_namespace: &str,
    ) -> Result<Vec<String>, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn kv_write(
        &self,
        _primary_namespace: &str,
        _secondary_namespace: &str,
        _key: &str,
        _value: &[u8],
    ) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn kv_remove(
        &self,
        _primary_namespace: &str,
        _secondary_namespace: &str,
        _key: &str,
    ) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn add_p2pk_key(
        &self,
        _pubkey: &CashuPublicKey,
        _derivation_path: DerivationPath,
        _derivation_index: u32,
    ) -> Result<(), database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn get_p2pk_key(
        &self,
        _pubkey: &CashuPublicKey,
    ) -> Result<Option<P2PKSigningKey>, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn list_p2pk_keys(&self) -> Result<Vec<P2PKSigningKey>, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
    async fn latest_p2pk(&self) -> Result<Option<P2PKSigningKey>, database::Error> {
        Err(Self::make_error(
            "IndexedDB is only available on wasm32 targets".to_string(),
        ))
    }
}
