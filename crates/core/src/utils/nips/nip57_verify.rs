//! NIP-57 zap-receipt verification.
//!
//! A kind-9735 receipt is remote input. Before any amount or identity taken
//! from it is displayed or counted, it is verified here:
//!
//! 1. the `description` tag parses as a signature-valid kind-9734 zap request;
//! 2. the `bolt11` tag parses as a signature-valid invoice for Bitcoin;
//! 3. the invoice's `description_hash` is `sha256(description)` and its
//!    amount equals the zap request's `amount` tag (millisatoshis);
//! 4. the request references the note/profile the caller is counting for,
//!    when the caller has one; and
//! 5. the receipt is signed by the recipient's LNURL provider — the
//!    `nostrPubkey` of that provider's pay metadata.
//!
//! Step 5 is the check that binds a receipt to a real payment: anyone can
//! mint a self-consistent invoice and zap request of their own, so the
//! intrinsic checks alone only catch careless forgeries. The provider key
//! comes from the process-wide cache in [`crate::services::payments::lnurl`],
//! which is filled asynchronously; a receipt whose recipient is not yet
//! resolved is rejected with [`ZapError::UnboundSigner`] and the caller
//! re-evaluates once the key is known. Receipts are never accepted unverified.
//!
//! nostr ships builders for kinds 9734/9735 but no verifier, so this lives
//! in-repo. Migrate to an upstream verifier at the first nostr release that
//! ships one and keep these tests as conformance checks.

use bitcoin::hashes::{Hash as _, sha256::Hash as Sha256};
use lightning_invoice::{Bolt11Invoice, Bolt11InvoiceDescriptionRef, Currency};
use nostr::key::PublicKey;
use nostr_sdk::prelude::{Event, EventId, Kind};

use crate::services::payments::lnurl::{LnurlPubkeyLookup, cached_lnurl_pubkey};

/// What the caller knows about the zap a receipt should describe. Every
/// field that is set must match the zap request inside the receipt.
#[derive(Debug, Default, Clone, Copy)]
pub struct ZapExpectation<'a> {
    /// The note the zap request must reference with an `e` tag.
    pub target_event: Option<&'a EventId>,
    /// The profile the zap request must reference with its `p` tag.
    pub target_pubkey: Option<&'a PublicKey>,
    /// The set of allowed recipient pubkeys (event author plus any NIP-57
    /// `zap` split recipients). When `Some`, fails closed if empty or if the
    /// zap request's `p` tag is not in the slice.
    pub allowed_recipients: Option<&'a [PublicKey]>,
    /// The addressable coordinate (`kind:pubkey:d`) the zap request must
    /// reference with an `a` tag.
    pub target_coordinate: Option<&'a str>,
}

/// Compute the deduplicated set of allowed NIP-57 zap recipients for `event`:
/// always includes `event.pubkey` plus any valid pubkeys declared in NIP-57
/// `["zap", pubkey, relay, weight]` split tags.
pub fn allowed_zap_recipients(event: &Event) -> Vec<PublicKey> {
    let mut recipients = vec![event.pubkey];
    for split in nostrblue_protocol::zap_splits::parse_zap_splits(event.tags.as_slice()) {
        if let Ok(pk) = PublicKey::parse(&split.pubkey_hex)
            && !recipients.contains(&pk)
        {
            recipients.push(pk);
        }
    }
    recipients
}

/// A receipt that passed every check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedZap {
    /// Invoice amount in millisatoshis — the only amount that may be
    /// displayed or counted for this zap.
    pub amount_msats: u64,
    /// Author of the zap request (the zapper). `None` for anonymous zaps,
    /// whose request carries an `anon` tag.
    pub sender: Option<PublicKey>,
    /// The profile the zap request names as recipient.
    pub recipient: PublicKey,
}

impl VerifiedZap {
    /// Amount in whole satoshis (rounded up, matching how invoice amounts
    /// are displayed elsewhere in the app).
    pub fn amount_sats(&self) -> u64 {
        self.amount_msats.div_ceil(1000)
    }
}

