//! Multi-recipient NIP-BC On-Chain Zap Split Allocator (`OnchainZapSplitter`).
//!
//! Uses the exact largest-remainder (Hamilton) method so `sum(allocations) == total_sats`
//! with zero rounding drift while strictly enforcing script-aware dust floors:
//! - P2WPKH (`bc1q…`): `294` sats
//! - P2TR (`bc1p…`) / P2WSH / Silent Payment (`sp1…`): `330` sats
//! - Legacy P2PKH (`1…`) / P2SH (`3…`): `546` sats
//! - Conservative multi-output split floor (`CONSERVATIVE_SPLIT_DUST_FLOOR_SATS = 546` sats)

use std::str::FromStr;

use bitcoin::{Address, Network};
use serde::{Deserialize, Serialize};

use crate::silent_payments::decode_silent_payment_address;
use crate::tx::{dust_floor_for_script, DUST_P2PKH_SATS, DUST_P2TR_SATS, DUST_P2WPKH_SATS};
use crate::{BtcError, BtcResult};

/// Conservative safety floor applied to multi-recipient zap splits when `conservative_floor = true`.
pub const CONSERVATIVE_SPLIT_DUST_FLOOR_SATS: u64 = 546;

/// Script classification for a split recipient address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitAddressKind {
    P2wpkh,
    P2tr,
    P2wsh,
    P2pkh,
    P2sh,
    SilentPayment,
}

impl SplitAddressKind {
    pub const fn dust_floor_sats(self) -> u64 {
        match self {
            Self::P2wpkh => DUST_P2WPKH_SATS,
            Self::P2tr | Self::P2wsh | Self::SilentPayment => DUST_P2TR_SATS,
            Self::P2pkh | Self::P2sh => DUST_P2PKH_SATS,
        }
    }

    pub fn classify_address(addr: &str) -> BtcResult<Self> {
        let trimmed = addr.trim();
        if trimmed.to_ascii_lowercase().starts_with("sp1") {
            let _ = decode_silent_payment_address(trimmed)?;
            return Ok(Self::SilentPayment);
        }
        let parsed = Address::from_str(trimmed)
            .map_err(|e| BtcError::InvalidAddress(format!("invalid split address '{trimmed}': {e}")))?
            .require_network(Network::Bitcoin)
            .map_err(|e| BtcError::InvalidAddress(format!("non-mainnet split address: {e}")))?;
        let spk = parsed.script_pubkey();
        let kind = if spk.is_p2wpkh() {
            Self::P2wpkh
        } else if spk.is_p2tr() {
            Self::P2tr
        } else if spk.is_p2wsh() {
            Self::P2wsh
        } else if spk.is_p2pkh() {
            Self::P2pkh
        } else if spk.is_p2sh() {
            Self::P2sh
        } else {
            let _ = dust_floor_for_script(&spk);
            Self::P2pkh
        };
        Ok(kind)
    }
}

/// Recipient input to [`OnchainZapSplitter`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnchainZapSplitRecipient {
    pub pubkey_hex: String,
    pub address: String,
    pub weight: u64,
}

/// Single recipient share computed by [`OnchainZapSplitter`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OnchainZapSplitAllocation {
    pub recipient: OnchainZapSplitRecipient,
    pub address_kind: SplitAddressKind,
    pub dust_floor_sats: u64,
    pub amount_sats: u64,
    pub percentage: f64,
}

/// Final allocation plan for a multi-recipient on-chain Bitcoin zap.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OnchainZapSplitPlan {
    pub allocations: Vec<OnchainZapSplitAllocation>,
    pub total_sats: u64,
    /// Pubkeys of recipients pruned because their share fell below their dust floor.
    pub skipped_below_dust: Vec<String>,
}

/// Stateless Hamilton largest-remainder allocator for NIP-BC multi-recipient on-chain zaps.
pub struct OnchainZapSplitter;

