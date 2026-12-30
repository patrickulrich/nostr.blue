//! Pure-Rust universal multi-currency payment URI, token, CLINK pointer,
//! BIP-321 unified Bitcoin URI, and Nostr recipient classifier.
//!
//! Zero async, Dioxus, network, or wallet-signing dependencies so every build
//! flavor (including `playstore` and `main.wasm` `/open` deep-link routing) can
//! classify scanned QR codes, pasted strings, and deep links consistently.

use nostr::nips::nip19::{FromBech32, Nip19};
use url::form_urlencoded;

use crate::nips::bch_uri::{parse_bch_input, ParsedBchInput};
use crate::nips::clink::{ClinkPointer, ClinkPointerParser};
use crate::nips::scruple_multisig_qr::MultisigQrKind;
use crate::nips::scruple_uri::{parse_scruple_qr_input, ParsedScrupleInput, ParsedScrupleQrInput};
use crate::nips::spark_uri::{
    classify_spark_input, is_valid_lightning_address, strip_lightning_uri_prefix,
    validate_spark_bech32m, ParsedSparkInput,
};

/// Parsed Cashu eCash input (bearer token, payment request, or animated UR frame).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParsedCashuInput {
    /// Cashu V3 (`cashuA…`) or V4 (`cashuB…`) ecash token (bare or `cashu:` URI).
    Token { raw_token: String },
    /// Cashu NUT-18 (`creqA…`) or NUT-26 (`creqb1…`) payment request.
    PaymentRequest { raw_request: String },
    /// BC-UR (`ur:bytes/…`) animated fountain QR frame carrying a Cashu token.
    UrFragment { raw_ur: String },
}

/// Parsed BIP-321 unified Bitcoin payment URI (`bitcoin:<addr>?amount=...&lightning=...&lno=...`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bip321Uri {
    pub raw: String,
    pub onchain_address: Option<String>,
    pub amount_sats: Option<u64>,
    pub lightning: Option<String>,
    pub bolt12_offer: Option<String>,
    pub label: Option<String>,
    pub message: Option<String>,
}

/// Parsed Lightning-payable input (BOLT11, Lightning Address, LNURL, or BOLT12 offer).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParsedLightningInput {
    Bolt11 { invoice: String },
    LightningAddress { address: String },
    Lnurl { lnurl: String },
    Bolt12Offer { offer: String },
}

/// Top-level classification result for the unified `/wallet` Universal QR Scanner,
/// smart clipboard paste, and deep-link router.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UniversalWalletInput {
    /// NIP-47 Nostr Wallet Connect URI (`nostr+walletconnect://…` / `nostrwalletconnect://…`).
    NwcConnectUri { uri: String },
    /// CLINK Bech32 pointer (`noffer1…`, `ndebit1…`, `nmanage1…`).
    Clink(ClinkPointer),
    /// Scruple (`XSL`) bearer token, eCash request, L1 URI/address, or ScruplePay checkout URL.
    Scruple(ParsedScrupleInput),
    /// Scruple L1 `xslms1:` multisig pairing/vault/cosign QR payload.
    ScrupleMultisigQr {
        raw_payload: String,
        kind: MultisigQrKind,
    },
    /// Scruple SIP-0003 portable `xslsubA...` sub-seed compartment envelope.
    ScrupleSubSeedToken {
        raw_token: String,
        subseed_index: u32,
        fingerprint_hex: String,
    },
    /// Cashu eCash token, NUT-18/26 payment request, or BC-UR animated QR fragment.
    Cashu(ParsedCashuInput),
    /// Bitcoin Cash (`BCH`) CashAddr/BIP-21 URI or validated mainnet WIF / CashStamp gift key.
    BitcoinCash(ParsedBchInput),
    /// BIP-321 unified Bitcoin URI containing a `lightning=` and/or `lno=` parameter alongside optional L1 address.
    BitcoinUnified(Bip321Uri),
    /// Spark Bech32m address or Spark invoice (`sp1…` / `spark1…` / `spark:…`).
    Spark(ParsedSparkInput),
    /// Standard Lightning BOLT11, Lightning Address, LNURL, or BOLT12 offer (`lno1…`).
    Lightning(ParsedLightningInput),
    /// Plain on-chain Bitcoin address or BIP-21 `bitcoin:` URI without Lightning parameters.
    BitcoinOnchain {
        raw: String,
        address: Option<String>,
        amount_sats: Option<u64>,
        label: Option<String>,
        message: Option<String>,
    },
    /// Nostr recipient (`npub1…` / `nprofile1…`, bare or `nostr:`-prefixed) for contact payment resolution.
    NostrRecipient { pubkey_hex: String, raw: String },
}

