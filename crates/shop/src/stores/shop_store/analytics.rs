//! Seller Studio Analytics, 5-Check Merchant Readiness, and Buyer Trust Evidence.
//!
//! Pure, deterministic calculations with zero network or UI coupling so they
//! can be unit-tested thoroughly and rendered as crisp SVG charts.

use crate::utils::nip99::{OrderStatus, ShopOrder};
use serde::{Deserialize, Serialize};

/// Preset time windows for Seller Studio revenue & order analytics.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum AnalyticsRange {
    Days7,
    #[default]
    Days30,
    Days90,
    Year1,
}

impl AnalyticsRange {
    pub const fn all() -> [Self; 4] {
        [Self::Days7, Self::Days30, Self::Days90, Self::Year1]
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Days7 => "7d",
            Self::Days30 => "30d",
            Self::Days90 => "90d",
            Self::Year1 => "1y",
        }
    }

    pub const fn bucket_count(self) -> usize {
        match self {
            Self::Days7 => 7,
            Self::Days30 => 30,
            Self::Days90 => 30, // 3-day buckets
            Self::Year1 => 52,  // weekly buckets
        }
    }

    pub const fn bucket_secs(self) -> u64 {
        const DAY: u64 = 86_400;
        match self {
            Self::Days7 => DAY,
            Self::Days30 => DAY,
            Self::Days90 => 3 * DAY,
            Self::Year1 => 7 * DAY,
        }
    }

    /// Interval at which x-axis labels should be rendered to avoid crowding.
    pub const fn label_stride(self) -> usize {
        match self {
            Self::Days7 => 1,
            Self::Days30 => 5,
            Self::Days90 => 5,
            Self::Year1 => 8,
        }
    }
}

/// Single time bucket in the Seller Studio analytics chart.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AnalyticsBucket {
    pub label: String,
    pub start_ts: u64,
    pub end_ts: u64,
    pub order_count: usize,
    pub sats_revenue: u64,
    pub bch_sats_revenue: u64,
    pub grains_revenue: u64,
}

/// Aggregated Seller Studio analytics over an [`AnalyticsRange`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SellerAnalyticsSummary {
    pub range: AnalyticsRange,
    pub total_orders: usize,
    pub paid_orders: usize,
    pub pending_orders: usize,
    pub fulfilled_orders: usize,
    pub total_sats: u64,
    pub total_bch_sats: u64,
    pub total_grains: u64,
    pub buckets: Vec<AnalyticsBucket>,
}

fn format_bucket_label(ts: u64, range: AnalyticsRange) -> String {
    let Some(dt) = chrono::DateTime::<chrono::Utc>::from_timestamp(ts as i64, 0) else {
        return String::new();
    };
    match range {
        AnalyticsRange::Days7 => dt.format("%a").to_string(),
        AnalyticsRange::Days30 | AnalyticsRange::Days90 => dt.format("%b %d").to_string(),
        AnalyticsRange::Year1 => dt.format("%b").to_string(),
    }
}