fn hamilton_allocate(weights: &[u64], total_sats: u64) -> Vec<(u64, f64)> {
    let total_weight: u128 = weights.iter().map(|&w| u128::from(w)).sum();
    if weights.is_empty() || total_sats == 0 || total_weight == 0 {
        return Vec::new();
    }

    let mut items: Vec<(usize, u64, u128, f64)> = Vec::with_capacity(weights.len());
    let mut allocated: u64 = 0;

    for (idx, &w) in weights.iter().enumerate() {
        let num = u128::from(total_sats).saturating_mul(u128::from(w));
        let floor_sats = (num / total_weight) as u64;
        let rem = num % total_weight;
        let pct = (w as f64 / total_weight as f64) * 100.0;
        allocated = allocated.saturating_add(floor_sats);
        items.push((idx, floor_sats, rem, pct));
    }

    let leftover = total_sats.saturating_sub(allocated) as usize;
    if leftover > 0 {
        let mut order: Vec<usize> = (0..items.len()).collect();
        order.sort_by(|&a, &b| {
            items[b]
                .2
                .cmp(&items[a].2)
                .then_with(|| weights[b].cmp(&weights[a]))
                .then_with(|| a.cmp(&b))
        });
        for &slot in order.iter().take(leftover) {
            items[slot].1 = items[slot].1.saturating_add(1);
        }
    }

    items
        .into_iter()
        .map(|(_, sats, _, pct)| (sats, pct))
        .collect()
}

impl OnchainZapSplitter {
    /// Allocate `total_sats` across `recipients` strictly rejecting if ANY recipient's share
    /// falls below its effective dust floor (`script_floor`, or `max(script_floor, 546)` when
    /// `conservative_floor == true`).
    pub fn allocate_strict(
        recipients: &[OnchainZapSplitRecipient],
        total_sats: u64,
        conservative_floor: bool,
    ) -> BtcResult<OnchainZapSplitPlan> {
        if recipients.is_empty() {
            return Err(BtcError::InvalidArgument(
                "On-chain zap split requires at least one recipient".into(),
            ));
        }
        if total_sats == 0 {
            return Err(BtcError::InvalidArgument(
                "On-chain zap total_sats must be > 0".into(),
            ));
        }
        let mut kinds = Vec::with_capacity(recipients.len());
        let mut weights = Vec::with_capacity(recipients.len());
        for r in recipients {
            if r.weight == 0 {
                return Err(BtcError::InvalidArgument(
                    "Split recipient weight must be > 0".into(),
                ));
            }
            kinds.push(SplitAddressKind::classify_address(&r.address)?);
            weights.push(r.weight);
        }

        let shares = hamilton_allocate(&weights, total_sats);
        let mut allocations = Vec::with_capacity(recipients.len());

        for ((r, kind), (amount_sats, percentage)) in
            recipients.iter().zip(kinds).zip(shares)
        {
            let floor = if conservative_floor {
                kind.dust_floor_sats().max(CONSERVATIVE_SPLIT_DUST_FLOOR_SATS)
            } else {
                kind.dust_floor_sats()
            };
            if amount_sats < floor {
                return Err(BtcError::DustOutput {
                    amount_sats,
                    dust_floor_sats: floor,
                });
            }
            allocations.push(OnchainZapSplitAllocation {
                recipient: r.clone(),
                address_kind: kind,
                dust_floor_sats: floor,
                amount_sats,
                percentage,
            });
        }

        Ok(OnchainZapSplitPlan {
            allocations,
            total_sats,
            skipped_below_dust: Vec::new(),
        })
    }