/// Why a receipt was not accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZapError {
    /// The event is not a kind-9735 receipt.
    NotZapReceipt,
    /// A required tag is missing.
    MissingTag(&'static str),
    /// The `bolt11` tag is not a signature-valid invoice.
    InvalidBolt11,
    /// The `description` tag is not a signature-valid kind-9734 request.
    InvalidZapRequest,
    /// The invoice is not denominated in Bitcoin (testnet/signet/regtest).
    NotBitcoin,
    /// The invoice's `description_hash` is not `sha256(description)`.
    DescriptionHashMismatch,
    /// The invoice amount differs from the zap request's `amount` tag.
    AmountMismatch,
    /// The zap request does not reference the caller's note and/or profile.
    TargetMismatch,
    /// The recipient's LNURL provider key is not known yet; re-evaluate later.
    UnboundSigner,
    /// The recipient has no LNURL provider key, so no receipt can be valid.
    NoProviderKey,
    /// The receipt is not signed by the recipient's LNURL provider.
    ReceiptSignerMismatch,
}

/// Return the trimmed, lowercased `bolt11` tag from a verified zap receipt so
/// callers (such as NIP-75 zap goal tallies) can deduplicate duplicate receipts
/// for the same Lightning invoice without inspecting raw tags outside the verifier.
pub fn normalized_receipt_bolt11(receipt: &Event) -> Option<String> {
    let trimmed = tag_content(receipt, "bolt11")?.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_ascii_lowercase())
}

fn tag_content<'a>(event: &'a Event, name: &str) -> Option<&'a str> {
    event
        .tags
        .iter()
        .find(|tag| tag.kind() == name)
        .and_then(|tag| tag.content())
}

/// The zap request embedded in a receipt's `description` tag, parsed and
/// signature-verified.
pub fn zap_request_from_receipt(receipt: &Event) -> Result<Event, ZapError> {
    if receipt.kind != Kind::ZapReceipt {
        return Err(ZapError::NotZapReceipt);
    }
    receipt.verify().map_err(|_| ZapError::ReceiptSignerMismatch)?;
    let description = tag_content(receipt, "description").ok_or(ZapError::MissingTag("description"))?;
    let request = Event::from_json(description).map_err(|_| ZapError::InvalidZapRequest)?;
    if request.kind != Kind::ZapRequest {
        return Err(ZapError::InvalidZapRequest);
    }
    request.verify().map_err(|_| ZapError::InvalidZapRequest)?;
    Ok(request)
}

/// The recipient (`p` tag) named by the zap request inside a receipt.
///
/// Returns `None` when the receipt carries no valid zap request; it does not
/// bind the receipt to a payment (use [`verify_zap_receipt`] for that).
pub fn zap_receipt_recipient(receipt: &Event) -> Option<PublicKey> {
    zap_request_from_receipt(receipt).ok()?.tags.public_keys().next()
}