/// Compute revenue and order velocity buckets across `range`, attributing each
/// paid order to its earliest buyer payment-evidence timestamp (falling back to
/// merchant payment verification or order creation) and keeping `sats`,
/// `bch_sats`, and `grains` strictly segregated.
pub fn compute_seller_analytics(
    orders: &[ShopOrder],
    range: AnalyticsRange,
    now_secs: u64,
) -> SellerAnalyticsSummary {
    let bucket_count = range.bucket_count();
    let step = range.bucket_secs();
    let span = step.saturating_mul(bucket_count as u64);
    let end_aligned = now_secs.saturating_add(step - (now_secs % step.max(1)));
    let window_start = end_aligned.saturating_sub(span);

    let mut buckets: Vec<AnalyticsBucket> = (0..bucket_count)
        .map(|i| {
            let start_ts = window_start.saturating_add(step.saturating_mul(i as u64));
            let end_ts = start_ts.saturating_add(step);
            AnalyticsBucket {
                label: format_bucket_label(start_ts, range),
                start_ts,
                end_ts,
                order_count: 0,
                sats_revenue: 0,
                bch_sats_revenue: 0,
                grains_revenue: 0,
            }
        })
        .collect();

    let mut summary = SellerAnalyticsSummary {
        range,
        ..Default::default()
    };

    for order in orders {
        if order.status == OrderStatus::Cancelled {
            continue;
        }
        let cashflow_ts = order
            .paid_at
            .or(order.payment_verified_at)
            .unwrap_or(order.created_at);
        if cashflow_ts < window_start || cashflow_ts > end_aligned {
            continue;
        }

        summary.total_orders += 1;
        let is_paid = order.paid_at.is_some()
            || order.payment_verified_at.is_some()
            || matches!(
                order.status,
                OrderStatus::Confirmed | OrderStatus::Processing | OrderStatus::Completed
            );
        if is_paid {
            summary.paid_orders += 1;
        } else {
            summary.pending_orders += 1;
        }
        if order.status == OrderStatus::Completed || order.delivered_at.is_some() {
            summary.fulfilled_orders += 1;
        }

        let idx = ((cashflow_ts.saturating_sub(window_start)) / step.max(1)) as usize;
        let bucket_idx = idx.min(bucket_count.saturating_sub(1));
        buckets[bucket_idx].order_count += 1;

        if is_paid {
            if order.is_scruple() {
                let g = order.amount_grains.unwrap_or(0);
                summary.total_grains = summary.total_grains.saturating_add(g);
                buckets[bucket_idx].grains_revenue =
                    buckets[bucket_idx].grains_revenue.saturating_add(g);
            } else if order.is_bch() {
                let b = order.amount_bch_sats.unwrap_or(0);
                summary.total_bch_sats = summary.total_bch_sats.saturating_add(b);
                buckets[bucket_idx].bch_sats_revenue =
                    buckets[bucket_idx].bch_sats_revenue.saturating_add(b);
            } else {
                let s = order.amount_sats;
                summary.total_sats = summary.total_sats.saturating_add(s);
                buckets[bucket_idx].sats_revenue =
                    buckets[bucket_idx].sats_revenue.saturating_add(s);
            }
        }
    }

    summary.buckets = buckets;
    summary
}

/// Buyer reputation & order history evidence surfaced inside Seller Studio triage.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BuyerTrustEvidence {
    pub buyer_pubkey: String,
    pub total_orders_with_us: usize,
    pub completed_orders_with_us: usize,
    pub cancelled_orders_with_us: usize,
    pub wot_trusted: bool,
    /// `true` ONLY when the buyer's Kind-0 `nip05` identifier has been cryptographically
    /// / DNS-HTTP verified via the NIP-05 verification store (never true for raw unverified
    /// Kind-0 strings — `CM-READ-09`).
    pub has_nip05: bool,
    /// Explicit verified NIP-05 status matching `Nip05Status::Verified` (`CM-READ-09`).
    pub nip05_verified: bool,
    pub first_order_at: Option<u64>,
    pub total_sats_spent: u64,
    pub total_bch_sats_spent: u64,
    pub total_grains_spent: u64,
}

/// Returns `true` ONLY when NIP-05 verification succeeded (`Nip05Status::Verified`).
/// Unverified, pending, errored, or impersonator NIP-05 claims NEVER award trust (`CM-READ-09`).
pub fn is_buyer_nip05_verified(
    status: Option<crate::services::nip05::Nip05Status>,
) -> bool {
    matches!(status, Some(crate::services::nip05::Nip05Status::Verified))
}

