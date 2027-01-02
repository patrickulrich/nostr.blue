//! Dual-read union of app-level pending tracking and the Cashu engine's native ledger.
use super::engine_client;
use nostrblue_protocol::cashu_types::{CashuWorkerRequest, CashuWorkerResponse};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingOpKind {
    Mint,
    Melt,
    Send,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PendingSources(u8);

impl PendingSources {
    pub const SIGNALS: Self = Self(1 << 0);
    pub const ACTIVE_TX: Self = Self(1 << 1);
    pub const NATIVE: Self = Self(1 << 2);

    fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
    #[cfg(test)]
    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingOperation {
    pub mint_url: String,
    pub quote_id: Option<String>,
    pub kind: PendingOpKind,
    pub sources: PendingSources,
}

#[derive(Debug, Clone)]
pub struct SignalQuoteRef {
    pub mint_url: String,
    pub quote_id: String,
}

#[derive(Debug, Clone)]
pub struct ActiveTxRef {
    pub mint_url: String,
    pub quote_id: Option<String>,
    pub kind: PendingOpKind,
}

#[derive(Debug, Clone)]
pub struct NativeTxRef {
    pub mint_url: String,
    pub quote_id: Option<String>,
    pub direction_incoming: bool,
}

pub fn merge_pending_operations(
    mint_quote_signals: &[SignalQuoteRef],
    melt_quote_signals: &[SignalQuoteRef],
    active_txs: &[ActiveTxRef],
    native_txs: &[NativeTxRef],
) -> Vec<PendingOperation> {
    let mut merged: Vec<PendingOperation> = Vec::new();

    fn upsert_quote(
        merged: &mut Vec<PendingOperation>,
        mint_url: &str,
        quote_id: &str,
        kind: PendingOpKind,
        source: PendingSources,
    ) {
        let norm_mint = super::utils::normalize_mint_url(mint_url);
        if let Some(op) = merged
            .iter_mut()
            .find(|op| op.mint_url == norm_mint && op.quote_id.as_deref() == Some(quote_id))
        {
            op.sources = op.sources.union(source);
        } else {
            merged.push(PendingOperation {
                mint_url: norm_mint,
                quote_id: Some(quote_id.to_string()),
                kind,
                sources: source,
            });
        }
    }

    for r in mint_quote_signals {
        upsert_quote(
            &mut merged,
            &r.mint_url,
            &r.quote_id,
            PendingOpKind::Mint,
            PendingSources::SIGNALS,
        );
    }
    for r in melt_quote_signals {
        upsert_quote(
            &mut merged,
            &r.mint_url,
            &r.quote_id,
            PendingOpKind::Melt,
            PendingSources::SIGNALS,
        );
    }
    for tx in active_txs {
        match &tx.quote_id {
            Some(quote_id) => upsert_quote(
                &mut merged,
                &tx.mint_url,
                quote_id,
                tx.kind,
                PendingSources::ACTIVE_TX,
            ),
            None => merged.push(PendingOperation {
                mint_url: super::utils::normalize_mint_url(&tx.mint_url),
                quote_id: None,
                kind: tx.kind,
                sources: PendingSources::ACTIVE_TX,
            }),
        }
    }
    for tx in native_txs {
        let kind = match (&tx.quote_id, tx.direction_incoming) {
            (Some(_), true) => PendingOpKind::Mint,
            (Some(_), false) => PendingOpKind::Melt,
            (None, _) => PendingOpKind::Other,
        };
        match &tx.quote_id {
            Some(quote_id) => upsert_quote(
                &mut merged,
                &tx.mint_url,
                quote_id,
                kind,
                PendingSources::NATIVE,
            ),
            None => merged.push(PendingOperation {
                mint_url: super::utils::normalize_mint_url(&tx.mint_url),
                quote_id: None,
                kind,
                sources: PendingSources::NATIVE,
            }),
        }
    }

    merged
}

pub fn native_only_quote_ops(merged: &[PendingOperation]) -> Vec<&PendingOperation> {
    merged
        .iter()
        .filter(|op| {
            op.quote_id.is_some()
                && matches!(op.kind, PendingOpKind::Mint | PendingOpKind::Melt)
                && op.sources == PendingSources::NATIVE
        })
        .collect()
}

pub async fn collect_pending_operations() -> Vec<PendingOperation> {
    use super::signals::{IN_FLIGHT_MELT_REQUESTS, PENDING_MELT_QUOTES, PENDING_MINT_QUOTES};
    use super::types::{
        MeltQuoteInfo, MintQuoteInfo, PendingMeltQuotesStoreStoreExt,
        PendingMintQuotesStoreStoreExt,
    };
    use crate::stores::cashu::proofs::get_pending_transactions;
    use dioxus::prelude::ReadableExt;

    let mint_signals: Vec<SignalQuoteRef> = {
        let store = PENDING_MINT_QUOTES.resolve();
        let data = store.data();
        let quotes: Vec<MintQuoteInfo> = data.read().clone();
        quotes
            .into_iter()
            .map(|q| SignalQuoteRef {
                mint_url: q.mint_url,
                quote_id: q.quote_id,
            })
            .collect()
    };
    let melt_signals: Vec<SignalQuoteRef> = {
        let store = PENDING_MELT_QUOTES.resolve();
        let data = store.data();
        let quotes: Vec<MeltQuoteInfo> = data.read().clone();
        quotes
            .into_iter()
            .map(|q| SignalQuoteRef {
                mint_url: q.mint_url,
                quote_id: q.quote_id,
            })
            .collect()
    };

    let active_txs: Vec<ActiveTxRef> = get_pending_transactions()
        .into_iter()
        .map(|tx| ActiveTxRef {
            mint_url: tx.mint_url,
            quote_id: tx.quote_id,
            kind: match tx.tx_type {
                super::types::TransactionType::Topup => PendingOpKind::Mint,
                super::types::TransactionType::Transfer => PendingOpKind::Melt,
                super::types::TransactionType::Send => PendingOpKind::Send,
                _ => PendingOpKind::Other,
            },
        })
        .collect();

    let mut native_txs: Vec<NativeTxRef> = Vec::new();
    if crate::stores::cashu_cdk_bridge::is_wallet_engine_ready() {
        match engine_client::call_cashu_engine_str(
            CashuWorkerRequest::ListPendingNativeTransactions,
        )
        .await
        {
            Ok(CashuWorkerResponse::PendingNativeTxs { txs }) => {
                for tx in txs {
                    native_txs.push(NativeTxRef {
                        mint_url: tx.mint_url,
                        quote_id: tx.quote_id,
                        direction_incoming: tx.direction_incoming,
                    });
                }
            }
            Ok(_) => {}
            Err(e) => {
                log::warn!("Failed to list pending native transactions: {}", e);
            }
        }
    }

    let mut all_melt_signals = melt_signals;
    for r in IN_FLIGHT_MELT_REQUESTS.read().iter() {
        all_melt_signals.push(SignalQuoteRef {
            mint_url: r.mint_url.clone(),
            quote_id: r.quote_id.clone(),
        });
    }

    merge_pending_operations(&mint_signals, &all_melt_signals, &active_txs, &native_txs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sig(mint: &str, quote: &str) -> SignalQuoteRef {
        SignalQuoteRef {
            mint_url: mint.to_string(),
            quote_id: quote.to_string(),
        }
    }

    fn active(mint: &str, quote: Option<&str>, kind: PendingOpKind) -> ActiveTxRef {
        ActiveTxRef {
            mint_url: mint.to_string(),
            quote_id: quote.map(|q| q.to_string()),
            kind,
        }
    }

    fn native(mint: &str, quote: Option<&str>, incoming: bool) -> NativeTxRef {
        NativeTxRef {
            mint_url: mint.to_string(),
            quote_id: quote.map(|q| q.to_string()),
            direction_incoming: incoming,
        }
    }

    #[test]
    fn same_quote_across_all_three_surfaces_merges_into_one() {
        let merged = merge_pending_operations(
            &[sig("https://mint.a", "q1")],
            &[],
            &[active("https://mint.a", Some("q1"), PendingOpKind::Mint)],
            &[native("https://mint.a", Some("q1"), true)],
        );
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].kind, PendingOpKind::Mint);
        assert!(merged[0].sources.contains(PendingSources::SIGNALS));
        assert!(merged[0].sources.contains(PendingSources::ACTIVE_TX));
        assert!(merged[0].sources.contains(PendingSources::NATIVE));
        assert!(native_only_quote_ops(&merged).is_empty());
    }

    #[test]
    fn same_quote_id_on_different_mints_stays_separate() {
        let merged = merge_pending_operations(
            &[sig("https://mint.a", "shared")],
            &[],
            &[active("https://mint.b", Some("shared"), PendingOpKind::Mint)],
            &[],
        );
        assert_eq!(merged.len(), 2);
    }

    #[test]
    fn native_only_rows_survive_for_dual_read() {
        let merged = merge_pending_operations(
            &[],
            &[],
            &[],
            &[
                native("https://mint.a", Some("m1"), true),
                native("https://mint.a", Some("m2"), false),
            ],
        );
        assert_eq!(merged.len(), 2);
        let native_only = native_only_quote_ops(&merged);
        assert_eq!(native_only.len(), 2);
        assert!(matches!(native_only[0].kind, PendingOpKind::Mint));
        assert!(matches!(native_only[1].kind, PendingOpKind::Melt));
    }

    #[test]
    fn native_row_covered_by_signal_is_not_native_only() {
        let merged = merge_pending_operations(
            &[sig("https://mint.a", "q1")],
            &[],
            &[],
            &[native("https://mint.a", Some("q1"), true)],
        );
        assert!(native_only_quote_ops(&merged).is_empty());
    }

    #[test]
    fn kind_conflict_resolved_by_first_writer() {
        let merged = merge_pending_operations(
            &[sig("https://mint.a", "q9")],
            &[],
            &[],
            &[native("https://mint.a", Some("q9"), false)],
        );
        assert_eq!(merged.len(), 1);
        assert!(matches!(merged[0].kind, PendingOpKind::Mint));
        assert!(merged[0].sources.contains(PendingSources::NATIVE));
    }

    #[test]
    fn quote_less_rows_never_collapse() {
        let merged = merge_pending_operations(
            &[],
            &[],
            &[
                active("https://mint.a", None, PendingOpKind::Send),
                active("https://mint.a", None, PendingOpKind::Send),
            ],
            &[native("https://mint.a", None, false)],
        );
        assert_eq!(merged.len(), 3);
        assert!(merged.iter().all(|op| op.quote_id.is_none()));
    }

    #[test]
    fn signals_only_entries_keep_signal_source() {
        let merged = merge_pending_operations(
            &[],
            &[sig("https://mint.a", "melt-q")],
            &[],
            &[],
        );
        assert_eq!(merged.len(), 1);
        assert!(matches!(merged[0].kind, PendingOpKind::Melt));
        assert_eq!(merged[0].sources, PendingSources::SIGNALS);
        assert!(native_only_quote_ops(&merged).is_empty());
    }

    #[test]
    fn mint_url_normalization_deduplicates_trailing_slash_case_and_default_port() {
        let merged = merge_pending_operations(
            &[sig("https://mint.example/", "q-norm")],
            &[],
            &[active("https://mint.example:443/", Some("q-norm"), PendingOpKind::Mint)],
            &[native("https://MINT.EXAMPLE", Some("q-norm"), true)],
        );
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].mint_url, "https://mint.example");
        assert!(merged[0].sources.contains(PendingSources::SIGNALS));
        assert!(merged[0].sources.contains(PendingSources::ACTIVE_TX));
        assert!(merged[0].sources.contains(PendingSources::NATIVE));
        assert!(native_only_quote_ops(&merged).is_empty());

        // Quote-less rows also store normalized mint URLs
        let quoteless = merge_pending_operations(
            &[],
            &[],
            &[active("https://MINT.EXAMPLE/", None, PendingOpKind::Send)],
            &[native("https://MINT.EXAMPLE:443/", None, false)],
        );
        assert_eq!(quoteless.len(), 2);
        assert_eq!(quoteless[0].mint_url, "https://mint.example");
        assert_eq!(quoteless[1].mint_url, "https://mint.example");
    }
}