/// Byte-safe ASCII case-insensitive prefix stripper.
///
/// Never panics on multi-byte UTF-8 inputs where `prefix.len()` falls inside a
/// character boundary: `prefix` must be ASCII, so matching `prefix.len()` ASCII
/// bytes guarantees `s[prefix.len()..]` starts on a valid UTF-8 boundary.
pub fn strip_ascii_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    debug_assert!(prefix.is_ascii());
    let head = s.as_bytes().get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix.as_bytes())
        .then(|| &s[prefix.len()..])
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    strip_ascii_prefix_ci(s, prefix)
}

/// Lossless decimal BTC string to integer satoshis (`1 BTC = 100_000_000 sats`).
pub fn parse_btc_decimal_to_sats(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() || s.starts_with('-') || s.starts_with('+') {
        return None;
    }
    let (whole_str, frac_str) = match s.split_once('.') {
        Some((w, f)) => {
            if f.contains('.') {
                return None;
            }
            (w, f)
        }
        None => (s, ""),
    };
    if whole_str.is_empty() && frac_str.is_empty() {
        return None;
    }
    if !whole_str.bytes().all(|b| b.is_ascii_digit())
        || !frac_str.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    if frac_str.len() > 8 {
        return None;
    }
    let whole: u64 = if whole_str.is_empty() {
        0
    } else {
        whole_str.parse().ok()?
    };
    let mut frac: u64 = 0;
    for b in frac_str.bytes() {
        frac = frac.checked_mul(10)?.checked_add(u64::from(b - b'0'))?;
    }
    let scale = 10u64.pow((8 - frac_str.len()) as u32);
    let frac_sats = frac.checked_mul(scale)?;
    whole.checked_mul(100_000_000)?.checked_add(frac_sats)
}

/// Parse a BIP-21 / BIP-321 `bitcoin:` URI into its structured components.
pub fn parse_bip321_uri(raw: &str) -> Option<Bip321Uri> {
    let trimmed = raw.trim();
    let rest = strip_prefix_ci(trimmed, "bitcoin:")?;
    let rest = rest.strip_prefix("//").unwrap_or(rest);
    let (addr_part, query_part) = match rest.split_once('?') {
        Some((a, q)) => (a.trim(), Some(q)),
        None => (rest.trim(), None),
    };
    let onchain_address = (!addr_part.is_empty()).then(|| addr_part.to_string());
    let mut amount_sats = None;
    let mut lightning = None;
    let mut bolt12_offer = None;
    let mut label = None;
    let mut message = None;

    if let Some(q) = query_part {
        for (k, v) in form_urlencoded::parse(q.as_bytes()) {
            let val = v.trim();
            if val.is_empty() {
                continue;
            }
            match k.to_ascii_lowercase().as_str() {
                "amount" => {
                    amount_sats = parse_btc_decimal_to_sats(val);
                }
                "lightning" => {
                    lightning = Some(strip_lightning_uri_prefix(val).to_string());
                }
                "lno" => {
                    bolt12_offer = Some(val.to_string());
                }
                "label" => {
                    label = Some(val.to_string());
                }
                "message" => {
                    message = Some(val.to_string());
                }
                _ => {}
            }
        }
    }

    if onchain_address.is_none() && lightning.is_none() && bolt12_offer.is_none() {
        return None;
    }

    Some(Bip321Uri {
        raw: trimmed.to_string(),
        onchain_address,
        amount_sats,
        lightning,
        bolt12_offer,
        label,
        message,
    })
}