/// Pure testable core of [`collect_buyer_trust_evidence`].
pub fn collect_buyer_trust_evidence_with_nip05(
    buyer_pubkey: &str,
    seller_orders: &[ShopOrder],
    wot_trusted: bool,
    nip05_status: Option<crate::services::nip05::Nip05Status>,
) -> BuyerTrustEvidence {
    let target = buyer_pubkey.trim().to_ascii_lowercase();
    let verified = is_buyer_nip05_verified(nip05_status);
    let mut ev = BuyerTrustEvidence {
        buyer_pubkey: target.clone(),
        wot_trusted,
        has_nip05: verified,
        nip05_verified: verified,
        ..Default::default()
    };

    for order in seller_orders {
        if !order.buyer_pubkey.eq_ignore_ascii_case(&target) {
            continue;
        }
        ev.total_orders_with_us += 1;
        ev.first_order_at = Some(
            ev.first_order_at
                .map_or(order.created_at, |prev| prev.min(order.created_at)),
        );
        match order.status {
            OrderStatus::Completed => {
                ev.completed_orders_with_us += 1;
                if order.is_scruple() {
                    ev.total_grains_spent = ev
                        .total_grains_spent
                        .saturating_add(order.amount_grains.unwrap_or(0));
                } else if order.is_bch() {
                    ev.total_bch_sats_spent = ev
                        .total_bch_sats_spent
                        .saturating_add(order.amount_bch_sats.unwrap_or(0));
                } else {
                    ev.total_sats_spent = ev.total_sats_spent.saturating_add(order.amount_sats);
                }
            }
            OrderStatus::Cancelled => {
                ev.cancelled_orders_with_us += 1;
            }
            _ => {}
        }
    }
    ev
}

/// Collect historical trust evidence for a buyer across the merchant's seller orders.
/// Consults the NIP-05 verification store so unverified raw Kind-0 `nip05` strings are
/// never treated as verified trust evidence (`CM-READ-09`).
pub fn collect_buyer_trust_evidence(
    buyer_pubkey: &str,
    seller_orders: &[ShopOrder],
) -> BuyerTrustEvidence {
    let target = buyer_pubkey.trim().to_ascii_lowercase();
    let nip05_status = crate::stores::profiles::get_cached_profile(&target)
        .and_then(|p| p.nip05)
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .map(|n| crate::services::nip05::get_nip05_status(&target, &n));
    collect_buyer_trust_evidence_with_nip05(
        &target,
        seller_orders,
        super::is_wot_trusted(&target),
        nip05_status,
    )
}

/// Single check inside the Seller Studio 5-check Merchant Readiness panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MerchantReadinessCheck {
    pub id: &'static str,
    pub label: &'static str,
    pub passed: bool,
    pub detail: String,
    pub action_label: &'static str,
}

/// 5-check Merchant Readiness summary.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MerchantReadinessReport {
    pub checks: Vec<MerchantReadinessCheck>,
    pub ready_count: usize,
    pub total_count: usize,
}

impl MerchantReadinessReport {
    pub fn is_fully_ready(&self) -> bool {
        self.total_count > 0 && self.ready_count == self.total_count
    }
}

