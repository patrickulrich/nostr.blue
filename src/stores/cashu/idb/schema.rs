pub(super) const DB_NAME: &str = "cashu_wallet_db";
pub(super) const DB_VERSION: u32 = 9;
/// Every object store of the wallet database, in creation order.
///
/// Version 9 (cdk 0.18) added namespaced derivation counters for P2PK
/// signing keys and NUT-20 quote keys. Purely additive — existing stores
/// are untouched, and a wallet that somehow never sees this store only
/// loses P2PK index monotonicity (self-healing via
/// `reserve_derivation_index`'s catch-up past the P2PK floor); ecash
/// secrets use the keyset counters above (schema since v8).
pub(super) const ALL_STORES: &[&str] = &[
    STORE_MINTS,
    STORE_KEYSETS,
    STORE_KEYSET_BY_ID,
    STORE_KEYS,
    STORE_MINT_QUOTES,
    STORE_MELT_QUOTES,
    STORE_PROOFS,
    STORE_TRANSACTIONS,
    STORE_KEYSET_COUNTERS,
    STORE_PENDING_EVENTS,
    STORE_SYNC_STATE,
    STORE_PENDING_SECRETS,
    STORE_IN_FLIGHT_MELTS,
    STORE_NUTZAP_SETTINGS,
    STORE_PENDING_NUTZAPS,
    STORE_PUBLISH_QUEUE,
    STORE_SAGAS,
    STORE_PROOF_RESERVATIONS,
    STORE_QUOTE_RESERVATIONS,
    STORE_KV,
    STORE_P2PK_KEYS,
    STORE_DERIVATION_COUNTERS,
];

/// Database name for the account with pubkey `pubkey_hex`: the shared name
/// plus the first 16 hex chars of the pubkey.
pub fn account_db_name(pubkey_hex: &str) -> String {
    pubkey_hex
        .get(..16)
        .filter(|prefix| prefix.len() == 16 && prefix.chars().all(|c| c.is_ascii_hexdigit()))
        .map(|prefix| format!("{DB_NAME}_{prefix}"))
        .unwrap_or_else(|| DB_NAME.to_string())
}

/// Seed-scoped database name: `cashu_wallet_db_<pk16>_<seed8>` for v2 wallets
/// (so NUT-13 counters start cleanly at 0 and the legacy DB stays intact for
/// crash-safe rollback), or `account_db_name` when `seed_tag` is `None`.
pub fn account_seed_db_name(pubkey_hex: &str, seed_tag: Option<&str>) -> String {
    let base = account_db_name(pubkey_hex);
    match seed_tag.filter(|t| t.len() == 8 && t.chars().all(|c| c.is_ascii_hexdigit())) {
        Some(tag) => format!("{base}_{tag}"),
        None => base,
    }
}

pub(super) const STORE_MINTS: &str = "mints";
pub(super) const STORE_KEYSETS: &str = "keysets";
pub(super) const STORE_KEYSET_BY_ID: &str = "keyset_by_id";
pub(super) const STORE_KEYS: &str = "keys";
pub(super) const STORE_MINT_QUOTES: &str = "mint_quotes";
pub(super) const STORE_MELT_QUOTES: &str = "melt_quotes";
pub(super) const STORE_PROOFS: &str = "proofs";
pub(super) const STORE_TRANSACTIONS: &str = "transactions";
pub(super) const STORE_KEYSET_COUNTERS: &str = "keyset_counters";
pub(super) const STORE_PENDING_EVENTS: &str = "pending_events";
pub(super) const STORE_SYNC_STATE: &str = "sync_state";
pub(super) const STORE_PENDING_SECRETS: &str = "pending_secrets";
pub(super) const STORE_IN_FLIGHT_MELTS: &str = "in_flight_melts";
pub(super) const STORE_NUTZAP_SETTINGS: &str = "nutzap_settings";
pub(super) const STORE_PENDING_NUTZAPS: &str = "pending_nutzaps";
pub(super) const STORE_PUBLISH_QUEUE: &str = "publish_queue";
pub(super) const STORE_SAGAS: &str = "sagas";
pub(super) const STORE_PROOF_RESERVATIONS: &str = "proof_reservations";
pub(super) const STORE_QUOTE_RESERVATIONS: &str = "quote_reservations";
pub(super) const STORE_KV: &str = "kv_store";
pub(super) const STORE_P2PK_KEYS: &str = "p2pk_keys";
pub(super) const STORE_DERIVATION_COUNTERS: &str = "derivation_counters";