/// Verify a kind-9735 zap receipt against `expected`.
///
/// Returns the verified amount and identities on success. On
/// [`ZapError::UnboundSigner`] the caller should ask
/// [`crate::services::payments::lnurl::resolve_lnurl_pubkey`] (async paths)
/// or [`crate::services::payments::lnurl::request_lnurl_pubkey_resolution`]
/// (sync paths) to resolve the recipient's provider key and evaluate again.
pub fn verify_zap_receipt(receipt: &Event, expected: &ZapExpectation<'_>) -> Result<VerifiedZap, ZapError> {
    let request = zap_request_from_receipt(receipt)?;
    let description = tag_content(receipt, "description").ok_or(ZapError::MissingTag("description"))?;
    let bolt11 = tag_content(receipt, "bolt11").ok_or(ZapError::MissingTag("bolt11"))?;

    // Parsing a bolt11 string verifies the invoice's recovery signature.
    let invoice: Bolt11Invoice = bolt11.parse().map_err(|_| ZapError::InvalidBolt11)?;
    if invoice.currency() != Currency::Bitcoin {
        return Err(ZapError::NotBitcoin);
    }
    // A NIP-57 zap invoice always carries a description *hash* — the hash of
    // the zap request JSON; a plain-description invoice is not one.
    match invoice.description() {
        Bolt11InvoiceDescriptionRef::Hash(hash)
            if *hash == lightning_invoice::Sha256(Sha256::hash(description.as_bytes())) => {}
        _ => return Err(ZapError::DescriptionHashMismatch),
    }

    // Per NIP-57, the bolt11 invoice is the authoritative amount and MUST
    // specify an amount; the zap request's `amount` tag is optional, and when
    // present MUST match the invoice amount exactly.
    let invoice_msats = invoice
        .amount_milli_satoshis()
        .filter(|&msats| msats > 0)
        .ok_or(ZapError::AmountMismatch)?;
    if let Some(amount_tag) = request.tags.iter().find(|tag| tag.kind() == "amount") {
        let request_amount: u64 = amount_tag
            .content()
            .and_then(|amount| amount.parse().ok())
            .ok_or(ZapError::InvalidZapRequest)?;
        if invoice_msats != request_amount {
            return Err(ZapError::AmountMismatch);
        }
    }

    // Per NIP-57 (`E9`), a zap request MUST target at most one event (`e` tag)
    // and at most one addressable coordinate (`a` tag); rejecting multi-`e` /
    // multi-`a` requests prevents a single 1-sat zap from amplifying totals
    // across dozens of unrelated notes.
    let mut e_tags = request.tags.event_ids();
    if let Some(first_e) = e_tags.next()
        && e_tags.any(|other| other != first_e)
    {
        return Err(ZapError::InvalidZapRequest);
    }
    let mut a_tags = request
        .tags
        .iter()
        .filter(|tag| tag.kind() == "a")
        .filter_map(|tag| tag.content());
    if let Some(first_a) = a_tags.next()
        && a_tags.any(|other| other != first_a)
    {
        return Err(ZapError::InvalidZapRequest);
    }

    if let Some(target) = expected.target_event
        && !request.tags.event_ids().any(|id| id == *target) {
            return Err(ZapError::TargetMismatch);
        }
    if let Some(expected_coord) = expected.target_coordinate {
        let has_matching_coord = request
            .tags
            .iter()
            .any(|tag| tag.kind() == "a" && tag.content() == Some(expected_coord));
        if !has_matching_coord {
            return Err(ZapError::TargetMismatch);
        }
    }
    // Per NIP-57, a zap request must name a single unambiguous recipient `p` tag,
    // and if the outer kind-9735 receipt carries a `p` tag it must agree.
    let mut p_tags = request.tags.public_keys();
    let recipient = p_tags.next().ok_or(ZapError::InvalidZapRequest)?;
    if p_tags.any(|other| other != recipient) {
        return Err(ZapError::InvalidZapRequest);
    }
    if let Some(receipt_p) = receipt.tags.public_keys().next()
        && receipt_p != recipient
    {
        return Err(ZapError::TargetMismatch);
    }
    if let Some(target) = expected.target_pubkey
        && recipient != *target {
            return Err(ZapError::TargetMismatch);
        }
    if let Some(allowed) = expected.allowed_recipients
        && (allowed.is_empty() || !allowed.contains(&recipient))
    {
        return Err(ZapError::TargetMismatch);
    }

    match cached_lnurl_pubkey(&recipient) {
        LnurlPubkeyLookup::Known(Some(provider)) => {
            if receipt.pubkey != provider {
                return Err(ZapError::ReceiptSignerMismatch);
            }
        }
        LnurlPubkeyLookup::Known(None) => return Err(ZapError::NoProviderKey),
        LnurlPubkeyLookup::Unknown => return Err(ZapError::UnboundSigner),
    }

    let anonymous = request.tags.iter().any(|tag| tag.kind() == "anon");
    Ok(VerifiedZap {
        amount_msats: invoice_msats,
        sender: (!anonymous).then_some(request.pubkey),
        recipient,
    })
}

