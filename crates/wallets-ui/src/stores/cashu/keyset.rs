//! Keyset helpers and NUT-02 input fee computation.

use nostrblue_protocol::cashu_types::{
    CashuKeysetInfoDto, CashuWorkerRequest, CashuWorkerResponse,
};

/// Fetch keyset metadata for a mint via the Cashu engine.
pub async fn fetch_mint_keysets(
    mint_url: &str,
    read_only: bool,
    cache_only: bool,
) -> Result<Vec<CashuKeysetInfoDto>, String> {
    #[cfg(not(target_arch = "wasm32"))]
    let proxy_url = crate::stores::ui::settings_store::get_proxy_url();
    #[cfg(target_arch = "wasm32")]
    let proxy_url = None;

    match super::engine_client::call_cashu_engine_str(CashuWorkerRequest::FetchMintKeysets {
        mint_url: mint_url.to_string(),
        read_only,
        cache_only,
        proxy_url,
    })
    .await?
    {
        CashuWorkerResponse::Keysets { keysets } => Ok(keysets),
        other => Err(format!("Unexpected FetchMintKeysets response: {other:?}")),
    }
}

/// Compute the NUT-02 input fee in base units from per-proof `input_fee_ppk` values:
/// `ceil(sum(input_fee_ppk) / 1000)`.
pub fn nut02_fee_from_ppk(ppks: impl IntoIterator<Item = u64>) -> u64 {
    let total_ppk: u64 = ppks.into_iter().fold(0u64, |acc, v| acc.saturating_add(v));
    total_ppk.div_ceil(1000)
}

#[cfg(test)]
mod tests {
    use super::nut02_fee_from_ppk;

    #[test]
    fn nut02_fee_sums_ppk_before_div_ceil() {
        // 10 proofs at 100 ppk each = 1000 ppk -> ceil(1000 / 1000) = 1 sat (NOT 10 sats).
        assert_eq!(nut02_fee_from_ppk([100u64; 10]), 1);
        // 11 proofs at 100 ppk each = 1100 ppk -> ceil(1100 / 1000) = 2 sats.
        assert_eq!(nut02_fee_from_ppk([100u64; 11]), 2);
        // 0 ppk -> 0 sats.
        assert_eq!(nut02_fee_from_ppk([]), 0);
    }
}