    /// Allocate `total_sats` across `recipients`, iteratively dropping the smallest sub-dust
    /// recipient and reallocating the full `total_sats` across remaining recipients until
    /// every surviving output meets its dust floor.
    pub fn allocate_pruning_dust(
        recipients: &[OnchainZapSplitRecipient],
        total_sats: u64,
        conservative_floor: bool,
    ) -> BtcResult<OnchainZapSplitPlan> {
        if recipients.is_empty() {
            return Err(BtcError::InvalidArgument(
                "On-chain zap split requires at least one recipient".into(),
            ));
        }
        if total_sats == 0 {
            return Err(BtcError::InvalidArgument(
                "On-chain zap total_sats must be > 0".into(),
            ));
        }
        let mut active: Vec<(OnchainZapSplitRecipient, SplitAddressKind, u64)> = Vec::new();
        for r in recipients {
            if r.weight == 0 {
                continue;
            }
            let kind = SplitAddressKind::classify_address(&r.address)?;
            let floor = if conservative_floor {
                kind.dust_floor_sats().max(CONSERVATIVE_SPLIT_DUST_FLOOR_SATS)
            } else {
                kind.dust_floor_sats()
            };
            active.push((r.clone(), kind, floor));
        }
        if active.is_empty() {
            return Err(BtcError::InvalidArgument(
                "No positive-weight split recipients provided".into(),
            ));
        }

        let mut skipped = Vec::new();
        loop {
            let weights: Vec<u64> = active.iter().map(|(r, _, _)| r.weight).collect();
            let shares = hamilton_allocate(&weights, total_sats);
            let mut worst_sub_dust: Option<(usize, u64)> = None;
            for (idx, ((_, _, floor), &(sats, _))) in active.iter().zip(&shares).enumerate() {
                if sats < *floor {
                    match worst_sub_dust {
                        None => worst_sub_dust = Some((idx, sats)),
                        Some((_, prev_sats)) if sats < prev_sats => {
                            worst_sub_dust = Some((idx, sats))
                        }
                        _ => {}
                    }
                }
            }
            if let Some((drop_idx, _)) = worst_sub_dust {
                if active.len() == 1 {
                    let (_, _, floor) = &active[0];
                    return Err(BtcError::DustOutput {
                        amount_sats: total_sats,
                        dust_floor_sats: *floor,
                    });
                }
                let removed = active.remove(drop_idx);
                skipped.push(removed.0.pubkey_hex);
                continue;
            }

            let allocations = active
                .into_iter()
                .zip(shares)
                .map(|((recipient, address_kind, dust_floor_sats), (amount_sats, percentage))| {
                    OnchainZapSplitAllocation {
                        recipient,
                        address_kind,
                        dust_floor_sats,
                        amount_sats,
                        percentage,
                    }
                })
                .collect();

            return Ok(OnchainZapSplitPlan {
                allocations,
                total_sats,
                skipped_below_dust: skipped,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P2WPKH: &str = "bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu";
    const P2TR: &str = "bc1p2wsldez5mud2yam29q22wgfh9439spgduvct83k3pm50fcxa5dps59h4z5";
    const P2PKH: &str = "1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa";

    #[test]
    fn splitter_enforces_script_aware_and_conservative_dust_floors() {
        let recipients = vec![
            OnchainZapSplitRecipient {
                pubkey_hex: "aa".repeat(32),
                address: P2WPKH.to_string(),
                weight: 1,
            },
            OnchainZapSplitRecipient {
                pubkey_hex: "bb".repeat(32),
                address: P2TR.to_string(),
                weight: 1,
            },
            OnchainZapSplitRecipient {
                pubkey_hex: "cc".repeat(32),
                address: P2PKH.to_string(),
                weight: 1,
            },
        ];

        // 10_000 sats splits cleanly: 3334 + 3333 + 3333 == 10_000
        let plan = OnchainZapSplitter::allocate_strict(&recipients, 10_000, true).unwrap();
        let sum: u64 = plan.allocations.iter().map(|a| a.amount_sats).sum();
        assert_eq!(sum, 10_000);
        assert_eq!(plan.allocations[0].amount_sats, 3334);
        assert_eq!(plan.allocations[1].amount_sats, 3333);
        assert_eq!(plan.allocations[2].amount_sats, 3333);

        // 650 sats split 50/50 between P2WPKH (294) and P2TR (330):
        // 325 / 325 fails P2TR's 330-sat floor in strict mode!
        let two = vec![recipients[0].clone(), recipients[1].clone()];
        assert!(matches!(
            OnchainZapSplitter::allocate_strict(&two, 650, false),
            Err(BtcError::DustOutput {
                amount_sats: 325,
                dust_floor_sats: 330
            })
        ));
        // At 660 sats (330 / 330), non-conservative passes, conservative (546) fails!
        assert!(OnchainZapSplitter::allocate_strict(&two, 660, false).is_ok());
        assert!(OnchainZapSplitter::allocate_strict(&two, 660, true).is_err());

        // Pruning mode drops tiny 1% recipient below dust and reallocates full total to primary
        let weighted = vec![
            OnchainZapSplitRecipient {
                pubkey_hex: "aa".repeat(32),
                address: P2WPKH.to_string(),
                weight: 99,
            },
            OnchainZapSplitRecipient {
                pubkey_hex: "bb".repeat(32),
                address: P2TR.to_string(),
                weight: 1,
            },
        ];
        let pruned = OnchainZapSplitter::allocate_pruning_dust(&weighted, 10_000, true).unwrap();
        assert_eq!(pruned.allocations.len(), 1);
        assert_eq!(pruned.allocations[0].amount_sats, 10_000);
        assert_eq!(pruned.skipped_below_dust, vec!["bb".repeat(32)]);

        // Zero-amount guard in allocate_pruning_dust must fail closed (never return empty Ok plan)
        assert!(matches!(
            OnchainZapSplitter::allocate_pruning_dust(&recipients, 0, true),
            Err(BtcError::InvalidArgument(_))
        ));
        assert!(matches!(
            OnchainZapSplitter::allocate_pruning_dust(&recipients, 0, false),
            Err(BtcError::InvalidArgument(_))
        ));
    }
}