/// Evaluate the 5 core storefront readiness checks for Seller Studio.
pub fn evaluate_merchant_readiness(
    has_profile: bool,
    has_dm_inbox: bool,
    has_payment_rail: bool,
    active_products: usize,
    has_shipping_or_digital_only: bool,
) -> MerchantReadinessReport {
    let checks = vec![
        MerchantReadinessCheck {
            id: "profile",
            label: "Storefront Profile (Kind 0)",
            passed: has_profile,
            detail: if has_profile {
                "Display name & avatar published".to_string()
            } else {
                "Add a name and avatar so buyers recognize your shop".to_string()
            },
            action_label: "Edit Profile",
        },
        MerchantReadinessCheck {
            id: "dm_inbox",
            label: "Order Inbox Relays (NIP-17 Kind 10050)",
            passed: has_dm_inbox,
            detail: if has_dm_inbox {
                "Buyers can deliver encrypted orders to your inbox".to_string()
            } else {
                "Configure DM inbox relays or buyers cannot submit orders".to_string()
            },
            action_label: "Relay Settings",
        },
        MerchantReadinessCheck {
            id: "payment_rail",
            label: if cfg!(any(
                feature = "cashu",
                feature = "spark",
                feature = "bch",
                feature = "scruple"
            )) {
                "Payment Rail (Lightning / Spark / Cashu / BCH / Scruple)"
            } else {
                "Payment Rail (Lightning / NWC / NIP-A3)"
            },
            passed: has_payment_rail,
            detail: if has_payment_rail {
                "At least one instant settlement rail is active".to_string()
            } else {
                "Add a Lightning address or wallet rail to accept payments".to_string()
            },
            action_label: "Payment Settings",
        },
        MerchantReadinessCheck {
            id: "catalog",
            label: "Active Product Listing (Kind 30402)",
            passed: active_products > 0,
            detail: if active_products > 0 {
                format!("{active_products} active listing(s) live")
            } else {
                "Publish your first product listing".to_string()
            },
            action_label: "New Listing",
        },
        MerchantReadinessCheck {
            id: "shipping",
            label: "Shipping Policy / Rates (Kind 30406)",
            passed: has_shipping_or_digital_only,
            detail: if has_shipping_or_digital_only {
                "Fulfillment rules configured for your listings".to_string()
            } else {
                "Create a shipping policy table or zone rate for physical items".to_string()
            },
            action_label: "Shipping Policy",
        },
    ];
    let ready_count = checks.iter().filter(|c| c.passed).count();
    let total_count = checks.len();
    MerchantReadinessReport {
        checks,
        ready_count,
        total_count,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_analytics_segregates_assets_and_excludes_cancelled() {
        let now = 1_750_000_000u64;
        let btc_order = ShopOrder {
            order_id: "o1".into(),
            status: OrderStatus::Completed,
            amount_sats: 50_000,
            paid_at: Some(now - 3_600),
            created_at: now - 7_200,
            ..Default::default()
        };
        let bch_order = ShopOrder {
            order_id: "o2".into(),
            status: OrderStatus::Confirmed,
            currency: Some("bch-sat".into()),
            amount_bch_sats: Some(250_000),
            paid_at: Some(now - 3_600),
            created_at: now - 7_200,
            ..Default::default()
        };
        let cancelled = ShopOrder {
            order_id: "o3".into(),
            status: OrderStatus::Cancelled,
            amount_sats: 999_999,
            created_at: now - 3_600,
            ..Default::default()
        };
        let summary = compute_seller_analytics(
            &[btc_order, bch_order, cancelled],
            AnalyticsRange::Days7,
            now,
        );
        assert_eq!(summary.total_orders, 2);
        assert_eq!(summary.paid_orders, 2);
        assert_eq!(summary.total_sats, 50_000);
        assert_eq!(summary.total_bch_sats, 250_000);
        assert_eq!(summary.total_grains, 0);
        assert_eq!(summary.buckets.len(), 7);
    }

    #[test]
    fn test_readiness_report_counts() {
        let rep = evaluate_merchant_readiness(true, true, false, 2, true);
        assert_eq!(rep.ready_count, 4);
        assert_eq!(rep.total_count, 5);
        assert!(!rep.is_fully_ready());
    }

    #[test]
    fn buyer_trust_evidence_requires_verified_nip05_status() {
        use crate::services::nip05::Nip05Status;

        let pk = "a".repeat(64);
        for unverified in [
            None,
            Some(Nip05Status::Unknown),
            Some(Nip05Status::Verifying),
            Some(Nip05Status::Impersonator),
            Some(Nip05Status::Error),
        ] {
            let ev = collect_buyer_trust_evidence_with_nip05(&pk, &[], false, unverified);
            assert!(!ev.has_nip05);
            assert!(!ev.nip05_verified);
        }

        let verified = collect_buyer_trust_evidence_with_nip05(
            &pk,
            &[],
            false,
            Some(Nip05Status::Verified),
        );
        assert!(verified.has_nip05);
        assert!(verified.nip05_verified);
    }
}
