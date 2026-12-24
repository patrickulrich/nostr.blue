//! Keyset helpers and NUT-02 input fee computation.

/// Fetch all of a wallet's keysets as `KeySetInfo`s.
///
/// cdk 0.18's `Wallet::keysets()` returns full `KeySet`s (keys included,
/// `active: Option<bool>`, keysets whose keys were never persisted are
/// dropped). Several call sites — notably `Token::proofs(&[KeySetInfo])` —
/// still consume plain infos, so centralize the conversion here.
pub(crate) async fn wallet_keyset_infos(
    wallet: &cdk::wallet::Wallet,
) -> Result<Vec<cdk::nuts::KeySetInfo>, cdk::Error> {
    wallet_keyset_infos_with_policy(wallet, cdk_common::wallet::KeysetLoadPolicy::CacheThenNetwork)
        .await
}

pub(crate) async fn wallet_keyset_infos_with_policy(
    wallet: &cdk::wallet::Wallet,
    policy: cdk_common::wallet::KeysetLoadPolicy,
) -> Result<Vec<cdk::nuts::KeySetInfo>, cdk::Error> {
    Ok(wallet
        .keysets(policy)
        .await?
        .into_iter()
        .map(|k| cdk::nuts::KeySetInfo {
            id: k.id,
            unit: k.unit,
            active: k.active.unwrap_or(false),
            input_fee_ppk: k.input_fee_ppk,
            final_expiry: k.final_expiry,
        })
        .collect())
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