fn classify_cashu_input(trimmed: &str) -> Option<ParsedCashuInput> {
    if strip_prefix_ci(trimmed, "ur:bytes/").is_some() {
        return Some(ParsedCashuInput::UrFragment {
            raw_ur: trimmed.to_string(),
        });
    }
    let stripped = if let Some(rest) = strip_prefix_ci(trimmed, "cashu:") {
        rest.strip_prefix("//").unwrap_or(rest).trim()
    } else {
        trimmed
    };
    if stripped.starts_with("cashuA") || stripped.starts_with("cashuB") {
        return Some(ParsedCashuInput::Token {
            raw_token: stripped.to_string(),
        });
    }
    if stripped.starts_with("creqA") || stripped.to_ascii_lowercase().starts_with("creqb1") {
        return Some(ParsedCashuInput::PaymentRequest {
            raw_request: stripped.to_string(),
        });
    }
    None
}

fn classify_nostr_recipient(trimmed: &str) -> Option<UniversalWalletInput> {
    let bare = if let Some(rest) = strip_prefix_ci(trimmed, "nostr:") {
        rest.strip_prefix("//").unwrap_or(rest).trim()
    } else if let Some(rest) = strip_prefix_ci(trimmed, "web+nostr:") {
        rest.strip_prefix("//").unwrap_or(rest).trim()
    } else {
        trimmed
    };
    let lower = bare.to_ascii_lowercase();
    if !lower.starts_with("npub1") && !lower.starts_with("nprofile1") {
        return None;
    }
    match Nip19::from_bech32(&lower).ok()? {
        Nip19::Pubkey(pk) => Some(UniversalWalletInput::NostrRecipient {
            pubkey_hex: pk.to_hex(),
            raw: lower,
        }),
        Nip19::Profile(profile) => Some(UniversalWalletInput::NostrRecipient {
            pubkey_hex: profile.public_key.to_hex(),
            raw: lower,
        }),
        _ => None,
    }
}

