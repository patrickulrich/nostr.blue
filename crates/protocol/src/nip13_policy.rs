//! NIP-13 Proof-of-Work policy, safety guards, and read-side verification.
//!
//! Enforces:
//! - Hardcoded `never_mine` refusal for auth, Blossom, NIP-46, NWC, ephemeral,
//!   draft, and replaceable list/metadata kinds
//! - Hard difficulty ceiling (`MAX_POW_DIFFICULTY = 40`)
//! - Read-side commitment verification (`verified_pow_difficulty`) checking
//!   both the `nonce` tag's committed target AND actual leading-zero bits

use nostr::event::{Event, Kind};
use nostr::nips::nip13::{get_leading_zero_bits, Nip13Tag};

/// Hard maximum NIP-13 target difficulty permitted by the client.
pub const MAX_POW_DIFFICULTY: u8 = 40;

/// Kinds that must NEVER be PoW-mined (protocol handshakes, auth tokens,
/// ephemeral RPCs, drafts, Cashu wallet events, NIP-57 zaps, deletions,
/// NIP-29 group actions, Marmot MLS group frames, and replaceable config/list events).
pub fn is_never_mine_kind(kind: Kind) -> bool {
    let k = kind.as_u16();
    matches!(
        k,
        0 | 3
            | 5
            | 13
            | 62
            | 442
            | 443
            | 444
            | 445
            | 450
            | 452
            | 453
            | 454
            | 455
            | 456
            | 459
            | 460
            | 461
            | 490
            | 1059
            | 1159
            | 7374
            | 7375
            | 7376
            | 9321
            | 9734
            | 9735
            | 13194
            | 22242
            | 23194
            | 23195
            | 24133
            | 24242
            | 27235
            | 30078
            | 30443
            | 31234
    ) || (9_000..=9_022).contains(&k)
        || (10_000..=19_999).contains(&k)
        || (20_000..=29_999).contains(&k)
        || (30_000..=30_009).contains(&k)
}

/// Clamp a requested PoW difficulty against [`MAX_POW_DIFFICULTY`] and
/// [`is_never_mine_kind`]. Returns `0` when mining must be skipped.
pub fn clamp_difficulty(requested: u8, kind: Kind) -> u8 {
    if requested == 0 || is_never_mine_kind(kind) {
        0
    } else {
        requested.min(MAX_POW_DIFFICULTY)
    }
}

/// Verify an event's NIP-13 Proof-of-Work commitment.
///
/// Returns `Some(committed.min(actual))` iff the event carries a valid
/// `["nonce", <nonce>, <committed_difficulty>]` tag AND `event.id` actually
/// satisfies at least `committed_difficulty` leading zero bits (and > 0).
/// Capping at `committed` follows NIP-13 so random lucky leading zeros cannot
/// exceed the author's committed target difficulty.
pub fn verified_pow_difficulty(event: &Event) -> Option<u8> {
    let committed = event.tags.iter().find_map(|tag| {
        if let Ok(Nip13Tag::Nonce { difficulty, .. }) = Nip13Tag::try_from(tag) {
            Some(difficulty)
        } else {
            None
        }
    })?;
    if committed == 0 || !event.check_pow(committed) {
        return None;
    }
    let actual = get_leading_zero_bits(event.id.as_bytes());
    Some(committed.min(actual))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::num::NonZeroU8;
    use nostr::event::{EventBuilder, FinalizeEvent, FinalizeUnsignedEvent, Tag};
    use nostr::key::Keys;
    use nostr::nips::nip13::SingleThreadPow;

    #[test]
    fn never_mine_blocks_auth_rpc_ephemeral_and_draft_kinds() {
        assert!(is_never_mine_kind(Kind::Authentication)); // 22242
        assert!(is_never_mine_kind(Kind::HttpAuth)); // 27235
        assert!(is_never_mine_kind(Kind::Custom(24242))); // Blossom auth
        assert!(is_never_mine_kind(Kind::NostrConnect)); // 24133
        assert!(is_never_mine_kind(Kind::WalletConnectRequest)); // 23194
        assert!(is_never_mine_kind(Kind::Custom(31234))); // NIP-37 Draft
        assert!(is_never_mine_kind(Kind::RelayList)); // 10002
        for marmot_kind in [
            442, 443, 444, 445, 450, 452, 453, 454, 455, 456, 459, 460, 461, 490, 1059, 1159, 30443,
        ] {
            assert!(
                is_never_mine_kind(Kind::Custom(marmot_kind)),
                "Marmot protocol kind {marmot_kind} must never be NIP-13 PoW mined"
            );
            assert_eq!(clamp_difficulty(20, Kind::Custom(marmot_kind)), 0);
        }
        assert_eq!(clamp_difficulty(20, Kind::Authentication), 0);
        assert_eq!(clamp_difficulty(99, Kind::TextNote), MAX_POW_DIFFICULTY);
        assert_eq!(clamp_difficulty(16, Kind::TextNote), 16);
    }

    #[test]
    fn verified_pow_accepts_mined_and_rejects_spoofed_nonce() {
        let keys = Keys::generate();
        let unsigned = EventBuilder::new(Kind::TextNote, "mined hello")
            .finalize_unsigned(keys.public_key())
            .mine(&SingleThreadPow, NonZeroU8::new(6).unwrap())
            .unwrap();
        let signed = unsigned.finalize(&keys).unwrap();
        let bits = verified_pow_difficulty(&signed).expect("valid pow");
        assert!(bits >= 6);

        // Spoofed nonce claiming difficulty 40 without matching hash -> rejected
        let spoofed = EventBuilder::new(Kind::TextNote, "spoofed pow")
            .tag(Tag::pow(12345, 40))
            .finalize(&keys)
            .unwrap();
        assert_eq!(verified_pow_difficulty(&spoofed), None);
    }
}
