use std::collections::BTreeMap;

use crate::components::icons::{
    AlertTriangleIcon, BchIcon, BoltIcon, CheckCircleIcon, ChevronDownIcon, ChevronUpIcon,
    EditIcon, PlusIcon, XIcon,
};
use crate::components::photo_crop_modal::CropPreset;
use crate::components::MediaUploader;
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::stores::{
    auth_store, bolt12_store, nostr_client, payto_targets_cache, profiles, publish_queue,
};
use crate::utils::nips::{nip39, nipa3::PayToTarget};
use dioxus::prelude::*;
use nostr::event::{EventBuilder, Kind};
use nostr::nips::nip01::Metadata;
use nostr::nips::nip19::ToBech32;
use nostrblue_protocol::bch_tips::{
    build_legacy_bch_address_tags, normalize_cashaddr, strip_cashaddr_prefix,
};
use nostrblue_protocol::nip99_commerce::format_sats_exact;
use nostrblue_protocol::nips::bolt12;
use crate::components::modal::DialogTitle;
use crate::components::Modal;
use crate::components::modal::ModalSize;

/// Maximum length for the kind-0 `pronouns` custom metadata field.
const MAX_PRONOUNS_LEN: usize = 32;

/// Validate and resolve the optional `lud06` (bech32 LNURL-pay) field.
///
/// Preserves untouched existing values verbatim, clears only when explicitly
/// emptied, and validates the `lnurl1…` prefix and bech32 structure on edits.
fn validate_lud06_input(raw: &str, original: Option<&str>) -> Result<Option<String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let prev_trimmed = original.map(str::trim).unwrap_or("");
    if trimmed == prev_trimmed {
        return Ok(original
            .map(str::to_string)
            .filter(|s| !s.trim().is_empty()));
    }
    if !trimmed.to_ascii_lowercase().starts_with("lnurl1") {
        return Err("Invalid LNURL (lud06): expected a string starting with lnurl1…".to_string());
    }
    crate::services::payments::lnurl::decode_lud06(trimmed).map_err(|_| {
        "Invalid LNURL (lud06): must be a valid bech32-encoded lnurl1… string".to_string()
    })?;
    Ok(Some(trimmed.to_string()))
}

/// Apply the `pronouns` field onto `custom` metadata while preserving every
/// unrelated unknown kind-0 field.
fn apply_pronouns_to_custom(
    custom: &mut BTreeMap<String, serde_json::Value>,
    raw_pronouns: &str,
    original_pronouns: &str,
) -> Result<String, String> {
    let trimmed = raw_pronouns.trim();
    if trimmed.len() > MAX_PRONOUNS_LEN {
        return Err(format!(
            "Pronouns must be {MAX_PRONOUNS_LEN} characters or fewer."
        ));
    }
    let changed = trimmed != original_pronouns.trim();
    if !trimmed.is_empty() {
        custom.insert(
            "pronouns".to_string(),
            serde_json::Value::String(trimmed.to_string()),
        );
    } else if changed {
        custom.remove("pronouns");
    }
    Ok(trimmed.to_string())
}

/// Validate, canonicalize, and append a mainnet BOLT12 offer (`lno1…`) into
/// an in-progress `kind:10058` offer list while rejecting duplicates.
fn add_validated_bolt12_offer(existing: &mut Vec<String>, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a BOLT12 offer starting with lno1…".to_string());
    }
    let canonical = bolt12::canonicalize_mainnet_bolt12_offer(trimmed)?;
    if existing
        .iter()
        .any(|item| item.eq_ignore_ascii_case(&canonical))
    {
        return Err("This BOLT12 offer is already in your list.".to_string());
    }
    existing.push(canonical.clone());
    Ok(canonical)
}

/// Format a compact human-readable amount badge for a decoded BOLT12 offer.
fn format_bolt12_offer_badge(offer: &str) -> String {
    match bolt12::decode_bolt12_offer(offer) {
        Ok(summary) => {
            if let Some(msats) = summary.amount_msat {
                if msats.is_multiple_of(1_000) {
                    format_sats_exact(msats / 1_000)
                } else {
                    format!("{msats} msat")
                }
            } else if let (Some(curr), Some(raw_amt)) = (summary.currency, summary.raw_amount) {
                format!("{raw_amt} {curr}")
            } else {
                "Amountless".to_string()
            }
        }
        Err(_) => "Offer".to_string(),
    }
}

/// Shorten a long `lno1…` string for compact list display.
fn shorten_bolt12_offer(offer: &str) -> String {
    if offer.is_ascii() && offer.len() > 36 {
        format!("{}…{}", &offer[..20], &offer[offer.len() - 12..])
    } else {
        offer.to_string()
    }
}

/// One editable row in the payment-addresses section.
#[derive(Clone, Debug, PartialEq)]
struct PayToEditorRow {
    key: u32,
    /// Canonical type key, `custom`, a free-text type, or empty.
    payto_type: String,
    address: String,
}