/// Classify any pasted string, QR scan payload, or deep-link URI into a strongly
/// typed [`UniversalWalletInput`] with strict, collision-free precedence:
///
/// 1. NWC (`nostr+walletconnect://` / `nostrwalletconnect://`)
/// 2. CLINK pointers (`noffer1…`, `ndebit1…`, `nmanage1…`)
/// 3. Scruple (`scashA…`, `scruple-ecash:`, `scruple:`, `xsl1…`, ScruplePay `/i/…`)
/// 4. Cashu (`cashuA…`, `cashuB…`, `cashu:`, `creqA…`, `creqb1…`, `ur:bytes/…`)
/// 5. Bitcoin Cash (`bitcoincash:`, CashAddr, validated WIF / CashStamp `?stamp=`)
/// 6. BIP-321 Unified Bitcoin URI (`bitcoin:…` with `lightning=` or `lno=`)
/// 7. Spark (`sp1…`, `spark1…`, `spark:`)
/// 8. Lightning (`lnbc…`, `lightning:`, `user@domain`, `lnurl1…`, BOLT12 `lno1…`)
/// 9. Plain Bitcoin On-Chain (`bc1…`, `1…`, `3…`, or `bitcoin:` without LN params)
/// 10. Nostr Recipient (`npub1…`, `nprofile1…`)
pub fn classify_universal_input(raw: &str) -> Result<UniversalWalletInput, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Empty payment input".to_string());
    }

    // 1. NWC URI.
    if strip_prefix_ci(trimmed, "nostr+walletconnect://").is_some()
        || strip_prefix_ci(trimmed, "nostrwalletconnect://").is_some()
    {
        return Ok(UniversalWalletInput::NwcConnectUri {
            uri: trimmed.to_string(),
        });
    }

    // 2. CLINK pointers (`noffer1…`, `ndebit1…`, `nmanage1…`).
    if let Some(clink) = ClinkPointerParser::parse(trimmed) {
        return Ok(UniversalWalletInput::Clink(clink));
    }

    // 3. Scruple multisig QR (`xslms1:`), SIP-0003 sub-seed (`xslsubA...`), and payment inputs
    //    (exclude generic MintGatewayUrl so arbitrary https URLs are not captured here).
    if let Ok(scruple_qr) = parse_scruple_qr_input(raw) {
        match scruple_qr {
            ParsedScrupleQrInput::MultisigQr { raw_payload, kind } => {
                return Ok(UniversalWalletInput::ScrupleMultisigQr { raw_payload, kind });
            }
            ParsedScrupleQrInput::SubSeedToken {
                raw_token,
                subseed_index,
                fingerprint_hex,
            } => {
                return Ok(UniversalWalletInput::ScrupleSubSeedToken {
                    raw_token,
                    subseed_index,
                    fingerprint_hex,
                });
            }
            ParsedScrupleQrInput::Payment(scruple)
                if !matches!(scruple, ParsedScrupleInput::MintGatewayUrl { .. }) =>
            {
                return Ok(UniversalWalletInput::Scruple(scruple));
            }
            ParsedScrupleQrInput::Payment(_) => {}
        }
    }

    // 4. Cashu tokens, NUT-18/26 requests, and animated `ur:bytes/` fragments.
    if let Some(cashu) = classify_cashu_input(trimmed) {
        return Ok(UniversalWalletInput::Cashu(cashu));
    }

    // 5. Bitcoin Cash (CashAddr, `bitcoincash:`, validated mainnet WIF, or CashStamp `?stamp=`).
    if let Ok(bch) = parse_bch_input(trimmed) {
        return Ok(UniversalWalletInput::BitcoinCash(bch));
    }

    // 6. BIP-321 Unified Bitcoin URI vs plain BIP-21 on-chain `bitcoin:` URI.
    if let Some(bip321) = parse_bip321_uri(trimmed) {
        if bip321.lightning.is_some() || bip321.bolt12_offer.is_some() {
            return Ok(UniversalWalletInput::BitcoinUnified(bip321));
        }
        return Ok(UniversalWalletInput::BitcoinOnchain {
            raw: bip321.raw,
            address: bip321.onchain_address,
            amount_sats: bip321.amount_sats,
            label: bip321.label,
            message: bip321.message,
        });
    }

    // 7. Spark Bech32m address / invoice.
    if let Ok((network, canonical)) = validate_spark_bech32m(trimmed) {
        return Ok(UniversalWalletInput::Spark(ParsedSparkInput::SparkBech32m {
            raw: canonical,
            network,
        }));
    }

    // 8. BOLT12 offer (`lno1…`, bare or `lightning:`-prefixed) & standard Lightning inputs.
    let ln = strip_lightning_uri_prefix(trimmed);
    let ln_lower = ln.to_ascii_lowercase();
    if ln_lower.starts_with("lno1") {
        return Ok(UniversalWalletInput::Lightning(
            ParsedLightningInput::Bolt12Offer {
                offer: ln.to_string(),
            },
        ));
    }
    if let Ok(spark_parsed) = classify_spark_input(trimmed) {
        match spark_parsed {
            ParsedSparkInput::Bolt11Invoice { invoice } => {
                return Ok(UniversalWalletInput::Lightning(
                    ParsedLightningInput::Bolt11 { invoice },
                ));
            }
            ParsedSparkInput::LightningAddress { address } => {
                return Ok(UniversalWalletInput::Lightning(
                    ParsedLightningInput::LightningAddress { address },
                ));
            }
            ParsedSparkInput::Lnurl { lnurl } => {
                return Ok(UniversalWalletInput::Lightning(
                    ParsedLightningInput::Lnurl { lnurl },
                ));
            }
            ParsedSparkInput::BitcoinOnchain { raw } => {
                return Ok(UniversalWalletInput::BitcoinOnchain {
                    address: Some(raw.clone()),
                    raw,
                    amount_sats: None,
                    label: None,
                    message: None,
                });
            }
            ParsedSparkInput::SparkBech32m { .. } => {
                return Ok(UniversalWalletInput::Spark(spark_parsed));
            }
        }
    }
    if is_valid_lightning_address(ln) {
        return Ok(UniversalWalletInput::Lightning(
            ParsedLightningInput::LightningAddress {
                address: ln.to_ascii_lowercase(),
            },
        ));
    }

    // 10. Nostr recipient (`npub1…` / `nprofile1…`).
    if let Some(recipient) = classify_nostr_recipient(trimmed) {
        return Ok(recipient);
    }

    Err(
        "Unrecognized payment URI, invoice, address, token, CLINK pointer, or Nostr contact"
            .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::key::Keys;
    use nostr::nips::nip19::ToBech32;

    const SAMPLE_NOFFER: &str = "noffer1qszqqqzjpqpszqqzpphkven9wgkkjeqprpmhxue69uhhyetvv9ujuumgda3kkmn9wshxgetkqqs8ul5ug253hlh3n75jne0a5xmjur4urfxpzst88cnegg6ds6ka7nsx7zr9c";
    const SAMPLE_NDEBIT: &str = "ndebit1qgyhqmmfde6x2u3dxuq3samnwvaz7tmjv4kxz7fwwd5x7cmtdejhgtnyv4mqqgr706wy92gmlmcel2ffuh76rdewp67p5nq3g9nnufu5ydxcdtwlfcg94z44";

    #[test]
    fn classifies_nwc_and_clink_first() {
        let nwc = "nostr+walletconnect://b889ff5b1513b641e2a139f661a661364979c5beee91842f8f0ef42ab558e9d4?relay=wss://relay.example&secret=11";
        assert!(matches!(
            classify_universal_input(nwc).unwrap(),
            UniversalWalletInput::NwcConnectUri { .. }
        ));
        assert!(matches!(
            classify_universal_input(SAMPLE_NOFFER).unwrap(),
            UniversalWalletInput::Clink(ClinkPointer::Offer(_))
        ));
        assert!(matches!(
            classify_universal_input(&format!("lightning:{SAMPLE_NOFFER}")).unwrap(),
            UniversalWalletInput::Clink(ClinkPointer::Offer(_))
        ));
        assert!(matches!(
            classify_universal_input(SAMPLE_NDEBIT).unwrap(),
            UniversalWalletInput::Clink(ClinkPointer::Debit(_))
        ));
    }

    #[test]
    fn separates_scruple_cashu_and_bch_without_collision() {
        assert!(matches!(
            classify_universal_input("scashAeyJ2IjoxfQ").unwrap(),
            UniversalWalletInput::Scruple(ParsedScrupleInput::EcashToken { .. })
        ));
        assert!(matches!(
            classify_universal_input("cashuBo2F0gaJhaUg").unwrap(),
            UniversalWalletInput::Cashu(ParsedCashuInput::Token { .. })
        ));
        assert!(matches!(
            classify_universal_input("creqAeyJpIjoiMSJ9").unwrap(),
            UniversalWalletInput::Cashu(ParsedCashuInput::PaymentRequest { .. })
        ));
        assert!(matches!(
            classify_universal_input("ur:bytes/1-3/lpadao").unwrap(),
            UniversalWalletInput::Cashu(ParsedCashuInput::UrFragment { .. })
        ));
        assert!(matches!(
            classify_universal_input("bitcoincash:qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6a?amount=0.01").unwrap(),
            UniversalWalletInput::BitcoinCash(ParsedBchInput::PaymentRequest { amount_sats: Some(1_000_000), .. })
        ));
        // Arbitrary https URL must NOT be misclassified as a Scruple MintGatewayUrl.
        assert!(classify_universal_input("https://example.com/blog/post").is_err());

        // Scruple multisig QR and SIP-0003 sub-seed token classify cleanly without colliding.
        assert!(matches!(
            classify_universal_input("xslms1:i:AAAA").unwrap(),
            UniversalWalletInput::ScrupleMultisigQr { kind: MultisigQrKind::Invite, .. }
        ));
        const A1_TOKEN: &str = "xslsubAAQEAAABWn92CGnkCjd5NnzggqBeK-VCu4gHnmEUoxdy41lWLnFqzkd39vEQDiKW2KiwXiFR9dQGTaC92OHe0ypmtXupYToe9lA";
        assert!(matches!(
            classify_universal_input(A1_TOKEN).unwrap(),
            UniversalWalletInput::ScrupleSubSeedToken { subseed_index: 1, .. }
        ));
    }

    #[test]
    fn classifies_bip321_unified_vs_plain_onchain_and_lightning() {
        let unified = "bitcoin:bc1qxy2kgdygjrsqtzq2n0yrf2493p83kkfjhx0wlh?amount=0.00021&lightning=lnbc210u1pexample&label=Coffee";
        match classify_universal_input(unified).unwrap() {
            UniversalWalletInput::BitcoinUnified(u) => {
                assert_eq!(u.onchain_address.as_deref(), Some("bc1qxy2kgdygjrsqtzq2n0yrf2493p83kkfjhx0wlh"));
                assert_eq!(u.amount_sats, Some(21_000));
                assert_eq!(u.lightning.as_deref(), Some("lnbc210u1pexample"));
                assert_eq!(u.label.as_deref(), Some("Coffee"));
            }
            other => panic!("expected BitcoinUnified, got {other:?}"),
        }

        let plain_onchain = "bitcoin:bc1qxy2kgdygjrsqtzq2n0yrf2493p83kkfjhx0wlh?amount=0.001";
        assert!(matches!(
            classify_universal_input(plain_onchain).unwrap(),
            UniversalWalletInput::BitcoinOnchain { amount_sats: Some(100_000), .. }
        ));

        assert!(matches!(
            classify_universal_input("satoshi@example.com").unwrap(),
            UniversalWalletInput::Lightning(ParsedLightningInput::LightningAddress { .. })
        ));
        assert!(matches!(
            classify_universal_input("lightning:lnbc10u1pexample").unwrap(),
            UniversalWalletInput::Lightning(ParsedLightningInput::Bolt11 { .. })
        ));
        assert!(matches!(
            classify_universal_input("lno1qgsqvgnwgcg35z6ee2h3yczraddm72xrfua9uve2rlrm9deu7xyfzrcgqgn3qzsyvnmxcplhqumn8ghj7un9d3shjtnwdaehgu3wvfskueq4r292t").unwrap(),
            UniversalWalletInput::Lightning(ParsedLightningInput::Bolt12Offer { .. })
        ));
    }

    #[test]
    fn classifies_nostr_recipient_npub() {
        let keys = Keys::generate();
        let npub = keys.public_key().to_bech32().unwrap();
        match classify_universal_input(&format!("nostr:{npub}")).unwrap() {
            UniversalWalletInput::NostrRecipient { pubkey_hex, .. } => {
                assert_eq!(pubkey_hex, keys.public_key().to_hex());
            }
            other => panic!("expected NostrRecipient, got {other:?}"),
        }
    }

    #[test]
    fn parses_btc_decimals_losslessly() {
        assert_eq!(parse_btc_decimal_to_sats("1"), Some(100_000_000));
        assert_eq!(parse_btc_decimal_to_sats("0.00000001"), Some(1));
        assert_eq!(parse_btc_decimal_to_sats("0.00021"), Some(21_000));
        assert_eq!(parse_btc_decimal_to_sats("0.000000001"), None);
        assert_eq!(parse_btc_decimal_to_sats("-0.1"), None);
    }

    #[test]
    fn utf8_multibyte_inputs_never_panic_prefix_strippers() {
        let hostile = [
            "⚡⚡⚡⚡",
            "日本語:test",
            "🚀bitcoin:foo",
            "💎scruple:bar",
            "🔥lightning://baz",
            "üüüüüüüü",
        ];
        for s in hostile {
            assert!(strip_ascii_prefix_ci(s, "lightning:").is_none());
            assert!(strip_ascii_prefix_ci(s, "bitcoin:").is_none());
            assert!(classify_universal_input(s).is_err());
            assert!(crate::clink::ClinkPointerParser::parse(s).is_none());
            assert!(crate::scruple_uri::parse_scruple_input(s).is_err());
            assert!(crate::spark_uri::classify_spark_input(s).is_err());
        }
    }
}