/// Receipt fixtures for the verifier's consumers (test-only): the same
/// invoice, request and receipt builders its own tests use.
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures {
    use super::*;
    use bitcoin::secp256k1::{Message, Secp256k1, SecretKey, ecdsa::RecoverableSignature};
    use bitcoin::hashes::sha256::Hash as Sha256;
    use lightning_invoice::{Currency, InvoiceBuilder, PaymentSecret};
    use nostr::event::FinalizeEvent;
    use nostr::nips::nip01::Coordinate;
    use nostr::key::Keys;
    use nostr::nips::nip57::ZapRequestData;
    use nostr_sdk::prelude::{EventBuilder, IntoEventBuilder, RelayUrl, Tag};
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};

    /// Receipts are verified against the process-wide provider-key cache,
    /// so tests seed it directly for the recipient they use.
    pub fn seed_provider_key(recipient: &PublicKey, provider: Option<PublicKey>) {
        crate::services::payments::lnurl::remember_lnurl_pubkey_for_tests(*recipient, provider);
    }

    /// Recipients seeded by a test, so later tests can clear them.
    fn seeded() -> &'static Mutex<HashSet<PublicKey>> {
        static SEEDED: OnceLock<Mutex<HashSet<PublicKey>>> = OnceLock::new();
        SEEDED.get_or_init(|| Mutex::new(HashSet::new()))
    }

    pub fn clear_seeded() {
        let keys: Vec<PublicKey> = seeded().lock().unwrap().drain().collect();
        for key in keys {
            crate::services::payments::lnurl::forget_lnurl_pubkey_for_tests(&key);
        }
    }

    /// Build a bolt11 invoice whose `description_hash` is `sha256(description)`
    /// and whose amount is `msats`, signed with a fixed key.
    pub fn invoice(msats: u64, description: &str, currency: Currency) -> String {
        let secp = Secp256k1::new();
        let secret = SecretKey::from_slice(&[0x11; 32]).unwrap();
        InvoiceBuilder::new(currency)
            .amount_milli_satoshis(msats)
            .description_hash(Sha256::hash(description.as_bytes()))
            .payment_hash(Sha256::hash(b"zap test payment preimage"))
            .payment_secret(PaymentSecret([0x22; 32]))
            // Explicit timestamp: `current_timestamp()` is `std`-gated in
            // lightning-invoice and absent on the mobile feature sets.
            .duration_since_epoch(std::time::Duration::from_secs(1_700_000_000))
            .min_final_cltv_expiry_delta(40)
            .build_signed(|hash: &Message| -> RecoverableSignature {
                secp.sign_ecdsa_recoverable(hash, &secret)
            })
            .unwrap()
            .to_string()
    }

    /// Build a receipt around a zap request, signed by `signer`.
    pub fn receipt(
        signer: &Keys,
        request: &Event,
        bolt11: Option<String>,
        description: Option<String>,
    ) -> Event {
        let mut tags: Vec<Tag> = Vec::new();
        if let Some(recipient) = request.tags.public_keys().next() {
            tags.push(Tag::public_key(recipient));
        }
        if let Some(bolt11) = bolt11 {
            tags.push(Tag::parse(["bolt11", &bolt11]).unwrap());
        }
        if let Some(description) = description {
            tags.push(Tag::parse(["description", &description]).unwrap());
        }
        EventBuilder::new(Kind::ZapReceipt, "")
            .tags(tags)
            .finalize(signer)
            .unwrap()
    }

    pub fn zap_request(zapper: &Keys, recipient: &PublicKey, note: Option<EventId>, msats: u64) -> Event {
        let relay = RelayUrl::parse("wss://relay.example").unwrap();
        let mut data = ZapRequestData::new(*recipient, [relay]);
        data = data.amount(msats);
        if let Some(note) = note {
            data = data.event_id(note);
        }
        data.into_event_builder().finalize(zapper).unwrap()
    }

    /// A zap request naming an addressable event (an `a` tag) — the shape
    /// of a zap to a recipe or a track.
    pub fn zap_request_for_coordinate(
        zapper: &Keys,
        recipient: &PublicKey,
        coordinate: &Coordinate,
        msats: u64,
    ) -> Event {
        let relay = RelayUrl::parse("wss://relay.example").unwrap();
        ZapRequestData::new(*recipient, [relay])
            .amount(msats)
            .event_coordinate(coordinate.clone())
            .into_event_builder()
            .finalize(zapper)
            .unwrap()
    }

    /// A zap request carrying `["poll_option", "<option>"]` for a zap poll.
    pub fn zap_request_for_option(
        zapper: &Keys,
        recipient: &PublicKey,
        note: EventId,
        option: u32,
        msats: u64,
    ) -> Event {
        let relay = RelayUrl::parse("wss://relay.example").unwrap();
        ZapRequestData::new(*recipient, [relay])
            .amount(msats)
            .event_id(note)
            .into_event_builder()
            .tag(Tag::custom("poll_option", [option.to_string()]))
            .finalize(zapper)
            .unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;
    use lightning_invoice::Currency;
    use nostr::event::FinalizeEvent;
    use nostr::key::Keys;
    use nostr_sdk::prelude::{EventBuilder, Kind, Tag};

    struct Fixture {
        receipt: Event,
        request_json: String,
        recipient: PublicKey,
        zapper: Keys,
        note: EventId,
    }

    fn fixture(provider: &Keys) -> Fixture {
        let recipient = Keys::generate();
        let zapper = Keys::generate();
        let note = EventId::from_slice(&[0x42; 32]).unwrap();
        let request = zap_request(&zapper, &recipient.public_key(), Some(note), 21_000);
        let request_json = request.as_json();
        let bolt11 = invoice(21_000, &request_json, Currency::Bitcoin);
        let receipt = receipt(provider, &request, Some(bolt11), Some(request_json.clone()));
        Fixture {
            receipt,
            request_json,
            recipient: recipient.public_key(),
            zapper,
            note,
        }
    }

    fn expected(fx: &Fixture) -> ZapExpectation<'_> {
        ZapExpectation {
            target_event: Some(&fx.note),
            target_pubkey: Some(&fx.recipient),
            allowed_recipients: None,
            target_coordinate: None,
        }
    }

    #[test]
    fn valid_receipt_from_the_provider_is_accepted() {
        clear_seeded();
        let provider = Keys::generate();
        let fx = fixture(&provider);
        seed_provider_key(&fx.recipient, Some(provider.public_key()));

        let verified = verify_zap_receipt(&fx.receipt, &expected(&fx)).unwrap();
        assert_eq!(verified.amount_msats, 21_000);
        assert_eq!(verified.amount_sats(), 21);
        assert_eq!(verified.sender, Some(fx.zapper.public_key()));
        assert_eq!(verified.recipient, fx.recipient);
        assert_eq!(zap_receipt_recipient(&fx.receipt), Some(fx.recipient));
        clear_seeded();
    }

    #[test]
    fn receipt_signed_by_anyone_else_is_rejected() {
        clear_seeded();
        let provider = Keys::generate();
        let fx = fixture(&provider);
        seed_provider_key(&fx.recipient, Some(provider.public_key()));

        // The same payload re-signed by an impostor: this is the forged
        // receipt an attacker can produce without paying anything.
        let impostor = Keys::generate();
        let tags = vec![
            Tag::parse(["bolt11", &invoice(21_000, &fx.request_json, Currency::Bitcoin)]).unwrap(),
            Tag::parse(["description", &fx.request_json]).unwrap(),
        ];
        let forged = EventBuilder::new(Kind::ZapReceipt, "")
            .tags(tags)
            .finalize(&impostor)
            .unwrap();
        assert_eq!(
            verify_zap_receipt(&forged, &expected(&fx)).unwrap_err(),
            ZapError::ReceiptSignerMismatch
        );
        clear_seeded();
    }

    #[test]
    fn unresolved_recipient_is_unbound_not_accepted() {
        clear_seeded();
        let provider = Keys::generate();
        let fx = fixture(&provider);
        assert_eq!(
            verify_zap_receipt(&fx.receipt, &expected(&fx)).unwrap_err(),
            ZapError::UnboundSigner
        );
        clear_seeded();
    }

    #[test]
    fn recipient_without_provider_key_has_no_valid_receipts() {
        clear_seeded();
        let provider = Keys::generate();
        let fx = fixture(&provider);
        seed_provider_key(&fx.recipient, None);
        assert_eq!(
            verify_zap_receipt(&fx.receipt, &expected(&fx)).unwrap_err(),
            ZapError::NoProviderKey
        );
        clear_seeded();
    }

    #[test]
    fn testnet_invoice_is_rejected() {
        clear_seeded();
        let provider = Keys::generate();
        let fx = fixture(&provider);
        seed_provider_key(&fx.recipient, Some(provider.public_key()));

        let testnet = receipt(
            &provider,
            &zap_request(&fx.zapper, &fx.recipient, Some(fx.note), 21_000),
            Some(invoice(21_000, &fx.request_json, Currency::BitcoinTestnet)),
            Some(fx.request_json.clone()),
        );
        assert_eq!(verify_zap_receipt(&testnet, &expected(&fx)).unwrap_err(), ZapError::NotBitcoin);
        clear_seeded();
    }

    #[test]
    fn description_hash_mismatch_is_rejected() {
        clear_seeded();
        let provider = Keys::generate();
        let mut fx = fixture(&provider);
        seed_provider_key(&fx.recipient, Some(provider.public_key()));

        // Invoice minted for a different zap request than the one embedded.
        let other = zap_request(&fx.zapper, &fx.recipient, Some(fx.note), 21_000);
        assert_ne!(other.as_json(), fx.request_json);
        let other_json = other.as_json();
        fx.receipt = receipt(
            &provider,
            &other,
            Some(invoice(21_000, &fx.request_json, Currency::Bitcoin)),
            Some(other_json),
        );
        assert_eq!(
            verify_zap_receipt(&fx.receipt, &expected(&fx)).unwrap_err(),
            ZapError::DescriptionHashMismatch
        );
        clear_seeded();
    }

    #[test]
    fn inflated_amount_is_rejected() {
        clear_seeded();
        let provider = Keys::generate();
        let fx = fixture(&provider);
        seed_provider_key(&fx.recipient, Some(provider.public_key()));

        // The receipt claims 1,000,000 msats; the invoice is for 21,000.
        let inflated_request = zap_request(&fx.zapper, &fx.recipient, Some(fx.note), 1_000_000);
        let inflated = receipt(
            &provider,
            &inflated_request,
            Some(invoice(21_000, &inflated_request.as_json(), Currency::Bitcoin)),
            Some(inflated_request.as_json()),
        );
        assert_eq!(
            verify_zap_receipt(&inflated, &expected(&fx)).unwrap_err(),
            ZapError::AmountMismatch
        );
        // And an invoice whose amount disagrees with its own request.
        let mismatched = receipt(
            &provider,
            &zap_request(&fx.zapper, &fx.recipient, Some(fx.note), 21_000),
            Some(invoice(1_000, &fx.request_json, Currency::Bitcoin)),
            Some(fx.request_json.clone()),
        );
        assert_eq!(
            verify_zap_receipt(&mismatched, &expected(&fx)).unwrap_err(),
            ZapError::AmountMismatch
        );
        clear_seeded();
    }

    #[test]
    fn unsigned_or_malformed_zap_request_is_rejected() {
        clear_seeded();
        let provider = Keys::generate();
        let fx = fixture(&provider);
        seed_provider_key(&fx.recipient, Some(provider.public_key()));

        // Request JSON with a corrupted signature.
        let mut corrupted: serde_json::Value = serde_json::from_str(&fx.request_json).unwrap();
        corrupted["sig"] = serde_json::Value::String("0".repeat(128));
        let corrupted = corrupted.to_string();
        let bad = receipt(
            &provider,
            &zap_request(&fx.zapper, &fx.recipient, Some(fx.note), 21_000),
            Some(invoice(21_000, &corrupted, Currency::Bitcoin)),
            Some(corrupted),
        );
        assert_eq!(
            verify_zap_receipt(&bad, &expected(&fx)).unwrap_err(),
            ZapError::InvalidZapRequest
        );

        // Missing tags.
        let no_bolt11 = receipt(&provider, &zap_request(&fx.zapper, &fx.recipient, Some(fx.note), 21_000), None, Some(fx.request_json.clone()));
        assert_eq!(
            verify_zap_receipt(&no_bolt11, &expected(&fx)).unwrap_err(),
            ZapError::MissingTag("bolt11")
        );
        let no_description = receipt(&provider, &zap_request(&fx.zapper, &fx.recipient, Some(fx.note), 21_000), Some(invoice(21_000, &fx.request_json, Currency::Bitcoin)), None);
        assert_eq!(
            verify_zap_receipt(&no_description, &expected(&fx)).unwrap_err(),
            ZapError::MissingTag("description")
        );

        // Not a receipt at all.
        let not_receipt = EventBuilder::new(Kind::TextNote, "hello").finalize(&provider).unwrap();
        assert_eq!(
            verify_zap_receipt(&not_receipt, &expected(&fx)).unwrap_err(),
            ZapError::NotZapReceipt
        );
        clear_seeded();
    }

    #[test]
    fn receipt_for_another_note_or_profile_is_rejected() {
        clear_seeded();
        let provider = Keys::generate();
        let fx = fixture(&provider);
        seed_provider_key(&fx.recipient, Some(provider.public_key()));

        let other_note = EventId::from_slice(&[0x99; 32]).unwrap();
        assert_eq!(
            verify_zap_receipt(
                &fx.receipt,
                &ZapExpectation {
                    target_event: Some(&other_note),
                    target_pubkey: Some(&fx.recipient),
                    ..Default::default()
                }
            )
            .unwrap_err(),
            ZapError::TargetMismatch
        );
        let other_profile = Keys::generate().public_key();
        assert_eq!(
            verify_zap_receipt(
                &fx.receipt,
                &ZapExpectation {
                    target_event: Some(&fx.note),
                    target_pubkey: Some(&other_profile),
                    ..Default::default()
                }
            )
            .unwrap_err(),
            ZapError::TargetMismatch
        );
        // `allowed_recipients` accepts author/split recipients and fails closed on empty/unrelated.
        let split_peer = Keys::generate().public_key();
        assert!(verify_zap_receipt(
            &fx.receipt,
            &ZapExpectation {
                target_event: Some(&fx.note),
                allowed_recipients: Some(&[split_peer, fx.recipient]),
                ..Default::default()
            }
        )
        .is_ok());
        assert_eq!(
            verify_zap_receipt(
                &fx.receipt,
                &ZapExpectation {
                    target_event: Some(&fx.note),
                    allowed_recipients: Some(&[other_profile]),
                    ..Default::default()
                }
            )
            .unwrap_err(),
            ZapError::TargetMismatch
        );
        assert_eq!(
            verify_zap_receipt(
                &fx.receipt,
                &ZapExpectation {
                    target_event: Some(&fx.note),
                    allowed_recipients: Some(&[]),
                    ..Default::default()
                }
            )
            .unwrap_err(),
            ZapError::TargetMismatch
        );
        // Without expectations the intrinsic checks and signer binding still hold.
        assert!(verify_zap_receipt(&fx.receipt, &ZapExpectation::default()).is_ok());
        clear_seeded();
    }

    #[test]
    fn anonymous_zaps_report_no_sender() {
        clear_seeded();
        let provider = Keys::generate();
        let fx = fixture(&provider);
        seed_provider_key(&fx.recipient, Some(provider.public_key()));

        let anonymous = EventBuilder::new(Kind::ZapRequest, "")
            .tags(vec![
                Tag::parse(["p", &fx.recipient.to_hex()]).unwrap(),
                Tag::parse(["amount", "21000"]).unwrap(),
                Tag::parse(["relays", "wss://relay.example"]).unwrap(),
                Tag::parse(["anon"]).unwrap(),
            ])
            .finalize(&fx.zapper)
            .unwrap();
        let anonymous_json = anonymous.as_json();
        let receipt = receipt(
            &provider,
            &anonymous,
            Some(invoice(21_000, &anonymous_json, Currency::Bitcoin)),
            Some(anonymous_json),
        );
        let verified = verify_zap_receipt(&receipt, &ZapExpectation::default()).unwrap();
        assert_eq!(verified.sender, None);
        assert_eq!(verified.amount_msats, 21_000);
        clear_seeded();
    }

    #[test]
    fn amounts_round_up_to_whole_sats_like_the_rest_of_the_app() {
        let verified = VerifiedZap {
            amount_msats: 1,
            sender: None,
            recipient: Keys::generate().public_key(),
        };
        assert_eq!(verified.amount_sats(), 1);
        let verified = VerifiedZap {
            amount_msats: 2_099,
            sender: None,
            recipient: Keys::generate().public_key(),
        };
        assert_eq!(verified.amount_sats(), 3);
    }

    #[test]
    fn zap_request_without_amount_tag_uses_invoice_amount() {
        clear_seeded();
        let provider = Keys::generate();
        let recipient = Keys::generate();
        let zapper = Keys::generate();
        seed_provider_key(&recipient.public_key(), Some(provider.public_key()));

        let request = EventBuilder::new(Kind::ZapRequest, "")
            .tags(vec![
                Tag::parse(["p", &recipient.public_key().to_hex()]).unwrap(),
                Tag::parse(["relays", "wss://relay.example"]).unwrap(),
            ])
            .finalize(&zapper)
            .unwrap();
        let request_json = request.as_json();
        let bolt11 = invoice(42_000, &request_json, Currency::Bitcoin);
        let rec = receipt(&provider, &request, Some(bolt11), Some(request_json));

        let verified = verify_zap_receipt(&rec, &ZapExpectation::default()).unwrap();
        assert_eq!(verified.amount_msats, 42_000);
        assert_eq!(verified.amount_sats(), 42);
        clear_seeded();
    }

    #[test]
    fn target_coordinate_is_verified_when_expected() {
        use nostr::nips::nip01::Coordinate;

        clear_seeded();
        let provider = Keys::generate();
        let recipient = Keys::generate();
        let zapper = Keys::generate();
        seed_provider_key(&recipient.public_key(), Some(provider.public_key()));

        let coord = Coordinate::new(Kind::LongFormTextNote, recipient.public_key())
            .identifier("my-article");
        let coord_str = coord.to_string();
        let request = zap_request_for_coordinate(&zapper, &recipient.public_key(), &coord, 10_000);
        let request_json = request.as_json();
        let bolt11 = invoice(10_000, &request_json, Currency::Bitcoin);
        let rec = receipt(&provider, &request, Some(bolt11), Some(request_json));

        let ok = verify_zap_receipt(
            &rec,
            &ZapExpectation {
                target_pubkey: Some(&recipient.public_key()),
                target_coordinate: Some(&coord_str),
                ..Default::default()
            },
        );
        assert!(ok.is_ok());

        let mismatch = verify_zap_receipt(
            &rec,
            &ZapExpectation {
                target_pubkey: Some(&recipient.public_key()),
                target_coordinate: Some("30023:0000:other"),
                ..Default::default()
            },
        );
        assert_eq!(mismatch.unwrap_err(), ZapError::TargetMismatch);
        clear_seeded();
    }

    #[test]
    fn receipt_mismatched_outer_p_tag_is_rejected() {
        clear_seeded();
        let provider = Keys::generate();
        let fx = fixture(&provider);
        seed_provider_key(&fx.recipient, Some(provider.public_key()));

        let wrong_recipient = Keys::generate().public_key();
        let tags = vec![
            Tag::public_key(wrong_recipient),
            Tag::parse(["bolt11", &invoice(21_000, &fx.request_json, Currency::Bitcoin)]).unwrap(),
            Tag::parse(["description", &fx.request_json]).unwrap(),
        ];
        let mismatched = EventBuilder::new(Kind::ZapReceipt, "")
            .tags(tags)
            .finalize(&provider)
            .unwrap();
        assert_eq!(
            verify_zap_receipt(&mismatched, &expected(&fx)).unwrap_err(),
            ZapError::TargetMismatch
        );
        clear_seeded();
    }
}