#[derive(Props, Clone, PartialEq)]
pub struct ProfileEditorModalProps {
    /// Signal to control modal visibility
    pub show: Signal<bool>,
}
#[component]
pub fn ProfileEditorModal(mut props: ProfileEditorModalProps) -> Element {
    let open = use_signal(|| true);
    let mut name = use_signal(String::new);
    let mut display_name = use_signal(String::new);
    let mut pronouns = use_signal(String::new);
    let mut original_pronouns = use_signal(String::new);
    let mut about = use_signal(String::new);
    let mut picture = use_signal(String::new);
    let mut banner = use_signal(String::new);
    let mut website = use_signal(String::new);
    let mut nip05 = use_signal(String::new);
    let mut lud16 = use_signal(String::new);
    let mut lud06 = use_signal(String::new);
    let mut original_lud06 = use_signal(|| Option::<String>::None);
    let mut clink_offer_input = use_signal(String::new);
    let mut original_clink_offer = use_signal(String::new);
    let mut bolt12_offers = use_signal(Vec::<String>::new);
    let mut original_bolt12_offers = use_signal(Vec::<String>::new);
    let mut new_bolt12_offer_input = use_signal(String::new);
    let mut bolt12_input_error = use_signal(|| None::<String>);
    let mut bolt12_section_open = use_signal(|| false);
    let mut saving_bolt12_only = use_signal(|| false);
    let mut bolt12_save_status = use_signal(|| None::<Result<String, String>>);
    let mut bch_address_input = use_signal(String::new);
    let mut original_bch_address = use_signal(String::new);
    let mut sync_legacy_bch = use_signal(|| true);
    let mut original_custom_metadata = use_signal(BTreeMap::<String, serde_json::Value>::new);
    let mut is_bot = use_signal(|| false);
    let mut birthday_year = use_signal(|| None::<u16>);
    let mut birthday_month = use_signal(|| None::<u8>);
    let mut birthday_day = use_signal(|| None::<u8>);
    let mut saving = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut success = use_signal(|| false);
    let mut modal_session = use_signal(|| 0u64);
    let mut show_picture_uploader = use_signal(|| false);
    let mut show_banner_uploader = use_signal(|| false);
    let mut github_proof = use_signal(String::new);
    let mut twitter_proof = use_signal(String::new);
    let mut mastodon_proof = use_signal(String::new);
    let mut telegram_proof = use_signal(String::new);
    let mut telegram_ident = use_signal(|| None::<String>);
    let mut bluesky_proof = use_signal(String::new);
    let mut discord_proof = use_signal(String::new);
    let mut discord_ident = use_signal(|| None::<String>);
    let mut preserved_identities = use_signal(Vec::<nip39::ExternalIdentityInfo>::new);
    let mut original_identities = use_signal(Vec::<nip39::ExternalIdentityInfo>::new);
    let mut payto_rows = use_signal(Vec::<PayToEditorRow>::new);
    let mut original_payto = use_signal(Vec::<PayToTarget>::new);
    let mut payto_row_seq = use_signal(|| 0u32);
    let content_hash = use_memo(move || {
        let bot = if *is_bot.read() { "bot" } else { "human" };
        let bday = format!(
            "{:?}-{:?}-{:?}",
            *birthday_year.read(),
            *birthday_month.read(),
            *birthday_day.read()
        );
        let payto = payto_rows
            .read()
            .iter()
            .map(|r| format!("{}\x1f{}", r.payto_type, r.address))
            .collect::<Vec<_>>()
            .join("\0");
        let bolt12_joined = bolt12_offers.read().join("\0");
        calculate_multi_hash(&[
            &name.read(),
            &display_name.read(),
            &pronouns.read(),
            &about.read(),
            &picture.read(),
            &banner.read(),
            &website.read(),
            &nip05.read(),
            &lud16.read(),
            &lud06.read(),
            &clink_offer_input.read(),
            &bolt12_joined,
            &bch_address_input.read(),
            bot,
            &bday,
            &github_proof.read(),
            &twitter_proof.read(),
            &mastodon_proof.read(),
            &telegram_proof.read(),
            &bluesky_proof.read(),
            &discord_proof.read(),
            &payto,
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);
    use_effect(use_reactive(&*props.show.read(), move |is_shown| {
        if is_shown {
            modal_session.with_mut(|s| *s = s.wrapping_add(1));
            let session = *modal_session.read();
            spawn(async move {
                if let Some(pubkey) = auth_store::get_pubkey() {
                    match profiles::fetch_profile(pubkey.clone()).await {
                        Ok(profile) => {
                            if *modal_session.read() != session {
                                return;
                            }
                            let was_clean = !*unsaved.is_dirty.peek();
                            name.set(profile.name.unwrap_or_default());
                            display_name.set(profile.display_name.unwrap_or_default());
                            about.set(profile.about.unwrap_or_default());
                            picture.set(profile.picture.unwrap_or_default());
                            banner.set(profile.banner.unwrap_or_default());
                            website.set(profile.website.unwrap_or_default());
                            nip05.set(profile.nip05.unwrap_or_default());
                            lud16.set(profile.lud16.unwrap_or_default());
                            lud06.set(profile.lud06.clone().unwrap_or_default());
                            original_lud06.set(profile.lud06.clone());
                            if let Some(ref offer) = profile.clink_offer {
                                clink_offer_input.set(offer.clone());
                                original_clink_offer.set(offer.clone());
                            } else {
                                clink_offer_input.set(String::new());
                                original_clink_offer.set(String::new());
                            }
                            if let Some(ref raw_json) = profile.raw_metadata_json
                                && let Ok(parsed_meta) = Metadata::from_json(raw_json)
                            {
                                let loaded_pronouns = parsed_meta
                                    .custom
                                    .get("pronouns")
                                    .and_then(|v| v.as_str())
                                    .map(|s| s.trim().to_string())
                                    .unwrap_or_default();
                                pronouns.set(loaded_pronouns.clone());
                                original_pronouns.set(loaded_pronouns);
                                original_custom_metadata.set(parsed_meta.custom);
                            } else {
                                pronouns.set(String::new());
                                original_pronouns.set(String::new());
                                original_custom_metadata.set(BTreeMap::new());
                            }
                            if let Some(ref kind0_bch) = profile.bch_address
                                && let Ok(norm) = normalize_cashaddr(kind0_bch)
                            {
                                let bch_empty = bch_address_input.peek().trim().is_empty();
                                if bch_empty {
                                    bch_address_input.set(norm.clone());
                                    original_bch_address.set(norm);
                                }
                            }
                            is_bot.set(profile.bot.unwrap_or(false));
                            if let Some(bday) = profile.birthday {
                                birthday_year.set(bday.year);
                                birthday_month.set(bday.month);
                                birthday_day.set(bday.day);
                            } else {
                                birthday_year.set(None);
                                birthday_month.set(None);
                                birthday_day.set(None);
                            }
                            if was_clean {
                                unsaved.mark_saved(*content_hash.read());
                            }
                        }
                        Err(e) => {
                            log::error!("Failed to load profile for editing: {}", e);
                        }
                    }
                    if let Ok(identities) = nip39::fetch_external_identities(&pubkey).await {
                        if *modal_session.read() != session {
                            return;
                        }
                        let was_clean = !*unsaved.is_dirty.peek();
                        github_proof.set(String::new());
                        twitter_proof.set(String::new());
                        mastodon_proof.set(String::new());
                        telegram_proof.set(String::new());
                        telegram_ident.set(None);
                        bluesky_proof.set(String::new());
                        discord_proof.set(String::new());
                        discord_ident.set(None);
                        let mut preserved: Vec<nip39::ExternalIdentityInfo> = Vec::new();
                        let mut seen_github = false;
                        let mut seen_twitter = false;
                        let mut seen_mastodon = false;
                        let mut seen_telegram = false;
                        let mut seen_bluesky = false;
                        let mut seen_discord = false;
                        for info in &identities {
                            match info.platform.as_str() {
                                "github" if !seen_github && info.extra_values.is_empty() => {
                                    seen_github = true;
                                    github_proof.set(info.proof_url());
                                }
                                "twitter" if !seen_twitter && info.extra_values.is_empty() => {
                                    seen_twitter = true;
                                    twitter_proof.set(info.proof_url());
                                }
                                "mastodon" if !seen_mastodon && info.extra_values.is_empty() => {
                                    seen_mastodon = true;
                                    mastodon_proof.set(info.proof_url());
                                }
                                "telegram" if !seen_telegram && info.extra_values.is_empty() => {
                                    seen_telegram = true;
                                    telegram_ident.set(Some(info.ident.clone()));
                                    telegram_proof.set(info.proof_url());
                                }
                                "bluesky" if !seen_bluesky && info.extra_values.is_empty() => {
                                    seen_bluesky = true;
                                    bluesky_proof.set(info.proof_url());
                                }
                                "discord" if !seen_discord && info.extra_values.is_empty() => {
                                    seen_discord = true;
                                    discord_ident.set(Some(info.ident.clone()));
                                    discord_proof.set(info.proof_url());
                                }
                                _ => {
                                    // Preserve unknown platforms, duplicate entries, or tags with
                                    // extra NIP-39 values verbatim so saving never wipes them.
                                    preserved.push(info.clone());
                                }
                            }
                        }
                        preserved_identities.set(preserved);
                        original_identities.set(identities);
                        if was_clean {
                            unsaved.mark_saved(*content_hash.read());
                        }
                    }
                }
            });
            // Load payment targets (NIP-A3 kind 10133) in parallel; seeded
            // from cache and refreshed from the user's relays.
            spawn(async move {
                if let Some(pubkey) = auth_store::get_pubkey() {
                    payto_targets_cache::fetch_targets(pubkey.clone()).await;
                    if *modal_session.read() != session {
                        return;
                    }
                    let was_clean = !*unsaved.is_dirty.peek();
                    let targets =
                        payto_targets_cache::peek_targets(&pubkey).unwrap_or_default();
                    let nipa3_bch = targets
                        .iter()
                        .find(|t| t.payto_type == "bitcoincash")
                        .and_then(|t| normalize_cashaddr(&t.address).ok());
                    let other_targets: Vec<PayToTarget> = targets
                        .iter()
                        .filter(|t| t.payto_type != "bitcoincash")
                        .cloned()
                        .collect();
                    if let Some(bch_addr) = nipa3_bch {
                        bch_address_input.set(bch_addr.clone());
                        original_bch_address.set(bch_addr);
                    } else {
                        #[cfg(feature = "bch")]
                        if let Some(info) =
                            crate::stores::bch::fetch_recipient_bch_info(&pubkey, false).await
                            && *modal_session.read() == session
                            && let Some(addr) = info.primary_address()
                        {
                            let bch_empty = bch_address_input.peek().trim().is_empty();
                            if bch_empty {
                                bch_address_input.set(addr.to_string());
                                original_bch_address.set(addr.to_string());
                            }
                        }
                    }
                    payto_row_seq.set(other_targets.len() as u32);
                    payto_rows.set(
                        other_targets
                            .iter()
                            .enumerate()
                            .map(|(i, t)| PayToEditorRow {
                                key: i as u32,
                                payto_type: t.payto_type.clone(),
                                address: t.address.clone(),
                            })
                            .collect(),
                    );
                    original_payto.set(targets);
                    if was_clean {
                        unsaved.mark_saved(*content_hash.read());
                    }
                }
            });
            // Load BOLT12 Offer List (NIP-B1 kind:10058) in parallel; seeded
            // from cache and refreshed from the user's relays.
            new_bolt12_offer_input.set(String::new());
            bolt12_input_error.set(None);
            bolt12_save_status.set(None);
            saving_bolt12_only.set(false);
            spawn(async move {
                if let Some(pubkey) = auth_store::get_pubkey() {
                    if let Some(cached) = bolt12_store::peek_cached_bolt12_offers(&pubkey)
                        && *modal_session.read() == session
                    {
                        let was_clean = !*unsaved.is_dirty.peek();
                        if !cached.is_empty() {
                            bolt12_section_open.set(true);
                        }
                        bolt12_offers.set(cached.clone());
                        original_bolt12_offers.set(cached);
                        if was_clean {
                            unsaved.mark_saved(*content_hash.read());
                        }
                    }
                    let refreshed = bolt12_store::refresh_recipient_bolt12_offers(&pubkey).await;
                    if *modal_session.read() != session {
                        return;
                    }
                    let was_clean = !*unsaved.is_dirty.peek();
                    if !refreshed.is_empty() {
                        bolt12_section_open.set(true);
                    }
                    bolt12_offers.set(refreshed.clone());
                    original_bolt12_offers.set(refreshed);
                    if was_clean {
                        unsaved.mark_saved(*content_hash.read());
                    }
                }
            });
        } else {
            unsaved.mark_saved(*content_hash.peek());
        }
    }));
    let handle_save = move |_| {
        saving.set(true);
        error.set(None);
        success.set(false);
        spawn(async move {
            let clink_raw = clink_offer_input.read().trim().to_string();
            let normalized_clink = if clink_raw.is_empty() {
                None
            } else {
                match nostrblue_protocol::clink::ClinkPointerParser::parse_offer(&clink_raw)
                    .and_then(|o| o.encode().ok())
                {
                    Some(canon) => Some(canon),
                    None => {
                        error.set(Some("Invalid CLINK Offer pointer (expected noffer1…).".to_string()));
                        saving.set(false);
                        return;
                    }
                }
            };
            let prev_clink = original_clink_offer.read().trim().to_string();
            let clink_changed = normalized_clink.as_deref().unwrap_or("") != prev_clink.as_str();

            let pending_bolt12 = new_bolt12_offer_input.peek().trim().to_string();
            let mut resolved_bolt12_offers = bolt12_offers.peek().clone();
            if !pending_bolt12.is_empty() {
                match add_validated_bolt12_offer(&mut resolved_bolt12_offers, &pending_bolt12) {
                    Ok(_) => {
                        bolt12_offers.set(resolved_bolt12_offers.clone());
                        new_bolt12_offer_input.set(String::new());
                        bolt12_input_error.set(None);
                    }
                    Err(msg) => {
                        bolt12_section_open.set(true);
                        bolt12_input_error.set(Some(msg.clone()));
                        error.set(Some(msg));
                        saving.set(false);
                        return;
                    }
                }
            }

            let bch_raw = bch_address_input.read().trim().to_string();
            let normalized_bch = if bch_raw.is_empty() {
                None
            } else {
                match normalize_cashaddr(&bch_raw) {
                    Ok(norm) => Some(norm),
                    Err(e) => {
                        error.set(Some(format!("Invalid Bitcoin Cash address: {e}")));
                        saving.set(false);
                        return;
                    }
                }
            };
            let sync_legacy = *sync_legacy_bch.read();
            let prev_bch = original_bch_address.read().trim().to_string();
            let bch_changed = normalized_bch.as_deref().unwrap_or("") != prev_bch.as_str();

            let lud06_input = lud06.peek().clone();
            let orig_lud06 = original_lud06.peek().clone();
            let validated_lud06 = match validate_lud06_input(&lud06_input, orig_lud06.as_deref()) {
                Ok(val) => val,
                Err(msg) => {
                    error.set(Some(msg));
                    saving.set(false);
                    return;
                }
            };
            let pronouns_input = pronouns.peek().clone();
            let orig_pronouns = original_pronouns.peek().clone();

            let mut metadata = Metadata::new()
                .name(name.read().clone())
                .display_name(display_name.read().clone())
                .about(about.read().clone())
                .nip05(nip05.read().clone())
                .lud16(lud16.read().clone());
            if let Some(ref resolved_lud06) = validated_lud06 {
                metadata = metadata.lud06(resolved_lud06.clone());
            }
            // Preserve all unknown/third-party custom fields from existing `kind:0`.
            metadata.custom = original_custom_metadata.peek().clone();
            let saved_pronouns = match apply_pronouns_to_custom(
                &mut metadata.custom,
                &pronouns_input,
                &orig_pronouns,
            ) {
                Ok(p) => p,
                Err(msg) => {
                    error.set(Some(msg));
                    saving.set(false);
                    return;
                }
            };
            if let Ok(url) = nostr::types::url::Url::parse(&picture.read().clone()) {
                metadata = metadata.picture(url);
            }
            if let Ok(url) = nostr::types::url::Url::parse(&banner.read().clone()) {
                metadata = metadata.banner(url);
            }
            if let Ok(url) = nostr::types::url::Url::parse(&website.read().clone()) {
                metadata = metadata.website(url);
            }
            if *is_bot.read() {
                metadata
                    .custom
                    .insert("bot".to_string(), serde_json::Value::Bool(true));
            } else {
                metadata.custom.remove("bot");
            }
            let year = *birthday_year.read();
            let month = *birthday_month.read();
            let day = *birthday_day.read();
            if year.is_some() || month.is_some() || day.is_some() {
                let mut birthday_obj = serde_json::Map::new();
                if let Some(y) = year {
                    birthday_obj.insert("year".to_string(), serde_json::Value::Number(y.into()));
                }
                if let Some(m) = month {
                    birthday_obj.insert("month".to_string(), serde_json::Value::Number(m.into()));
                }
                if let Some(d) = day {
                    birthday_obj.insert("day".to_string(), serde_json::Value::Number(d.into()));
                }
                metadata.custom.insert(
                    "birthday".to_string(),
                    serde_json::Value::Object(birthday_obj),
                );
            } else {
                metadata.custom.remove("birthday");
            }
            let mut extra_tags: Vec<nostr::event::Tag> = Vec::new();
            if let Some(ref clink_canon) = normalized_clink {
                metadata.custom.insert(
                    "clink_offer".to_string(),
                    serde_json::Value::String(clink_canon.clone()),
                );
                extra_tags.push(nostr::event::Tag::custom(
                    "clink_offer",
                    vec![clink_canon.clone()],
                ));
            } else if clink_changed {
                metadata.custom.remove("clink_offer");
            }
            if let Some(ref bch_canon) = normalized_bch {
                if sync_legacy
                    && let Ok(bare) = strip_cashaddr_prefix(bch_canon)
                {
                    metadata.custom.insert(
                        "bch_address".to_string(),
                        serde_json::Value::String(bare),
                    );
                }
            } else if bch_changed {
                metadata.custom.remove("bch_address");
            }
            let saved_custom_metadata = metadata.custom.clone();
            match nostr_client::publish_metadata_with_extra_tags(metadata, extra_tags).await {
                Ok(_) => {
                    log::info!("Profile updated successfully");
                    original_pronouns.set(saved_pronouns);
                    original_lud06.set(validated_lud06);
                    original_custom_metadata.set(saved_custom_metadata);
                    let mut identity_errors: Vec<String> = Vec::new();
                    let mut identities_to_publish: Vec<nip39::ExternalIdentityInfo> =
                        preserved_identities.peek().clone();
                    let gh_raw = github_proof.peek().trim().to_string();
                    if !gh_raw.is_empty() {
                        match nip39::parse_github_proof_url(&gh_raw) {
                            Some(id) => identities_to_publish.push(id),
                            None => identity_errors.push("Invalid GitHub proof URL".to_string()),
                        }
                    }
                    let tw_raw = twitter_proof.peek().trim().to_string();
                    if !tw_raw.is_empty() {
                        match nip39::parse_twitter_proof_url(&tw_raw) {
                            Some(id) => identities_to_publish.push(id),
                            None => identity_errors.push("Invalid X (Twitter) proof URL".to_string()),
                        }
                    }
                    let masto_raw = mastodon_proof.peek().trim().to_string();
                    if !masto_raw.is_empty() {
                        match nip39::parse_mastodon_proof_url(&masto_raw) {
                            Some(id) => identities_to_publish.push(id),
                            None => identity_errors.push("Invalid Mastodon proof URL".to_string()),
                        }
                    }
                    let tg_raw = telegram_proof.peek().trim().to_string();
                    if !tg_raw.is_empty() {
                        let existing_tg = telegram_ident.peek().clone();
                        match nip39::parse_telegram_proof_url(&tg_raw, existing_tg.as_deref()) {
                            Some(id) => identities_to_publish.push(id),
                            None => identity_errors.push("Invalid Telegram proof URL".to_string()),
                        }
                    }
                    let bsky_raw = bluesky_proof.peek().trim().to_string();
                    if !bsky_raw.is_empty() {
                        match nip39::parse_bluesky_proof_url(&bsky_raw) {
                            Some(id) => identities_to_publish.push(id),
                            None => identity_errors.push("Invalid Bluesky proof URL".to_string()),
                        }
                    }
                    let discord_raw = discord_proof.peek().trim().to_string();
                    if !discord_raw.is_empty() {
                        let existing_dc = discord_ident.peek().clone();
                        match nip39::parse_discord_proof_url(&discord_raw, existing_dc.as_deref()) {
                            Some(id) => identities_to_publish.push(id),
                            None => identity_errors.push("Invalid Discord proof URL".to_string()),
                        }
                    }
                    if identity_errors.is_empty() {
                        let mut current_sorted = identities_to_publish.clone();
                        current_sorted.sort();
                        let mut original_sorted = original_identities.peek().clone();
                        original_sorted.sort();
                        if current_sorted != original_sorted {
                            match nip39::publish_external_identities(identities_to_publish.clone())
                                .await
                            {
                                Ok(_) => {
                                    original_identities.set(identities_to_publish);
                                }
                                Err(e) => identity_errors.push(e),
                            }
                        }
                    }
                    // Payment targets (NIP-A3 kind 10133): validate rows,
                    // keep dedicated BCH field synchronized (zero duplicate rows), and publish on change.
                    let mut payto_targets: Vec<PayToTarget> = Vec::new();
                    if let Some(ref bch_canon) = normalized_bch {
                        payto_targets.push(PayToTarget {
                            payto_type: "bitcoincash".to_string(),
                            address: bch_canon.clone(),
                        });
                    }
                    for row in payto_rows.read().iter() {
                        let address = row.address.trim().to_string();
                        if address.is_empty() && row.payto_type.trim().is_empty() {
                            continue;
                        }
                        let payto_type = crate::utils::nips::nipa3::normalize_type(&row.payto_type);
                        if payto_type == "bitcoincash" {
                            // Dedicated Bitcoin Cash field above is authoritative.
                            continue;
                        }
                        if payto_type.is_empty() || payto_type == "custom" {
                            identity_errors.push("Payment method needs a type".to_string());
                            continue;
                        }
                        if address.is_empty() {
                            identity_errors.push(format!(
                                "Payment method {} needs an address",
                                crate::utils::nips::nipa3::method_for(&payto_type)
                                    .map(|m| m.label)
                                    .unwrap_or("entry")
                            ));
                            continue;
                        }
                        if let Some(method) =
                            crate::utils::nips::nipa3::method_for(&payto_type)
                            && !method.validate(&address) {
                                identity_errors.push(format!(
                                    "Invalid {} address",
                                    method.label
                                ));
                                continue;
                            }
                        let target = PayToTarget { payto_type, address };
                        if !payto_targets.contains(&target) {
                            payto_targets.push(target);
                        }
                    }
                    if identity_errors.is_empty() {
                        let mut current_sorted = payto_targets.clone();
                        current_sorted.sort();
                        let mut original_sorted = original_payto.read().clone();
                        original_sorted.sort();
                        if current_sorted != original_sorted {
                            match crate::utils::nips::nipa3::publish_payment_targets(
                                payto_targets.clone(),
                            )
                            .await
                            {
                                Ok(_) => {
                                    if let Some(pubkey) = auth_store::get_pubkey() {
                                        payto_targets_cache::store_targets(
                                            pubkey,
                                            payto_targets.clone(),
                                        )
                                        .await;
                                    }
                                    original_payto.set(payto_targets);
                                }
                                Err(e) => identity_errors.push(e),
                            }
                        }
                        let orig_bolt12 = original_bolt12_offers.peek().clone();
                        if resolved_bolt12_offers != orig_bolt12 {
                            match bolt12_store::publish_bolt12_offer_list(
                                resolved_bolt12_offers.clone(),
                            )
                            .await
                            {
                                Ok(_) => {
                                    original_bolt12_offers.set(resolved_bolt12_offers.clone());
                                    bolt12_save_status.set(None);
                                }
                                Err(e) => {
                                    identity_errors.push(format!("BOLT12 Offers: {e}"));
                                }
                            }
                        }
                        if bch_changed && (sync_legacy || normalized_bch.is_none()) {
                            let content = normalized_bch.clone().unwrap_or_default();
                            let builder = EventBuilder::new(Kind::ApplicationSpecificData, content)
                                .tags(build_legacy_bch_address_tags());
                            if let Err(e) = publish_queue::enqueue_builder(
                                builder,
                                publish_queue::types::QueueEventType::Bch,
                            )
                            .await
                            {
                                log::warn!("Legacy kind:30078 BCH address sync skipped: {e}");
                            }
                        }
                        if bch_changed {
                            original_bch_address.set(normalized_bch.clone().unwrap_or_default());
                            #[cfg(feature = "bch")]
                            if let Some(pubkey) = auth_store::get_pubkey() {
                                crate::stores::bch::invalidate_recipient_bch_cache(&pubkey);
                                crate::stores::bch::update_bch_prefs(|p| {
                                    p.last_published_address = normalized_bch.clone();
                                });
                            }
                        }
                    }
                    if identity_errors.is_empty() {
                        unsaved.mark_saved(*content_hash.peek());
                        success.set(true);
                        let session = *modal_session.peek();
                        spawn(async move {
                            crate::platform::timer::sleep_ms(1500).await;
                            if *modal_session.peek() != session || !*props.show.peek() {
                                return;
                            }
                            props.show.set(false);
                            success.set(false);
                        });
                    } else {
                        error.set(Some(identity_errors.join(", ")));
                    }
                }
                Err(e) => {
                    log::error!("Failed to update profile: {}", e);
                    error.set(Some(e));
                }
            }
            saving.set(false);
        });
    };
    let handle_picture_uploaded = move |url: String| {
        picture.set(url);
        show_picture_uploader.set(false);
    };
    let add_payto_row = move |_| {
        let used: std::collections::HashSet<String> = payto_rows
            .read()
            .iter()
            .map(|r| r.payto_type.clone())
            .collect();
        let next_type = crate::utils::nips::nipa3::PAYMENT_METHODS
            .iter()
            .map(|m| m.type_key)
            .filter(|key| *key != "bitcoincash")
            .find(|key| !used.contains(*key))
            .map(|s| s.to_string())
            .unwrap_or_default();
        payto_row_seq.with_mut(|s| *s += 1);
        let key = *payto_row_seq.read();
        payto_rows.with_mut(|rows| {
            rows.push(PayToEditorRow {
                key,
                payto_type: next_type,
                address: String::new(),
            })
        });
    };
    let handle_banner_uploaded = move |url: String| {
        banner.set(url);
        show_banner_uploader.set(false);
    };
    let close_modal = move |_| {
        unsaved.mark_saved(*content_hash.peek());
        props.show.set(false);
        error.set(None);
        success.set(false);
        show_picture_uploader.set(false);
        show_banner_uploader.set(false);
    };
    if !*props.show.read() {
        return rsx! {
            div {}
        };
    }
    rsx! {
        Modal {
            open: open,
            size: ModalSize::Xl,
            class: "max-h-[90vh] overflow-y-auto scrollbar-styled".to_string(),
            on_close: move |_| {
                unsaved.mark_saved(*content_hash.peek());
                props.show.set(false);
                error.set(None);
                success.set(false);
                show_picture_uploader.set(false);
                show_banner_uploader.set(false);
            },
            div { class: "sticky top-0 bg-card/95 backdrop-blur-md border-b border-border px-6 py-4 flex items-center justify-between z-10",
                DialogTitle { class: "text-xl font-bold text-foreground flex items-center gap-2",
                    EditIcon { class: "w-5 h-5 text-blue-500".to_string() }
                    "Edit Profile"
                }
                button {
                    r#type: "button",
                    aria_label: "Close",
                    class: "p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                    onclick: close_modal,
                    XIcon { class: "w-5 h-5".to_string() }
                }
            }
            div { class: "p-6 space-y-6",
                div { class: "space-y-3",
                    label { class: "block text-sm font-medium text-foreground",
                        "Profile Picture"
                    }
                    if !picture.read().is_empty() {
                        div { class: "flex items-center gap-4",
                            img {
                                class: "w-24 h-24 rounded-full object-cover border border-border",
                                src: "{picture}",
                                alt: "Profile picture",
                                loading: "lazy",
                            }
                            button {
                                r#type: "button",
                                class: "px-3 py-1 text-sm text-destructive hover:bg-destructive/10 rounded-lg transition cursor-pointer",
                                onclick: move |_| {
                                    picture.set(String::new());
                                    show_picture_uploader.set(true);
                                },
                                "Remove"
                            }
                        }
                    }
                    if *show_picture_uploader.read() || picture.read().is_empty() {
                        MediaUploader {
                            accept: "image/*",
                            crop_preset: Some(CropPreset::Square),
                            auto_crop: true,
                            on_upload: handle_picture_uploaded,
                            button_label: "Upload Profile Picture",
                        }
                    } else {
                        button {
                            r#type: "button",
                            class: "px-3 py-2 bg-muted text-foreground hover:bg-accent rounded-lg text-sm transition cursor-pointer",
                            onclick: move |_| show_picture_uploader.set(true),
                            "Change Picture"
                        }
                    }
                }
                div { class: "space-y-3",
                    label { class: "block text-sm font-medium text-foreground",
                        "Banner Image"
                    }
                    if !banner.read().is_empty() {
                        div { class: "space-y-2",
                            img {
                                class: "w-full h-32 rounded-lg object-cover border border-border",
                                src: "{banner}",
                                alt: "Banner",
                                loading: "lazy",
                            }
                            button {
                                r#type: "button",
                                class: "px-3 py-1 text-sm text-destructive hover:bg-destructive/10 rounded-lg transition cursor-pointer",
                                onclick: move |_| {
                                    banner.set(String::new());
                                    show_banner_uploader.set(true);
                                },
                                "Remove"
                            }
                        }
                    }
                    if *show_banner_uploader.read() || banner.read().is_empty() {
                        MediaUploader {
                            accept: "image/*",
                            crop_preset: Some(CropPreset::Banner),
                            auto_crop: true,
                            on_upload: handle_banner_uploaded,
                            button_label: "Upload Banner",
                        }
                    } else {
                        button {
                            r#type: "button",
                            class: "px-3 py-2 bg-muted text-foreground hover:bg-accent rounded-lg text-sm transition cursor-pointer",
                            onclick: move |_| show_banner_uploader.set(true),
                            "Change Banner"
                        }
                    }
                }
                div {
                    label { class: "block text-sm font-medium text-foreground mb-2",
                        "Name"
                    }
                    input {
                        class: "w-full px-4 py-2 border border-border rounded-lg bg-background text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500 focus:border-transparent",
                        r#type: "text",
                        placeholder: "Your name",
                        value: "{name}",
                        oninput: move |evt| name.set(evt.value()),
                    }
                }
                div {
                    label { class: "block text-sm font-medium text-foreground mb-2",
                        "Display Name"
                    }
                    input {
                        class: "w-full px-4 py-2 border border-border rounded-lg bg-background text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500 focus:border-transparent",
                        r#type: "text",
                        placeholder: "Display name",
                        value: "{display_name}",
                        oninput: move |evt| display_name.set(evt.value()),
                    }
                }
                div {
                    label { class: "block text-sm font-medium text-foreground mb-2",
                        "Pronouns"
                    }
                    input {
                        class: "w-full px-4 py-2 border border-border rounded-lg bg-background text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500 focus:border-transparent",
                        r#type: "text",
                        maxlength: "32",
                        placeholder: "e.g. she/her, he/him, they/them",
                        value: "{pronouns}",
                        oninput: move |evt| pronouns.set(evt.value()),
                    }
                    p { class: "text-[11px] text-muted-foreground mt-1",
                        "Optional pronouns displayed beside your name (stored in kind:0 metadata)."
                    }
                }
                div {
                    label { class: "block text-sm font-medium text-foreground mb-2",
                        "About"
                    }
                    textarea {
                        class: "w-full px-4 py-2 border border-border rounded-lg bg-background text-foreground placeholder:text-muted-foreground resize-none focus:outline-hidden focus:ring-2 focus:ring-blue-500 focus:border-transparent",
                        rows: "4",
                        placeholder: "Tell us about yourself...",
                        value: "{about}",
                        oninput: move |evt| about.set(evt.value()),
                    }
                }
                div {
                    label { class: "block text-sm font-medium text-foreground mb-2",
                        "Website"
                    }
                    input {
                        class: "w-full px-4 py-2 border border-border rounded-lg bg-background text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500 focus:border-transparent",
                        r#type: "url",
                        placeholder: "https://example.com",
                        value: "{website}",
                        oninput: move |evt| website.set(evt.value()),
                    }
                }
                div {
                    label { class: "block text-sm font-medium text-foreground mb-2",
                        "NIP-05 Identifier"
                    }
                    input {
                        class: "w-full px-4 py-2 border border-border rounded-lg bg-background text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500 focus:border-transparent",
                        r#type: "text",
                        placeholder: "user@domain.com",
                        value: "{nip05}",
                        oninput: move |evt| nip05.set(evt.value()),
                    }
                }
                div {
                    label { class: "block text-sm font-medium text-foreground mb-2",
                        "Lightning Address"
                    }
                    input {
                        class: "w-full px-4 py-2 border border-border rounded-lg bg-background text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500 focus:border-transparent",
                        r#type: "text",
                        placeholder: "user@getalby.com",
                        value: "{lud16}",
                        oninput: move |evt| lud16.set(evt.value()),
                    }
                }
                {
                    let lud06_val = lud06.read().clone();
                    let lud06_trimmed = lud06_val.trim();
                    let lud06_prefix_invalid = !lud06_trimmed.is_empty()
                        && !lud06_trimmed.to_ascii_lowercase().starts_with("lnurl1");
                    rsx! {
                        div {
                            label { class: "block text-sm font-medium text-foreground mb-2",
                                "LNURL (lud06)"
                            }
                            input {
                                class: "w-full px-4 py-2 border border-border rounded-lg bg-background text-foreground font-mono text-xs placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500 focus:border-transparent",
                                r#type: "text",
                                placeholder: "lnurl1…",
                                value: "{lud06}",
                                oninput: move |evt| lud06.set(evt.value()),
                            }
                            if lud06_prefix_invalid {
                                p { class: "text-[11px] text-destructive mt-1",
                                    "LNURL (lud06) must start with lnurl1…"
                                }
                            } else {
                                p { class: "text-[11px] text-muted-foreground mt-1",
                                    "Optional bech32 LNURL-pay endpoint (fallback when Lightning Address is unset)."
                                }
                            }
                        }
                    }
                }
                div {
                    label { class: "block text-sm font-medium text-foreground mb-2",
                        "CLINK Payment Offer (noffer1…)"
                    }
                    input {
                        class: "w-full px-4 py-2 border border-border rounded-lg bg-background text-foreground font-mono text-xs placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-orange-500 focus:border-transparent",
                        r#type: "text",
                        placeholder: "noffer1…",
                        value: "{clink_offer_input}",
                        oninput: move |evt| clink_offer_input.set(evt.value()),
                    }
                    p { class: "text-[11px] text-muted-foreground mt-1",
                        "Optional static CLINK Offer advertised in your Nostr profile (kind:0 JSON + clink_offer tag)."
                    }
                }
                {
                    let current_bolt12_offers = bolt12_offers.read().clone();
                    let orig_bolt12_offers = original_bolt12_offers.read().clone();
                    let bolt12_is_open = *bolt12_section_open.read();
                    let bolt12_dirty = current_bolt12_offers != orig_bolt12_offers
                        || !new_bolt12_offer_input.read().trim().is_empty();
                    let offer_count = current_bolt12_offers.len();
                    let offer_count_label = if offer_count == 1 {
                        "1 offer".to_string()
                    } else {
                        format!("{offer_count} offers")
                    };
                    rsx! {
                        div { class: "rounded-xl border border-amber-500/25 bg-amber-500/5 overflow-hidden",
                            button {
                                r#type: "button",
                                class: "w-full px-3.5 py-3 flex items-center justify-between gap-2 text-left hover:bg-amber-500/10 transition cursor-pointer",
                                onclick: move |_| {
                                    let open_now = *bolt12_section_open.peek();
                                    bolt12_section_open.set(!open_now);
                                },
                                div { class: "flex items-center gap-2 min-w-0",
                                    BoltIcon { class: "w-4 h-4 text-amber-500 shrink-0".to_string() }
                                    span { class: "text-sm font-medium text-foreground truncate",
                                        "BOLT12 Offers (kind:10058)"
                                    }
                                    span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-amber-500/15 text-amber-700 dark:text-amber-300 shrink-0",
                                        "{offer_count_label}"
                                    }
                                }
                                if bolt12_is_open {
                                    ChevronUpIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                                } else {
                                    ChevronDownIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                                }
                            }
                            if bolt12_is_open {
                                div { class: "px-3.5 pb-3.5 pt-1 space-y-2.5 border-t border-amber-500/20",
                                    p { class: "text-[11px] text-muted-foreground",
                                        "Publish reusable Bitcoin mainnet BOLT12 offers (lno1…) so NIP-B1 zaps and Lightning wallets can pay you directly."
                                    }
                                    if !current_bolt12_offers.is_empty() {
                                        div { class: "space-y-1.5",
                                            for offer in current_bolt12_offers.iter() {
                                                {
                                                    let offer_str = offer.clone();
                                                    let offer_remove = offer.clone();
                                                    let short = shorten_bolt12_offer(&offer_str);
                                                    let badge = format_bolt12_offer_badge(&offer_str);
                                                    let desc = bolt12::decode_bolt12_offer(&offer_str)
                                                        .ok()
                                                        .and_then(|s| s.description);
                                                    rsx! {
                                                        div {
                                                            key: "{offer_str}",
                                                            class: "flex items-center justify-between gap-2 px-2.5 py-2 rounded-lg border border-border bg-background/80",
                                                            div { class: "min-w-0 flex-1 space-y-0.5",
                                                                div { class: "flex items-center gap-2 min-w-0",
                                                                    span {
                                                                        class: "font-mono text-xs text-foreground truncate",
                                                                        title: "{offer_str}",
                                                                        "{short}"
                                                                    }
                                                                    span { class: "text-[10px] font-medium px-1.5 py-0.5 rounded bg-muted text-muted-foreground shrink-0",
                                                                        "{badge}"
                                                                    }
                                                                }
                                                                if let Some(d) = desc {
                                                                    p { class: "text-[11px] text-muted-foreground truncate",
                                                                        "{d}"
                                                                    }
                                                                }
                                                            }
                                                            button {
                                                                r#type: "button",
                                                                class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer shrink-0",
                                                                title: "Remove BOLT12 offer",
                                                                aria_label: "Remove BOLT12 offer",
                                                                onclick: move |_| {
                                                                    let target = offer_remove.clone();
                                                                    bolt12_offers.with_mut(|list| {
                                                                        list.retain(|item| !item.eq_ignore_ascii_case(&target));
                                                                    });
                                                                    bolt12_save_status.set(None);
                                                                },
                                                                XIcon { class: "w-3.5 h-3.5".to_string() }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    div { class: "flex items-center gap-2",
                                        input {
                                            class: "flex-1 min-w-0 px-3 py-2 border border-border rounded-lg bg-background text-foreground font-mono text-xs placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-amber-500 focus:border-transparent",
                                            r#type: "text",
                                            placeholder: "lno1…",
                                            value: "{new_bolt12_offer_input}",
                                            oninput: move |evt| {
                                                new_bolt12_offer_input.set(evt.value());
                                                bolt12_input_error.set(None);
                                                bolt12_save_status.set(None);
                                            },
                                        }
                                        button {
                                            r#type: "button",
                                            class: "inline-flex items-center gap-1 px-3 py-2 rounded-lg text-xs font-semibold border border-amber-500/35 bg-amber-500/15 text-amber-700 dark:text-amber-300 hover:bg-amber-500/25 transition cursor-pointer shrink-0",
                                            onclick: move |_| {
                                                let raw = new_bolt12_offer_input.peek().clone();
                                                let mut next = bolt12_offers.peek().clone();
                                                match add_validated_bolt12_offer(&mut next, &raw) {
                                                    Ok(_) => {
                                                        bolt12_offers.set(next);
                                                        new_bolt12_offer_input.set(String::new());
                                                        bolt12_input_error.set(None);
                                                        bolt12_save_status.set(None);
                                                    }
                                                    Err(msg) => {
                                                        bolt12_input_error.set(Some(msg));
                                                    }
                                                }
                                            },
                                            PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                            "Add"
                                        }
                                    }
                                    if let Some(err_msg) = bolt12_input_error.read().as_ref() {
                                        p { class: "text-[11px] text-destructive",
                                            "{err_msg}"
                                        }
                                    }
                                    if let Some(status) = bolt12_save_status.read().as_ref() {
                                        match status {
                                            Ok(msg) => rsx! {
                                                p { class: "text-[11px] text-emerald-600 dark:text-emerald-400",
                                                    "{msg}"
                                                }
                                            },
                                            Err(msg) => rsx! {
                                                p { class: "text-[11px] text-destructive",
                                                    "{msg}"
                                                }
                                            },
                                        }
                                    }
                                    if bolt12_dirty {
                                        div { class: "flex items-center justify-between gap-2 pt-1",
                                            span { class: "text-[11px] text-muted-foreground",
                                                "Saved with Profile, or publish now:"
                                            }
                                            button {
                                                r#type: "button",
                                                class: "px-3 py-1.5 rounded-lg text-xs font-semibold bg-amber-500 hover:bg-amber-600 disabled:opacity-50 text-white transition cursor-pointer shrink-0",
                                                disabled: *saving_bolt12_only.read() || *saving.read(),
                                                onclick: move |_| {
                                                    let pending = new_bolt12_offer_input.peek().trim().to_string();
                                                    let mut list = bolt12_offers.peek().clone();
                                                    if !pending.is_empty() {
                                                        match add_validated_bolt12_offer(&mut list, &pending) {
                                                            Ok(_) => {
                                                                bolt12_offers.set(list.clone());
                                                                new_bolt12_offer_input.set(String::new());
                                                                bolt12_input_error.set(None);
                                                            }
                                                            Err(msg) => {
                                                                bolt12_input_error.set(Some(msg));
                                                                return;
                                                            }
                                                        }
                                                    }
                                                    saving_bolt12_only.set(true);
                                                    bolt12_save_status.set(None);
                                                    spawn(async move {
                                                        match bolt12_store::publish_bolt12_offer_list(list.clone()).await {
                                                            Ok(_) => {
                                                                original_bolt12_offers.set(list);
                                                                bolt12_save_status.set(Some(Ok(
                                                                    "BOLT12 Offer List (kind:10058) published.".to_string(),
                                                                )));
                                                            }
                                                            Err(e) => {
                                                                bolt12_save_status.set(Some(Err(e)));
                                                            }
                                                        }
                                                        saving_bolt12_only.set(false);
                                                    });
                                                },
                                                if *saving_bolt12_only.read() {
                                                    "Publishing…"
                                                } else {
                                                    "Save Offers"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                {
                    let bch_val = bch_address_input.read().clone();
                    let bch_trimmed = bch_val.trim();
                    let bch_validation = if bch_trimmed.is_empty() {
                        None
                    } else {
                        Some(normalize_cashaddr(bch_trimmed))
                    };
                    rsx! {
                        div { class: "space-y-2 p-3.5 rounded-xl border border-emerald-500/25 bg-emerald-500/5",
                            div { class: "flex flex-wrap items-center justify-between gap-2",
                                label { class: "inline-flex items-center gap-1.5 text-sm font-medium text-foreground",
                                    BchIcon { class: "w-4 h-4 text-emerald-600 dark:text-emerald-400" }
                                    "Bitcoin Cash Receiving Address (BCH)"
                                }
                                {
                                    #[cfg(feature = "bch")]
                                    {
                                        rsx! {
                                            button {
                                                r#type: "button",
                                                class: "px-2.5 py-1 text-xs font-semibold rounded-lg border border-emerald-500/35 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 hover:bg-emerald-500/20 transition cursor-pointer",
                                                onclick: move |_| {
                                                    use crate::stores::bch::{BchWalletStoreStoreExt, BCH_WALLET};
                                                    let addr = BCH_WALLET
                                                        .resolve()
                                                        .current_receive_address()
                                                        .peek()
                                                        .clone()
                                                        .or_else(|| {
                                                            crate::stores::onboarding::load_funds_mnemonic()
                                                                .and_then(|phrase| {
                                                                    nostrblue_protocol::bch_types::derive_first_receive_address(
                                                                        &phrase,
                                                                        nostrblue_protocol::bch_types::BchNetwork::Mainnet,
                                                                    )
                                                                    .ok()
                                                                })
                                                        });
                                                    if let Some(a) = addr {
                                                        bch_address_input.set(a);
                                                        error.set(None);
                                                    } else {
                                                        error.set(Some(
                                                            "Set up your Funding Key or open Wallet → Bitcoin Cash first to derive a receive address.".to_string(),
                                                        ));
                                                    }
                                                },
                                                "Fill from Wallet"
                                            }
                                        }
                                    }
                                    #[cfg(not(feature = "bch"))]
                                    {
                                        rsx! {}
                                    }
                                }
                            }
                            input {
                                class: "w-full px-4 py-2 border border-border rounded-lg bg-background text-foreground font-mono text-xs placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-emerald-500 focus:border-transparent",
                                r#type: "text",
                                placeholder: "bitcoincash:q...",
                                value: "{bch_address_input}",
                                oninput: move |evt| bch_address_input.set(evt.value()),
                            }
                            if let Some(ref res) = bch_validation {
                                match res {
                                    Ok(canon) => rsx! {
                                        p { class: "text-[11px] text-emerald-600 dark:text-emerald-400 font-mono truncate",
                                            "Valid CashAddr: {canon}"
                                        }
                                    },
                                    Err(err) => rsx! {
                                        p { class: "text-[11px] text-destructive",
                                            "Invalid CashAddr: {err}"
                                        }
                                    },
                                }
                            }
                            label { class: "flex items-center gap-2 text-xs text-muted-foreground cursor-pointer pt-0.5",
                                input {
                                    r#type: "checkbox",
                                    class: "rounded border-border",
                                    checked: *sync_legacy_bch.read(),
                                    onchange: move |evt| sync_legacy_bch.set(evt.checked()),
                                }
                                span {
                                    "Sync legacy BCH Nostr formats (kind:30078 + kind:0 bch_address)"
                                }
                            }
                        }
                    }
                }
                div { class: "space-y-2",
                    label { class: "block text-sm font-medium text-foreground mb-1",
                        "Payment Addresses (NIP-A3)"
                    }
                    p { class: "text-xs text-muted-foreground mb-2",
                        "Declare payment addresses for other networks (Bitcoin, Monero, Ethereum, Cash App, …) so others can pay you directly."
                    }
                    for row in payto_rows.read().iter() {
                        {
                            let row = row.clone();
                            let row_key = row.key;
                            let is_custom = crate::utils::nips::nipa3::method_for(&row.payto_type).is_none();
                            let placeholder = crate::utils::nips::nipa3::method_for(&row.payto_type)
                                .map(|m| m.placeholder)
                                .unwrap_or("Address");
                            rsx! {
                                div { key: "{row_key}", class: "flex flex-wrap items-center gap-2",
                                    select {
                                        class: "w-36 px-3 py-2 border border-border rounded-lg bg-background text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500",
                                        aria_label: "Payment method",
                                        onchange: {
                                            let key = row_key;
                                            move |evt| {
                                                let val = evt.value();
                                                payto_rows.with_mut(|rows| {
                                                    if let Some(r) = rows.iter_mut().find(|r| r.key == key) {
                                                        r.payto_type = val;
                                                    }
                                                });
                                            }
                                        },
                                        for method in crate::utils::nips::nipa3::PAYMENT_METHODS
                                            .iter()
                                            .filter(|m| m.type_key != "bitcoincash")
                                        {
                                            option {
                                                value: "{method.type_key}",
                                                selected: row.payto_type == method.type_key,
                                                "{method.label}"
                                            }
                                        }
                                        option {
                                            value: "",
                                            selected: is_custom,
                                            "Custom…"
                                        }
                                    }
                                    if is_custom {
                                        input {
                                            class: "w-28 px-3 py-2 border border-border rounded-lg bg-background text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500",
                                            r#type: "text",
                                            placeholder: "e.g. bitcoin",
                                            value: "{row.payto_type}",
                                            oninput: {
                                                let key = row_key;
                                                move |evt| {
                                                    let val = evt.value();
                                                    payto_rows.with_mut(|rows| {
                                                        if let Some(r) = rows.iter_mut().find(|r| r.key == key) {
                                                            r.payto_type = val;
                                                        }
                                                    });
                                                }
                                            },
                                        }
                                    }
                                    input {
                                        class: "flex-1 min-w-40 px-3 py-2 border border-border rounded-lg bg-background text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500 font-mono text-xs",
                                        r#type: "text",
                                        placeholder: "{placeholder}",
                                        value: "{row.address}",
                                        oninput: {
                                            let key = row_key;
                                            move |evt| {
                                                let val = evt.value();
                                                payto_rows.with_mut(|rows| {
                                                    if let Some(r) = rows.iter_mut().find(|r| r.key == key) {
                                                        r.address = val;
                                                    }
                                                });
                                            }
                                        },
                                    }
                                    button {
                                        class: "p-2 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer",
                                        r#type: "button",
                                        title: "Remove payment method",
                                        aria_label: "Remove payment method",
                                        onclick: {
                                            let key = row_key;
                                            move |_| {
                                                payto_rows.with_mut(|rows| {
                                                    rows.retain(|r| r.key != key);
                                                });
                                            }
                                        },
                                        XIcon { class: "w-4 h-4".to_string() }
                                    }
                                }
                            }
                        }
                    }
                    button {
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 text-sm border border-dashed border-border text-muted-foreground hover:border-blue-500 hover:text-blue-500 rounded-lg transition cursor-pointer",
                        r#type: "button",
                        onclick: add_payto_row,
                        PlusIcon { class: "w-3.5 h-3.5".to_string() }
                        "Add payment method"
                    }
                }
                div { class: "flex items-center justify-between",
                    div {
                        label { class: "block text-sm font-medium text-foreground",
                            "Bot Account"
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Mark this account as a bot or automated account"
                        }
                    }
                    button {
                        class: if *is_bot.read() { "relative inline-flex h-6 w-11 items-center rounded-full bg-blue-500 transition cursor-pointer" } else { "relative inline-flex h-6 w-11 items-center rounded-full bg-muted border border-border transition cursor-pointer" },
                        r#type: "button",
                        onclick: move |_| {
                            let current = *is_bot.read();
                            is_bot.set(!current);
                        },
                        span { class: if *is_bot.read() { "inline-block h-4 w-4 transform rounded-full bg-white shadow-xs transition translate-x-6" } else { "inline-block h-4 w-4 transform rounded-full bg-white shadow-xs transition translate-x-1" } }
                    }
                }
                div {
                    label { class: "block text-sm font-medium text-foreground mb-2",
                        "Birthday (optional)"
                    }
                    div { class: "flex gap-2",
                        select {
                            class: "flex-1 px-3 py-2 border border-border rounded-lg bg-background text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500",
                            onchange: move |evt| {
                                let val = evt.value();
                                birthday_month.set(val.parse::<u8>().ok());
                            },
                            option {
                                value: "",
                                selected: birthday_month.read().is_none(),
                                "Month"
                            }
                            option {
                                value: "1",
                                selected: *birthday_month.read() == Some(1),
                                "January"
                            }
                            option {
                                value: "2",
                                selected: *birthday_month.read() == Some(2),
                                "February"
                            }
                            option {
                                value: "3",
                                selected: *birthday_month.read() == Some(3),
                                "March"
                            }
                            option {
                                value: "4",
                                selected: *birthday_month.read() == Some(4),
                                "April"
                            }
                            option {
                                value: "5",
                                selected: *birthday_month.read() == Some(5),
                                "May"
                            }
                            option {
                                value: "6",
                                selected: *birthday_month.read() == Some(6),
                                "June"
                            }
                            option {
                                value: "7",
                                selected: *birthday_month.read() == Some(7),
                                "July"
                            }
                            option {
                                value: "8",
                                selected: *birthday_month.read() == Some(8),
                                "August"
                            }
                            option {
                                value: "9",
                                selected: *birthday_month.read() == Some(9),
                                "September"
                            }
                            option {
                                value: "10",
                                selected: *birthday_month.read() == Some(10),
                                "October"
                            }
                            option {
                                value: "11",
                                selected: *birthday_month.read() == Some(11),
                                "November"
                            }
                            option {
                                value: "12",
                                selected: *birthday_month.read() == Some(12),
                                "December"
                            }
                        }
                        select {
                            class: "w-20 px-3 py-2 border border-border rounded-lg bg-background text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500",
                            onchange: move |evt| {
                                let val = evt.value();
                                birthday_day.set(val.parse::<u8>().ok());
                            },
                            option {
                                value: "",
                                selected: birthday_day.read().is_none(),
                                "Day"
                            }
                            {(1..=31).map(|d| rsx! {
                                option { value: "{d}", selected: *birthday_day.read() == Some(d), "{d}" }
                            })}
                        }
                        select {
                            class: "w-24 px-3 py-2 border border-border rounded-lg bg-background text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500",
                            onchange: move |evt| {
                                let val = evt.value();
                                birthday_year.set(val.parse::<u16>().ok());
                            },
                            option {
                                value: "",
                                selected: birthday_year.read().is_none(),
                                "Year"
                            }
                            {(1920..=2024).rev().map(|y| rsx! {
                                option { value: "{y}", selected: *birthday_year.read() == Some(y), "{y}" }
                            })}
                        }
                    }
                }
                div { class: "space-y-3",
                    label { class: "block text-sm font-medium text-foreground",
                        "External Identities (NIP-39)"
                    }
                    {
                        let verification_hint = auth_store::get_pubkey()
                            .and_then(|hex| nostr::key::PublicKey::from_hex(&hex).ok())
                            .and_then(|pk| pk.to_bech32().ok())
                            .map(|npub| nip39::verification_text(&npub));
                        rsx! {
                            p { class: "text-xs text-muted-foreground",
                                "Link external accounts by posting your verification statement and pasting the proof URL below."
                            }
                            if let Some(hint) = verification_hint {
                                p { class: "text-[11px] font-mono text-muted-foreground bg-muted/50 border border-border/60 rounded-lg px-2.5 py-1.5 break-all select-all",
                                    "{hint}"
                                }
                            }
                        }
                    }
                    div {
                        label { class: "block text-xs text-muted-foreground mb-1",
                            "GitHub Proof URL"
                        }
                        input {
                            class: "w-full px-4 py-2 border border-border rounded-lg bg-background text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500 focus:border-transparent",
                            r#type: "url",
                            placeholder: "https://gist.github.com/<user>/<gist>",
                            value: "{github_proof}",
                            oninput: move |evt| github_proof.set(evt.value()),
                        }
                    }
                    div {
                        label { class: "block text-xs text-muted-foreground mb-1",
                            "X (Twitter) Proof URL"
                        }
                        input {
                            class: "w-full px-4 py-2 border border-border rounded-lg bg-background text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500 focus:border-transparent",
                            r#type: "url",
                            placeholder: "https://x.com/<user>/status/<proof>",
                            value: "{twitter_proof}",
                            oninput: move |evt| twitter_proof.set(evt.value()),
                        }
                    }
                    div {
                        label { class: "block text-xs text-muted-foreground mb-1",
                            "Mastodon Proof URL"
                        }
                        input {
                            class: "w-full px-4 py-2 border border-border rounded-lg bg-background text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500 focus:border-transparent",
                            r#type: "url",
                            placeholder: "https://<server>/@<user>/<post>",
                            value: "{mastodon_proof}",
                            oninput: move |evt| mastodon_proof.set(evt.value()),
                        }
                    }
                    div {
                        label { class: "block text-xs text-muted-foreground mb-1",
                            "Bluesky Proof URL"
                        }
                        input {
                            class: "w-full px-4 py-2 border border-border rounded-lg bg-background text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500 focus:border-transparent",
                            r#type: "url",
                            placeholder: "https://bsky.app/profile/<handle>/post/<id>",
                            value: "{bluesky_proof}",
                            oninput: move |evt| bluesky_proof.set(evt.value()),
                        }
                    }
                    div {
                        label { class: "block text-xs text-muted-foreground mb-1",
                            "Telegram Proof URL"
                        }
                        input {
                            class: "w-full px-4 py-2 border border-border rounded-lg bg-background text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500 focus:border-transparent",
                            r#type: "url",
                            placeholder: "https://t.me/<channel>/<post_id>",
                            value: "{telegram_proof}",
                            oninput: move |evt| telegram_proof.set(evt.value()),
                        }
                    }
                    div {
                        label { class: "block text-xs text-muted-foreground mb-1",
                            "Discord Proof URL"
                        }
                        input {
                            class: "w-full px-4 py-2 border border-border rounded-lg bg-background text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500 focus:border-transparent",
                            r#type: "url",
                            placeholder: "https://discord.com/channels/<server>/<channel>/<message>",
                            value: "{discord_proof}",
                            oninput: move |evt| discord_proof.set(evt.value()),
                        }
                    }
                    if !preserved_identities.read().is_empty() {
                        p { class: "text-[11px] text-muted-foreground",
                            "Preserving {preserved_identities.read().len()} additional NIP-39 identity tag(s) unchanged on save."
                        }
                    }
                }
                if let Some(err) = error.read().as_ref() {
                    div { class: "p-3 bg-destructive/10 border border-destructive/25 text-destructive rounded-xl text-sm flex items-center gap-2",
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { "{err}" }
                    }
                }
                if *success.read() {
                    div { class: "p-3 bg-emerald-500/10 border border-emerald-500/25 text-emerald-700 dark:text-emerald-300 rounded-xl text-sm flex items-center gap-2",
                        CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { "Profile updated successfully!" }
                    }
                }
            }
            div { class: "sticky bottom-0 bg-card/95 backdrop-blur-md border-t border-border px-6 py-4 flex gap-3 justify-end",
                button {
                    r#type: "button",
                    class: "px-5 py-2 border border-border text-foreground rounded-full font-medium hover:bg-accent transition cursor-pointer disabled:opacity-50",
                    onclick: close_modal,
                    disabled: *saving.read(),
                    "Cancel"
                }
                button {
                    r#type: "button",
                    class: "px-6 py-2 bg-blue-500 hover:bg-blue-600 disabled:opacity-50 disabled:cursor-not-allowed text-white rounded-full font-semibold transition cursor-pointer",
                    disabled: *saving.read(),
                    onclick: handle_save,
                    if *saving.read() {
                        "Saving..."
                    } else {
                        "Save Profile"
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pronouns_updates_and_preserves_unknown_custom_fields() {
        let mut custom = BTreeMap::new();
        custom.insert(
            "custom_vendor_field".to_string(),
            serde_json::Value::String("keep-me".to_string()),
        );

        let saved = apply_pronouns_to_custom(&mut custom, "  they/them  ", "").unwrap();
        assert_eq!(saved, "they/them");
        assert_eq!(
            custom.get("pronouns"),
            Some(&serde_json::Value::String("they/them".to_string()))
        );
        assert_eq!(
            custom.get("custom_vendor_field"),
            Some(&serde_json::Value::String("keep-me".to_string()))
        );

        // Explicit clear removes `pronouns` while keeping unrelated keys.
        let cleared = apply_pronouns_to_custom(&mut custom, "   ", "they/them").unwrap();
        assert_eq!(cleared, "");
        assert!(!custom.contains_key("pronouns"));
        assert_eq!(
            custom.get("custom_vendor_field"),
            Some(&serde_json::Value::String("keep-me".to_string()))
        );

        // Rejects excessively long pronouns.
        assert!(apply_pronouns_to_custom(&mut custom, &"a".repeat(33), "").is_err());
    }

    #[test]
    fn lud06_validates_prefix_preserves_untouched_and_clears_when_emptied() {
        let valid_lnurl = crate::services::payments::lnurl::encode_lnurl_bech32(
            Some("alice@example.com"),
            None,
        )
        .expect("encoded lnurl");

        // Valid new value succeeds.
        assert_eq!(
            validate_lud06_input(&valid_lnurl, None).unwrap(),
            Some(valid_lnurl.clone())
        );

        // Untouched existing value is preserved verbatim.
        assert_eq!(
            validate_lud06_input(&valid_lnurl, Some(&valid_lnurl)).unwrap(),
            Some(valid_lnurl.clone())
        );

        // Explicit clear removes lud06.
        assert_eq!(
            validate_lud06_input("   ", Some(&valid_lnurl)).unwrap(),
            None
        );

        // Non-lnurl1 prefix is rejected.
        assert!(validate_lud06_input("https://example.com/lnurl", None).is_err());
        assert!(validate_lud06_input("lnbc1234", None).is_err());
        // Bad bech32 checksum starting with lnurl1 is rejected.
        assert!(validate_lud06_input("lnurl1notvalidbech32", None).is_err());
    }

    #[test]
    fn bolt12_offer_editor_validates_deduplicates_and_formats() {
        const AMOUNTLESS_OFFER: &str =
            "lno1pgx9getnwss8vetrw3hhyuckyypwa3eyt44h6txtxquqh7lz5djge4afgfjn7k4rgrkuag0jsd5xvxg";
        const FIXED_AMOUNT_OFFER: &str =
            "lno1pqpzwyq2p32x2um5ypmx2cm5dae8x93pqthvwfzadd7jejes8q9lhc4rvjxd022zv5l44g6qah82ru5rdpnpj";

        let mut offers = Vec::new();
        assert!(add_validated_bolt12_offer(&mut offers, "   ").is_err());
        assert!(add_validated_bolt12_offer(&mut offers, "lnbc1notanoffer").is_err());

        let added = add_validated_bolt12_offer(&mut offers, &AMOUNTLESS_OFFER.to_uppercase())
            .expect("uppercase mainnet offer canonicalizes");
        assert_eq!(added, AMOUNTLESS_OFFER);
        assert_eq!(offers.len(), 1);
        assert_eq!(format_bolt12_offer_badge(&added), "Amountless");
        assert!(shorten_bolt12_offer(&added).contains('…'));

        // Case-insensitive duplicate rejected.
        assert!(add_validated_bolt12_offer(&mut offers, AMOUNTLESS_OFFER).is_err());

        // Second distinct offer accepted.
        let fixed = add_validated_bolt12_offer(&mut offers, FIXED_AMOUNT_OFFER)
            .expect("fixed offer accepted");
        assert_eq!(offers.len(), 2);
        assert_ne!(format_bolt12_offer_badge(&fixed), "Amountless");
    }
}
