use crate::services::lnurl;
use crate::services::payments::rails::lightning_dispatch;
use crate::services::wavlake::WavlakeAPI;
use crate::stores::music_player::{self, MusicPlayerStateStoreExt, MUSIC_PLAYER};
use crate::stores::nostr_client;
use crate::stores::nostr_music::TrackSource;
use crate::stores::nwc_store;
use crate::stores::profiles;
use crate::utils::audio::v4v_payment::{
    self, RecipientPaymentStatus, RecipientSplit,
};
use crate::utils::nips::dip03::{self, ZapVisibility};
use crate::utils::podcast::ValueBlock;
use crate::utils::relay::configured_write_relay_urls;
use dioxus::prelude::*;
use nostr::nips::nip01::Coordinate;
use nostr_sdk::prelude::{PublicKey, RelayUrl};
use serde::{Deserialize, Serialize};
use crate::components::{LightningInvoicePanel, ZapVisibilitySelector};
use crate::components::modal::DialogTitle;
use crate::components::Modal;
use crate::components::modal::ModalSize;

fn redact_url(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(mut parsed) => {
            if !parsed.username().is_empty() {
                let _ = parsed.set_username("");
            }
            if parsed.password().is_some() {
                let _ = parsed.set_password(None);
            }
            let redacted_pairs = parsed
                .query_pairs()
                .map(|(key, value)| {
                    let needs_redaction = matches!(
                        key.as_ref(),
                        "comment" | "token" | "pr" | "invoice" | "auth" | "authorization"
                    );
                    let redacted_value = if needs_redaction {
                        "[redacted]".to_string()
                    } else {
                        value.into_owned()
                    };
                    (key.into_owned(), redacted_value)
                })
                .collect::<Vec<_>>();
            parsed
                .query_pairs_mut()
                .clear()
                .extend_pairs(redacted_pairs);
            parsed.to_string()
        }
        Err(_) => "[invalid-url]".to_string(),
    }
}

fn redact_body(body: &str) -> String {
    format!("{} bytes", body.len())
}
#[derive(Debug, Clone, Serialize, Deserialize)]
struct LnurlPayParams {
    callback: String,
    #[serde(rename = "minSendable")]
    min_sendable: u64,
    #[serde(rename = "maxSendable")]
    max_sendable: u64,
    metadata: String,
    #[serde(rename = "commentAllowed")]
    comment_allowed: Option<u32>,
    tag: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
struct InvoiceResponse {
    #[serde(default)]
    pr: Option<String>,
    #[serde(rename = "successAction", default)]
    success_action: Option<serde_json::Value>,
    #[serde(default)]
    routes: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    error: Option<String>,
}
#[component]
pub fn MusicZapDialog() -> Element {
    let open = use_signal(|| true);
    let store = MUSIC_PLAYER.resolve();
    let mut amount = use_signal(|| 100u64);
    let mut comment = use_signal(String::new);
    let mut zap_visibility = use_signal(|| {
        crate::stores::settings_store::SETTINGS
            .peek()
            .payments
            .default_zap_visibility
    });
    let mut invoice = use_signal(|| None::<String>);
    // The amount in whole sats the stored invoice was validated for at
    // generation; re-checked at the WebLN pay site.
    let mut invoice_sats = use_signal(|| None::<u64>);
    let mut is_generating = use_signal(|| false);
    let mut error_msg = use_signal(|| None::<String>);
    let mut artist_profile = use_signal(|| None::<profiles::Profile>);
    let mut v4v_statuses = use_signal(Vec::<RecipientPaymentStatus>::new);
    let mut v4v_splits = use_signal(Vec::<RecipientSplit>::new);
    let mut publish_boostagram = use_signal(|| true);
    let profile_guard = crate::hooks::use_stale_guard();
    let boost_guard = crate::hooks::use_stale_guard();
    let preset_amounts = [21, 100, 500, 1000, 2100];
    use_effect(move || {
        let show = *store.show_zap_dialog().read();
        let current_track = store.zap_track().cloned();
        let token = profile_guard.bump();
        boost_guard.bump();
        invoice.set(None);
        invoice_sats.set(None);
        error_msg.set(None);
        is_generating.set(false);
        artist_profile.set(None);
        v4v_statuses.set(Vec::new());
        v4v_splits.set(Vec::new());
        if !show {
            return;
        }
        zap_visibility.set(
            crate::stores::settings_store::SETTINGS
                .peek()
                .payments
                .default_zap_visibility,
        );
        let pubkey_to_fetch = current_track.as_ref().and_then(|t| match &t.source {
            TrackSource::Nostr { pubkey, .. }
            | TrackSource::Radio { pubkey, .. }
            | TrackSource::NostrPodcast { pubkey, .. } => Some(pubkey.clone()),
            _ => None,
        });
        if let Some(pubkey) = pubkey_to_fetch {
            spawn(async move {
                if let Ok(profile) = profiles::fetch_profile(pubkey).await
                    && !profile_guard.is_stale(token)
                {
                    artist_profile.set(Some(profile));
                }
            });
        }
    });
    let show_dialog = *store.show_zap_dialog().read();
    let track = store.zap_track().cloned();
    if !show_dialog {
        return rsx! {};
    }
    let Some(track) = track else {
        return rsx! {};
    };
    let is_radio_track = matches!(track.source, TrackSource::Radio { .. });
    let is_nostr_track = matches!(
        track.source,
        TrackSource::Nostr { .. } | TrackSource::NostrPodcast { .. } | TrackSource::Radio { .. }
    );
    let is_v4v_track = matches!(
        track.source,
        TrackSource::RssPodcast { .. } | TrackSource::RssMusic { .. }
    );
    let track_for_boostagram = track.clone();
    let track_id = track.id.clone();
    let track_source = track.source.clone();
    let track_value_block = track.value_block.clone();
    let has_v4v_instant_rail = is_v4v_track
        && (nwc_store::is_connected()
            || (track_value_block.as_ref().is_some_and(|vb| {
                vb.recipients.iter().any(|r| {
                    r.recipient_type.trim().eq_ignore_ascii_case("lnaddress")
                        || r.address.contains('@')
                })
            }) && lightning_dispatch::has_any_ready_instant_rail(false)));
    let generate_invoice = move |e: Event<MouseData>| {
        e.stop_propagation();
        if nostrblue_core::stores::privacy_lock::is_scope_locked_sync(
            nostrblue_core::stores::privacy_lock::LockScope::Wallet,
        ) {
            error_msg.set(Some(
                "Wallet is locked. Unlock Privacy Lock before sending a zap or boost.".to_string(),
            ));
            return;
        }
        let track_id = track_id.clone();
        let track_source = track_source.clone();
        let track_value_block = track_value_block.clone();
        let track_for_boostagram = track_for_boostagram.clone();
        let amount_value = *amount.peek();
        let comment_value = comment.peek().clone();
        let visibility = *zap_visibility.peek();
        let profile = artist_profile.peek().clone();
        let boost_token = boost_guard.bump();
        let session_gen = crate::stores::auth_store::session_generation();
        is_generating.set(true);
        error_msg.set(None);
        invoice.set(None);
        invoice_sats.set(None);
        v4v_statuses.set(Vec::new());
        v4v_splits.set(Vec::new());
        spawn(async move {
            let result = match track_source {
                TrackSource::Wavlake { .. } => {
                    generate_wavlake_lnurl_invoice(&track_id, amount_value, &comment_value)
                        .await
                        .map(|inv| InvoiceResult::Invoice(inv, amount_value))
                }
                TrackSource::Nostr {
                    ref pubkey,
                    ref coordinate,
                    ..
                } => {
                    generate_nostr_zap_invoice(
                        pubkey,
                        Some(coordinate),
                        profile.as_ref(),
                        amount_value,
                        &comment_value,
                        visibility,
                    )
                    .await
                    .map(|inv| InvoiceResult::Invoice(inv, amount_value))
                }
                TrackSource::NostrPodcast {
                    ref pubkey,
                    ref addr,
                    ..
                } => {
                    // F4 episodes are regular (event-id addressed); the zap helper
                    // only supports coordinate (a-tag) references, so F4 zaps fall
                    // back to the recipient pubkey only.
                    let coord_opt = match addr {
                        crate::stores::nostr_music::PodcastAddr::Legacy { coordinate, .. } => {
                            Some(coordinate)
                        }
                        crate::stores::nostr_music::PodcastAddr::F4 { .. } => None,
                    };
                    generate_nostr_zap_invoice(
                        pubkey,
                        coord_opt,
                        profile.as_ref(),
                        amount_value,
                        &comment_value,
                        visibility,
                    )
                    .await
                    .map(|inv| InvoiceResult::Invoice(inv, amount_value))
                }
                TrackSource::RssPodcast { .. } | TrackSource::RssMusic { .. } => {
                    if let Some(ref value_block) = track_value_block {
                        let has_lnaddress_split = value_block.recipients.iter().any(|r| {
                            r.recipient_type.trim().eq_ignore_ascii_case("lnaddress")
                                || r.address.contains('@')
                        });
                        let nwc_ready_for_amount = nwc_store::is_connected()
                            && (*nwc_store::NWC_BALANCE.peek())
                                .map(|msat| msat / 1000)
                                .is_none_or(|b| b >= amount_value);
                        let has_instant_ln_rail = has_lnaddress_split
                            && !lightning_dispatch::ordered_ready_instant_rails(
                                amount_value.max(1),
                                false,
                            )
                            .is_empty();
                        let can_direct_pay = nwc_ready_for_amount || has_instant_ln_rail;
                        let single_lnaddress_fallback =
                            value_block.recipients.len() == 1 && has_lnaddress_split;

                        if can_direct_pay {
                            if nostrblue_core::stores::privacy_lock::is_scope_locked_sync(
                                nostrblue_core::stores::privacy_lock::LockScope::Wallet,
                            ) {
                                Err("Wallet is locked. Unlock Privacy Lock before sending a boost."
                                    .to_string())
                            } else {
                            match execute_v4v_boost_with_status(
                                value_block,
                                amount_value,
                                &comment_value,
                                &track_for_boostagram,
                                v4v_statuses,
                                v4v_splits,
                                boost_guard,
                                boost_token,
                                session_gen,
                            )
                            .await
                            {
                                Ok(()) => Ok(InvoiceResult::V4vDirectPaid),
                                Err(direct_err) => {
                                    // If a single-recipient `lnaddress` boost failed definitively
                                    // with zero paid/uncertain legs, safely fall back to displaying
                                    // the BOLT11 invoice (QR / copy / WebLN / other rails).
                                    let any_paid_or_uncertain = v4v_statuses.peek().iter().any(|s| {
                                        matches!(
                                            s,
                                            RecipientPaymentStatus::Success
                                                | RecipientPaymentStatus::Uncertain(_)
                                        )
                                    });
                                    if single_lnaddress_fallback
                                        && !any_paid_or_uncertain
                                        && !boost_guard.is_stale(boost_token)
                                        && crate::stores::auth_store::session_current(session_gen)
                                    {
                                        log::warn!(
                                            "Direct V4V boost failed definitively ({direct_err}); falling back to single-recipient invoice"
                                        );
                                        v4v_statuses.set(Vec::new());
                                        v4v_splits.set(Vec::new());
                                        generate_v4v_single_invoice(
                                            value_block,
                                            amount_value,
                                            &comment_value,
                                        )
                                        .await
                                        .map(|(inv, sats)| InvoiceResult::Invoice(inv, sats))
                                    } else {
                                        Err(direct_err)
                                    }
                                }
                            }
                            }
                        } else {
                            generate_v4v_single_invoice(value_block, amount_value, &comment_value)
                                .await
                                .map(|(inv, sats)| InvoiceResult::Invoice(inv, sats))
                        }
                    } else if matches!(track_source, TrackSource::RssPodcast { .. }) {
                        Err(
                            "This podcast doesn't have V4V payment info configured. Contact the podcast creator to enable Lightning payments."
                                .to_string(),
                        )
                    } else {
                        Err(
                            "This music doesn't have V4V payment info configured. Contact the artist to enable Lightning payments."
                                .to_string(),
                        )
                    }
                }
                TrackSource::Radio {
                    ref pubkey,
                    ref coordinate,
                    ..
                } => {
                    generate_nostr_zap_invoice(
                        pubkey,
                        Some(coordinate),
                        profile.as_ref(),
                        amount_value,
                        &comment_value,
                        visibility,
                    )
                    .await
                    .map(|inv| InvoiceResult::Invoice(inv, amount_value))
                }
                TrackSource::Bible { .. } => {
                    Err("Bible audio does not support zapping.".to_string())
                }
                TrackSource::Quran { .. } => {
                    Err("Quran audio does not support zapping.".to_string())
                }
            };
            match decide_zap_outcome_action(
                boost_guard.is_stale(boost_token),
                crate::stores::auth_store::session_current(session_gen),
                result,
                *publish_boostagram.peek(),
                nostr_client::has_signer(),
            ) {
                ZapOutcomeAction::DropStale => {
                    log::info!(
                        "Dropping stale MusicZapDialog invoice outcome (dialog closed, track switched, or session changed)"
                    );
                }
                ZapOutcomeAction::ApplyInvoice(inv, sats) => {
                    log::info!("Invoice generated successfully");
                    invoice.set(Some(inv));
                    invoice_sats.set(Some(sats));
                    is_generating.set(false);
                }
                ZapOutcomeAction::ApplyV4vDirectPaid {
                    publish_boostagram: should_publish,
                } => {
                    log::info!("V4V boost sent successfully");
                    if should_publish {
                        let t = track_for_boostagram.clone();
                        let c = comment_value.clone();
                        spawn(async move {
                            if !crate::stores::auth_store::session_current(session_gen) {
                                log::info!("Skipping NIP-73 boostagram publish: account session changed");
                                return;
                            }
                            if let Err(e) = v4v_payment::publish_nip73_boostagram(
                                &t,
                                amount_value,
                                &c,
                                session_gen,
                            )
                            .await
                            {
                                log::warn!("Boostagram note publish failed: {e}");
                            }
                        });
                    }
                    is_generating.set(false);
                }
                ZapOutcomeAction::ApplyError(e) => {
                    log::error!("Invoice generation failed: {}", e);
                    error_msg.set(Some(e));
                    is_generating.set(false);
                }
            }
        });
    };
    rsx! {
        if show_dialog {
            Modal {
                open: open,
                size: ModalSize::Md,
                on_close: move |_| {
                    boost_guard.bump();
                    music_player::hide_zap_dialog();
                    invoice.set(None);
                    invoice_sats.set(None);
                    error_msg.set(None);
                },
                div {
                    class: "bg-card border border-border rounded-lg shadow-lg p-6",
                    onclick: move |e: Event<MouseData>| e.stop_propagation(),
                    div { class: "flex items-center justify-between mb-4",
                        div {
                            DialogTitle { class: "text-lg font-semibold flex items-center gap-2",
                                if is_radio_track {
                                    "Zap Station"
                                } else if is_v4v_track {
                                    "Send V4V Boost"
                                } else {
                                    "Zap Artist"
                                }
                                if is_radio_track {
                                    span { class: "text-xs px-2 py-0.5 rounded-full bg-red-500/15 text-red-500",
                                        "Live Radio"
                                    }
                                } else if is_nostr_track {
                                    span { class: "text-xs px-2 py-0.5 rounded-full bg-purple-500/20 text-purple-400",
                                        "Nostr"
                                    }
                                } else if is_v4v_track {
                                    span { class: "text-xs px-2 py-0.5 rounded-full bg-amber-500/20 text-amber-500",
                                        "V4V"
                                    }
                                } else {
                                    span { class: "text-xs px-2 py-0.5 rounded-full bg-orange-500/20 text-orange-400",
                                        "Wavlake"
                                    }
                                }
                            }
                            p { class: "text-sm text-muted-foreground",
                                if is_radio_track {
                                    "{track.title}"
                                } else {
                                    "{track.title} by {track.artist}"
                                }
                            }
                        }
                        button {
                            class: "h-8 w-8 p-0 inline-flex items-center justify-center rounded-md hover:bg-accent transition-colors",
                            onclick: move |e: Event<MouseData>| {
                                e.stop_propagation();
                                boost_guard.bump();
                                music_player::hide_zap_dialog();
                            },
                            "✕"
                        }
                    }
                    if let Some(error) = error_msg.read().as_ref() {
                        div { class: "mb-4 p-3 bg-destructive/10 text-destructive rounded-md text-sm",
                            "{error}"
                        }
                    }
                    if invoice.read().is_none() {
                        div { class: "space-y-4",
                            div {
                                p { class: "text-sm font-medium mb-2", "Select Amount (sats)" }
                                div { class: "flex flex-wrap gap-2",
                                    for preset in preset_amounts.iter() {
                                        {
                                            let is_selected = *amount.read() == *preset;
                                            let preset_val = *preset;
                                            rsx! {
                                                button {
                                                    key: "{preset}",
                                                    class: if is_selected { "px-4 py-2 rounded-md bg-primary text-primary-foreground hover:bg-primary/90 transition-colors" } else { "px-4 py-2 rounded-md bg-muted hover:bg-muted/80 transition-colors" },
                                                    onclick: move |e: Event<MouseData>| {
                                                        e.stop_propagation();
                                                        amount.set(preset_val);
                                                    },
                                                    "{preset}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            div {
                                label { class: "text-sm font-medium", "Custom Amount" }
                                input {
                                    r#type: "number",
                                    value: "{amount}",
                                    class: "w-full mt-1 px-3 py-2 border border-border rounded-md bg-background",
                                    oninput: move |evt| {
                                        if let Ok(val) = evt.value().parse::<u64>() {
                                            amount.set(val);
                                        }
                                    },
                                }
                            }
                            if is_nostr_track {
                                ZapVisibilitySelector {
                                    visibility: zap_visibility,
                                    recipient: "the artist".to_string(),
                                }
                            }
                            div {
                                label { class: "text-sm font-medium", "Comment (optional)" }
                                textarea {
                                    value: "{comment}",
                                    placeholder: "Great track!",
                                    class: "w-full mt-1 px-3 py-2 border border-border rounded-md bg-background",
                                    rows: "3",
                                    oninput: move |evt| comment.set(evt.value()),
                                }
                            }
                            if has_v4v_instant_rail {
                                {
                                    let stream_state = crate::stores::audio::v4v_stream::V4V_STREAM.read().clone();
                                    rsx! {
                                        div { class: "space-y-3 pt-1",
                                            if nostr_client::has_signer() {
                                                label { class: "flex items-center gap-2 text-xs text-muted-foreground cursor-pointer select-none",
                                                    input {
                                                        r#type: "checkbox",
                                                        class: "w-3.5 h-3.5 accent-amber-500",
                                                        checked: *publish_boostagram.read(),
                                                        onchange: move |e| publish_boostagram.set(e.checked()),
                                                    }
                                                    "Post public Boostagram note (NIP-73)"
                                                }
                                            }
                                            div { class: "p-3 rounded-xl border border-border/70 bg-muted/30 space-y-2",
                                                div { class: "flex items-center justify-between gap-2",
                                                    div {
                                                        div { class: "text-xs font-semibold text-foreground", "Stream sats while listening" }
                                                        div { class: "text-[11px] text-muted-foreground",
                                                            "Opt-in only · pauses automatically when muted or paused"
                                                        }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        role: "switch",
                                                        aria_checked: "{stream_state.enabled}",
                                                        class: if stream_state.enabled {
                                                            "relative w-10 h-5 rounded-full bg-amber-500 transition shrink-0"
                                                        } else {
                                                            "relative w-10 h-5 rounded-full bg-muted-foreground/30 transition shrink-0"
                                                        },
                                                        onclick: move |_| {
                                                            crate::stores::audio::v4v_stream::set_enabled(!stream_state.enabled);
                                                        },
                                                        span {
                                                            class: if stream_state.enabled {
                                                                "absolute top-0.5 left-[22px] w-4 h-4 rounded-full bg-white transition-all"
                                                            } else {
                                                                "absolute top-0.5 left-0.5 w-4 h-4 rounded-full bg-white transition-all"
                                                            },
                                                        }
                                                    }
                                                }
                                                if stream_state.enabled {
                                                    div { class: "flex flex-wrap gap-1 pt-1",
                                                        for rate in crate::stores::audio::v4v_stream::STREAM_RATE_PRESETS {
                                                            button {
                                                                key: "rate-{rate}",
                                                                r#type: "button",
                                                                class: if stream_state.sats_per_min == rate {
                                                                    "px-2 py-0.5 rounded-full text-[11px] font-semibold bg-amber-500 text-white transition"
                                                                } else {
                                                                    "px-2 py-0.5 rounded-full text-[11px] font-medium bg-background border border-border text-muted-foreground hover:text-foreground transition"
                                                                },
                                                                onclick: move |_| crate::stores::audio::v4v_stream::set_sats_per_min(rate),
                                                                "{rate} sats/m"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            button {
                                r#type: "button",
                                class: "w-full py-2.5 bg-gradient-to-r from-amber-500 to-orange-500 text-white font-semibold rounded-lg hover:from-amber-600 hover:to-orange-600 transition-colors disabled:opacity-50",
                                disabled: *is_generating.read()
                                    || v4v_statuses.read().iter().any(|s| matches!(s, RecipientPaymentStatus::Uncertain(_))),
                                onclick: generate_invoice,
                                if *is_generating.read() {
                                    if has_v4v_instant_rail {
                                        "Sending Boost..."
                                    } else {
                                        "Generating Invoice..."
                                    }
                                } else if has_v4v_instant_rail {
                                    "Boost {amount} sats"
                                } else if is_radio_track {
                                    "Generate Station Zap ({amount} sats)"
                                } else {
                                    "Generate Invoice for {amount} sats"
                                }
                            }
                            if !v4v_splits.read().is_empty() {
                                div { class: "mt-3 space-y-2",
                                    div { class: "text-xs font-medium text-muted-foreground uppercase tracking-wide",
                                        "Payment Status"
                                    }
                                    for (idx , split) in v4v_splits.read().iter().enumerate() {
                                        {
                                            let status = v4v_statuses.read().get(idx).cloned().unwrap_or(RecipientPaymentStatus::Pending);
                                            let name = split.recipient.name.clone().unwrap_or_else(|| split.recipient.address.clone());
                                            let sats = split.amount_sats;
                                            let pct = split.percentage;
                                            rsx! {
                                                div {
                                                    key: "{idx}",
                                                    class: "flex items-center gap-2 p-2 rounded-lg bg-muted/50 text-sm",
                                                    match &status {
                                                        RecipientPaymentStatus::Pending => rsx! {
                                                            span { class: "w-2.5 h-2.5 rounded-full bg-muted-foreground/40 shrink-0" }
                                                        },
                                                        RecipientPaymentStatus::Paying => rsx! {
                                                            crate::components::icons::RotateCwIcon { class: "w-4 h-4 text-amber-500 animate-spin shrink-0".to_string() }
                                                        },
                                                        RecipientPaymentStatus::Success => rsx! {
                                                            crate::components::icons::CheckCircleIcon { class: "w-4 h-4 text-green-500 shrink-0".to_string() }
                                                        },
                                                        RecipientPaymentStatus::Uncertain(msg) => rsx! {
                                                            span { title: "{msg}",
                                                                crate::components::icons::AlertTriangleIcon { class: "w-4 h-4 text-amber-500 shrink-0".to_string() }
                                                            }
                                                        },
                                                        RecipientPaymentStatus::Failed(msg) => rsx! {
                                                            span { title: "{msg}",
                                                                crate::components::icons::XMarkAlt3Icon { class: "w-4 h-4 text-red-500 shrink-0".to_string() }
                                                            }
                                                        },
                                                        RecipientPaymentStatus::Skipped(_) => rsx! {
                                                            span { class: "w-2.5 h-0.5 bg-muted-foreground/50 shrink-0" }
                                                        },
                                                    }
                                                    div { class: "flex-1 min-w-0 truncate", "{name}" }
                                                    span { class: "text-xs text-muted-foreground tabular-nums",
                                                        "{sats} sats ({pct}%)"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    if v4v_statuses.read().iter().any(|s| matches!(s, RecipientPaymentStatus::Uncertain(_))) {
                                        div { class: "p-2.5 rounded-lg bg-amber-500/10 border border-amber-500/25 text-xs text-amber-700 dark:text-amber-300",
                                            "One or more splits timed out with unconfirmed status. Check your wallet activity before sending another boost to avoid duplicate payments."
                                        }
                                    }
                                }
                            }
                        }
                    } else if let Some(bolt11) = invoice.read().clone() {
                        div { class: "space-y-4",
                            LightningInvoicePanel {
                                invoice: bolt11,
                                expected_sats: *invoice_sats.read(),
                                // Paid: the dialog has nothing left to do.
                                on_paid: move |_| {
                                    music_player::hide_zap_dialog();
                                    invoice.set(None);
                                    invoice_sats.set(None);
                                },
                                on_failed: move |reason| error_msg.set(Some(reason)),
                            }
                            button {
                                r#type: "button",
                                class: "w-full py-2 bg-muted text-foreground rounded-md hover:bg-muted/80 transition-colors inline-flex items-center justify-center gap-1.5",
                                onclick: move |e: Event<MouseData>| {
                                    e.stop_propagation();
                                    invoice.set(None);
                                },
                                crate::components::icons::ArrowLeftIcon { class: "w-4 h-4" }
                                "Back"
                            }
                        }
                    }
                }
            }
        }
    }
}
/// Generate invoice for Wavlake tracks using LNURL-pay flow
async fn generate_wavlake_lnurl_invoice(
    track_id: &str,
    amount_sats: u64,
    comment: &str,
) -> Result<String, String> {
    let track_id = track_id.trim();
    log::info!(
        "Starting invoice flow for track: {}, amount: {} sats",
        track_id,
        amount_sats
    );
    let api = WavlakeAPI::new();
    let lnurl_response = api
        .get_lnurl(track_id, Some("nostrmusic"))
        .await
        .map_err(|e| format!("Failed to get LNURL: {}", e))?;
    log::info!("Received LNURL response for track {}", track_id);
    let lnurl_pay_url = decode_lnurl(&lnurl_response.lnurl)
        .map_err(|e| format!("Failed to decode LNURL: {}", e))?;
    lnurl::validate_url(&lnurl_pay_url).map_err(|e| format!("Unsafe LNURL pay URL: {}", e))?;
    log::info!("Decoded LNURL pay URL: {}", redact_url(&lnurl_pay_url));
    log::info!(
        "Fetching LNURL-pay parameters from: {}",
        redact_url(&lnurl_pay_url)
    );
    let response = crate::platform::http::http_client()
        .map_err(|e| format!("HTTP client init failed: {}", e))?
        .get(&lnurl_pay_url)
        .send()
        .await
        .map_err(|e| format!("Failed to fetch LNURL-pay params: {}", e))?;
    let params: LnurlPayParams = response
        .error_for_status()
        .map_err(|e| format!("LNURL-pay server error: {}", e))?
        .json()
        .await
        .map_err(|e| format!("Failed to parse LNURL-pay params: {}", e))?;
    lnurl::validate_url(&params.callback)
        .map_err(|e| format!("Unsafe LNURL callback URL: {}", e))?;
    log::info!(
        "LNURL-pay params received. Callback: {}, min: {}, max: {}",
        redact_url(&params.callback),
        params.min_sendable,
        params.max_sendable
    );
    let amount_millisats = amount_sats
        .checked_mul(1000)
        .ok_or_else(|| "Amount overflow - too many sats".to_string())?;
    let min_sats = params.min_sendable.div_ceil(1000);
    let max_sats = params.max_sendable / 1000;
    if min_sats > max_sats {
        return Err("No whole-sat amount fits the server bounds".to_string());
    }
    if amount_millisats < params.min_sendable || amount_millisats > params.max_sendable {
        return Err(format!(
            "Amount must be between {} and {} sats",
            min_sats, max_sats,
        ));
    }
    let mut callback_url = params.callback.clone();
    let separator = if callback_url.contains('?') { "&" } else { "?" };
    callback_url.push_str(&format!("{}amount={}", separator, amount_millisats));
    if !comment.is_empty()
        && let Some(max_comment) = params.comment_allowed {
            let truncated_comment = comment
                .chars()
                .take(max_comment as usize)
                .collect::<String>();
            if !truncated_comment.is_empty() {
                callback_url.push_str(&format!(
                    "&comment={}",
                    urlencoding::encode(&truncated_comment)
                ));
            }
        }
    log::info!(
        "Requesting invoice from callback: {}",
        redact_url(&callback_url)
    );
    let response = crate::platform::http::http_client()
        .map_err(|e| format!("HTTP client init failed: {}", e))?
        .get(&callback_url)
        .send()
        .await
        .map_err(|e| format!("Failed to request invoice: {}", e))?
        .error_for_status()
        .map_err(|e| format!("Invoice request failed: {}", e))?;
    let response_text = response
        .text()
        .await
        .map_err(|e| format!("Failed to read response body: {}", e))?;
    log::info!(
        "Invoice callback response received ({})",
        redact_body(&response_text)
    );
    let invoice_response: InvoiceResponse = serde_json::from_str(&response_text).map_err(|e| {
        format!(
            "Failed to parse invoice response: {}. Response size: {}",
            e,
            redact_body(&response_text)
        )
    })?;
    if let Some(error) = &invoice_response.error {
        return Err(format!("Invoice generation failed: {}", error));
    }
    if let Some(status) = &invoice_response.status
        && status.to_uppercase() == "ERROR" {
            let reason = invoice_response
                .reason
                .as_deref()
                .unwrap_or("Unknown error");
            return Err(format!("Invoice generation failed: {}", reason));
        }
    let pr = invoice_response.pr.ok_or_else(|| {
        format!(
            "No invoice in response. Response size: {}",
            redact_body(&response_text)
        )
    })?;
    // The callback is remote input: before the invoice is displayed or paid it
    // must be a mainnet, unexpired invoice for exactly the amount the user
    // approved (see `utils::bolt11::validate_invoice`).
    crate::utils::bolt11::validate_invoice(
        &pr,
        crate::utils::bolt11::InvoiceExpectation::for_sats(amount_sats)?,
    )
    .map_err(|e| format!("Invoice check failed: {}", e))?;
    Ok(pr)
}
/// Decode bech32 LNURL to HTTPS URL
fn decode_lnurl(lnurl: &str) -> Result<String, String> {
    let (_, data) = bech32::decode(lnurl).map_err(|e| format!("Bech32 decode error: {}", e))?;
    String::from_utf8(data).map_err(|e| format!("UTF-8 conversion error: {}", e))
}
/// Clamp an optional plain LNURL comment to the server's `commentAllowed` limit.
fn clamp_non_zap_comment(comment: &str, comment_allowed: Option<u64>) -> Option<String> {
    let max = comment_allowed.filter(|&n| n > 0)? as usize;
    let trimmed = comment.trim();
    if trimmed.is_empty() {
        return None;
    }
    let truncated: String = trimmed.chars().take(max).collect();
    (!truncated.is_empty()).then_some(truncated)
}

/// Plain LNURL-pay invoice flow for `ZapVisibility::NonZap` (zero kind-9734 event,
/// zero `nostr=` parameter, works even when `allowsNostr` is false).
async fn generate_non_zap_lnurl_invoice(
    lud16_opt: Option<&str>,
    lud06_opt: Option<&str>,
    amount_sats: u64,
    comment: &str,
) -> Result<String, String> {
    if amount_sats == 0 {
        return Err("Zap amount must be at least 1 sat".to_string());
    }
    let amount_msats = amount_sats
        .checked_mul(1000)
        .ok_or_else(|| "Amount overflow - too many sats".to_string())?;
    let endpoint_url = if let Some(addr) = lud16_opt.map(str::trim).filter(|s| !s.is_empty()) {
        lnurl::lud16_to_url(addr).map_err(|e| format!("Invalid Lightning address: {e}"))?
    } else if let Some(raw) = lud06_opt.map(str::trim).filter(|s| !s.is_empty()) {
        lnurl::decode_lud06(raw).map_err(|e| format!("Invalid LNURL: {e}"))?
    } else {
        return Err("This artist hasn't set up a Lightning address".to_string());
    };
    let pay_info = lnurl::fetch_lnurl_pay_info_simple(&endpoint_url)
        .await
        .map_err(|e| format!("Failed to fetch Lightning pay info: {e}"))?;
    if amount_msats < pay_info.min_sendable || amount_msats > pay_info.max_sendable {
        return Err(format!(
            "Amount must be between {} and {} sats",
            pay_info.min_sendable.div_ceil(1000),
            pay_info.max_sendable / 1000,
        ));
    }
    let clamped_comment = clamp_non_zap_comment(comment, pay_info.comment_allowed);
    let invoice_response = lnurl::request_simple_invoice(
        &pay_info.callback,
        amount_msats,
        clamped_comment.as_deref(),
    )
    .await
    .map_err(|e| format!("Failed to get Lightning invoice: {e}"))?;
    Ok(invoice_response.pr)
}

/// Generate invoice for Nostr tracks using NIP-57 zap flow (or plain LNURL for `NonZap`).
async fn generate_nostr_zap_invoice(
    artist_pubkey: &str,
    track_coordinate: Option<&String>,
    profile: Option<&profiles::Profile>,
    amount_sats: u64,
    comment: &str,
    visibility: ZapVisibility,
) -> Result<String, String> {
    log::info!(
        "Starting Nostr zap flow for artist: {}, amount: {} sats, visibility: {:?}",
        artist_pubkey,
        amount_sats,
        visibility
    );
    let profile = profile.ok_or_else(|| "Artist profile not loaded yet".to_string())?;
    let lud16_opt = profile.lud16.as_deref();
    let lud06_opt = profile.lud06.as_deref();
    if lud16_opt.is_none() && lud06_opt.is_none() {
        return Err("This artist hasn't set up a Lightning address".to_string());
    }
    enum Nip57Visibility {
        Public,
        Anonymous,
        Private,
    }
    let nip57_vis = match visibility {
        ZapVisibility::NonZap => {
            return generate_non_zap_lnurl_invoice(lud16_opt, lud06_opt, amount_sats, comment)
                .await;
        }
        ZapVisibility::Public => Nip57Visibility::Public,
        ZapVisibility::Anonymous => Nip57Visibility::Anonymous,
        ZapVisibility::Private => Nip57Visibility::Private,
    };
    let (pay_info, amount_msats) = lnurl::prepare_zap(lud16_opt, lud06_opt, amount_sats)
        .await
        .map_err(|e| format!("Failed to prepare zap: {}", e))?;
    log::info!(
        "LNURL pay info received for nostr zap. Callback: {}",
        redact_url(&pay_info.callback)
    );
    let recipient_pubkey =
        PublicKey::parse(artist_pubkey).map_err(|e| format!("Invalid artist pubkey: {}", e))?;
    let mut relays: Vec<RelayUrl> = configured_write_relay_urls();
    let message = if comment.is_empty() {
        None
    } else {
        Some(comment.to_string())
    };
    let event_coordinate = match track_coordinate {
        Some(coord) => Some(
            Coordinate::parse(coord)
                .map_err(|e| format!("Invalid track coordinate '{}': {}", coord, e))?,
        ),
        None => None,
    };
    // For kind-31237 radio stations, include the dedicated radio relay in the
    // NIP-57 zap request `relays` tag so LNURL providers also publish the
    // kind-9735 zap receipt there (unless blocked or E2E override is active).
    if event_coordinate
        .as_ref()
        .is_some_and(|c| c.kind.as_u16() == crate::utils::radio::KIND_RADIO_STATION)
        && crate::stores::relay::e2e_override::active_e2e_relay().is_none()
        && !crate::stores::relay::is_relay_blocked(crate::stores::relay::specialty_urls::RADIO)
        && let Ok(radio_relay) = RelayUrl::parse(crate::stores::relay::specialty_urls::RADIO)
        && !relays.contains(&radio_relay)
    {
        relays.push(radio_relay);
    }
    let _client =
        nostr_client::get_client().ok_or_else(|| "Nostr client not available".to_string())?;
    let zap_request = match nip57_vis {
        Nip57Visibility::Public => {
            let builder = lnurl::create_zap_request_unsigned(
                recipient_pubkey,
                relays,
                amount_msats,
                message,
                None,
                event_coordinate,
                &[],
            );
            crate::stores::publish_queue::signing::sign_event_builder(builder)
                .await
                .map_err(|e| format!("Failed to sign zap request: {}", e))?
        }
        Nip57Visibility::Anonymous => dip03::build_anonymous_zap_request(
            recipient_pubkey,
            relays,
            amount_msats,
            message,
            None,
            event_coordinate,
            &[],
        )
        .map_err(|e| e.to_string())?,
        Nip57Visibility::Private => dip03::build_private_zap_request(
            recipient_pubkey,
            relays,
            amount_msats,
            message,
            None,
            event_coordinate,
            &[],
        )
        .await
        .map_err(|e| e.to_string())?,
    };
    log::info!("Zap request event created: {}", zap_request.id.to_hex());
    let invoice_response =
        lnurl::request_zap_invoice(&pay_info.callback, amount_msats, &zap_request, None)
            .await
            .map_err(|e| format!("Failed to get zap invoice: {}", e))?;
    Ok(invoice_response.pr)
}
#[allow(clippy::too_many_arguments)]
async fn execute_v4v_boost_with_status(
    value_block: &ValueBlock,
    amount_sats: u64,
    comment: &str,
    track: &music_player::MusicTrack,
    mut v4v_statuses: Signal<Vec<RecipientPaymentStatus>>,
    mut v4v_splits: Signal<Vec<RecipientSplit>>,
    boost_guard: crate::hooks::StaleGuard,
    boost_token: u64,
    session_gen: u64,
) -> Result<(), String> {
    let ctx = v4v_payment::build_boost_context(
        track,
        "boost",
        (!comment.is_empty()).then_some(comment),
        Some(*MUSIC_PLAYER.resolve().current_time().peek() as u64),
    );
    let splits = v4v_payment::calculate_splits(value_block, amount_sats);
    if splits.is_empty() {
        return Err("No valid payment splits calculated".to_string());
    }
    {
        let mut statuses_vec = Vec::with_capacity(splits.len());
        for _ in &splits {
            statuses_vec.push(RecipientPaymentStatus::Pending);
        }
        v4v_statuses.set(statuses_vec);
        v4v_splits.set(splits.clone());
    }
    let total_split: u64 = value_block
        .recipients
        .iter()
        .try_fold(0u64, |acc, r| acc.checked_add(r.split as u64))
        .unwrap_or(0);
    for (idx, split) in splits.iter().enumerate() {
        let has_instant_rail = nwc_store::is_connected()
            || !lightning_dispatch::ordered_ready_instant_rails(split.amount_sats.max(1), false)
                .is_empty();
        if boost_guard.is_stale(boost_token)
            || !crate::stores::auth_store::session_current(session_gen)
            || !has_instant_rail
        {
            return Err("Boost cancelled (dialog closed or wallet session changed)".to_string());
        }
        if split.amount_sats == 0 {
            if let Some(slot) = v4v_statuses.write().get_mut(idx) {
                *slot = RecipientPaymentStatus::Skipped("Amount too small".to_string());
            }
            continue;
        }
        if let Some(slot) = v4v_statuses.write().get_mut(idx) {
            *slot = RecipientPaymentStatus::Paying;
        }
        let outcome = v4v_payment::pay_recipient_via_nwc_verified(split, amount_sats, &ctx).await;
        if boost_guard.is_stale(boost_token)
            || !crate::stores::auth_store::session_current(session_gen)
        {
            return Err("Boost interrupted (dialog closed or wallet session changed)".to_string());
        }
        match outcome {
            v4v_payment::RecipientPaymentOutcome::Paid => {
                if let Some(slot) = v4v_statuses.write().get_mut(idx) {
                    *slot = RecipientPaymentStatus::Success;
                }
            }
            v4v_payment::RecipientPaymentOutcome::Uncertain(msg) => {
                log::warn!("V4V payment uncertain for {}: {}", split.recipient.address, msg);
                if let Some(slot) = v4v_statuses.write().get_mut(idx) {
                    *slot = RecipientPaymentStatus::Uncertain(msg);
                }
            }
            v4v_payment::RecipientPaymentOutcome::Failed(e) => {
                log::error!("V4V payment failed for {}: {}", split.recipient.address, e);
                if let Some(slot) = v4v_statuses.write().get_mut(idx) {
                    *slot = RecipientPaymentStatus::Failed(e);
                }
            }
        }
    }
    let statuses = v4v_statuses.read();
    let success_count = statuses
        .iter()
        .filter(|s| matches!(s, RecipientPaymentStatus::Success))
        .count();
    let uncertain_count = statuses
        .iter()
        .filter(|s| matches!(s, RecipientPaymentStatus::Uncertain(_)))
        .count();
    let total = statuses.len();
    if success_count == 0 && uncertain_count == 0 {
        return Err("All payment attempts failed".to_string());
    }
    if success_count == 0 && uncertain_count > 0 {
        return Err(
            "Payment timed out with unconfirmed status — check your wallet before retrying."
                .to_string(),
        );
    }
    if success_count < total {
        log::warn!(
            "V4V boost partially succeeded: {}/{} recipients ({} uncertain)",
            success_count,
            total,
            uncertain_count
        );
    }
    let _ = total_split;
    Ok(())
}

async fn generate_v4v_single_invoice(
    value_block: &ValueBlock,
    amount_sats: u64,
    comment: &str,
) -> Result<(String, u64), String> {
    if value_block.recipients.is_empty() {
        return Err("No payment recipients configured".to_string());
    }
    if value_block.recipients.len() > 1 {
        let has_lnaddress = value_block.recipients.iter().any(|r| {
            r.recipient_type.trim().eq_ignore_ascii_case("lnaddress") || r.address.contains('@')
        });
        let msg = if has_lnaddress {
            "Multi-recipient V4V boosts require an instant Lightning wallet (Spark, NWC, CLINK Debit, or Cashu). Configure a wallet in Payments Settings to boost this feed."
        } else {
            "Multi-recipient keysend V4V boosts require a connected NWC wallet. Please connect NWC in Payments Settings to boost this feed."
        };
        return Err(msg.to_string());
    }
    let recipient = &value_block.recipients[0];
    let is_lnaddress = recipient.recipient_type.trim().eq_ignore_ascii_case("lnaddress")
        || recipient.address.contains('@');
    if !is_lnaddress {
        return Err(format!(
            "Direct keysend payments to node {} require a wallet connection (NWC). Please connect your wallet in Settings.",
            recipient.address,
        ));
    }
    let lnaddress = &recipient.address;
    // Single recipient receives 100% of `amount_sats` (no overflow risk from `amount_sats * split`).
    let recipient_share = amount_sats;
    if recipient_share == 0 {
        return Err("Boost amount must be greater than 0 sats".to_string());
    }
    let amount_msats = recipient_share
        .checked_mul(1000)
        .ok_or_else(|| format!("Boost amount {recipient_share} sats overflows msats"))?;
    let recipient_name = recipient.name.as_deref().unwrap_or("Podcast Creator");
    let full_comment = if comment.is_empty() {
        format!("V4V boost to {}", recipient_name)
    } else {
        comment.to_string()
    };
    // Resolve standard LNURL-pay endpoint without requiring NIP-57 `allowsNostr: true`.
    let lnurl_url = lnurl::lud16_to_url(lnaddress)
        .map_err(|e| format!("Invalid Lightning Address '{}': {}", lnaddress, e))?;
    let pay_info = lnurl::fetch_lnurl_pay_info_simple(&lnurl_url)
        .await
        .map_err(|e| format!("Failed to resolve Lightning Address '{}': {}", lnaddress, e))?;
    if amount_msats < pay_info.min_sendable || amount_msats > pay_info.max_sendable {
        return Err(format!(
            "Amount {} sats out of range for '{}' (min {} / max {} sats)",
            recipient_share,
            lnaddress,
            pay_info.min_sendable.div_ceil(1000),
            pay_info.max_sendable / 1000
        ));
    }
    lnurl::validate_url(&pay_info.callback)
        .map_err(|e| format!("Unsafe LNURL callback URL: {}", e))?;
    let mut callback_url = pay_info.callback.clone();
    let separator = if callback_url.contains('?') { "&" } else { "?" };
    callback_url.push_str(&format!("{}amount={}", separator, amount_msats));
    if !full_comment.is_empty()
        && let Some(max_comment) = pay_info.comment_allowed.filter(|&m| m > 0)
    {
            let max = max_comment as usize;
            let char_count = full_comment.chars().count();
            let text = if char_count <= max {
                full_comment.clone()
            } else {
                full_comment.chars().take(max).collect()
            };
            let encoded = urlencoding::encode(&text).to_string();
            if !encoded.is_empty() {
                callback_url.push_str(&format!("&comment={encoded}"));
            }
        }
    let client = crate::platform::http::http_client()
        .map_err(|e| format!("HTTP client init failed: {}", e))?;
    let response = client
        .get(&callback_url)
        .send()
        .await
        .map_err(|e| format!("Failed to request invoice: {}", e))?;
    let response = response
        .error_for_status()
        .map_err(|e| format!("Invoice request failed: {}", e))?;
    let invoice_response: InvoiceResponse = response
        .json()
        .await
        .map_err(|e| format!("Failed to parse invoice response: {}", e))?;
    if let Some(error) = &invoice_response.error {
        return Err(format!("Invoice generation failed: {}", error));
    }
    if let Some(status) = &invoice_response.status
        && status.to_uppercase() == "ERROR" {
            let reason = invoice_response
                .reason
                .as_deref()
                .unwrap_or("Unknown error");
            return Err(format!("Invoice generation failed: {}", reason));
        }
    let pr = invoice_response
        .pr
        .ok_or_else(|| "No invoice in response".to_string())?;
    // The callback is remote input: before the invoice is displayed or paid it
    // must be a mainnet, unexpired invoice for exactly the recipient's share
    // the user approved (see `utils::bolt11::validate_invoice`).
    crate::utils::bolt11::validate_invoice(
        &pr,
        crate::utils::bolt11::InvoiceExpectation::for_sats(recipient_share)?,
    )
    .map_err(|e| format!("Invoice check failed: {}", e))?;
    Ok((pr, recipient_share))
}

#[derive(Debug, PartialEq, Eq)]
enum InvoiceResult {
    /// The invoice, and the amount in sats it was validated for at
    /// generation.
    Invoice(String, u64),
    V4vDirectPaid,
}

#[derive(Debug, PartialEq, Eq)]
enum ZapOutcomeAction {
    DropStale,
    ApplyInvoice(String, u64),
    ApplyV4vDirectPaid { publish_boostagram: bool },
    ApplyError(String),
}

fn decide_zap_outcome_action(
    is_stale: bool,
    session_current: bool,
    result: Result<InvoiceResult, String>,
    wants_boostagram: bool,
    has_signer: bool,
) -> ZapOutcomeAction {
    if is_stale || !session_current {
        return ZapOutcomeAction::DropStale;
    }
    match result {
        Ok(InvoiceResult::Invoice(inv, sats)) => ZapOutcomeAction::ApplyInvoice(inv, sats),
        Ok(InvoiceResult::V4vDirectPaid) => ZapOutcomeAction::ApplyV4vDirectPaid {
            publish_boostagram: wants_boostagram && has_signer,
        },
        Err(e) => ZapOutcomeAction::ApplyError(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_boost_guard_drops_all_post_fetch_outcomes() {
        assert_eq!(
            decide_zap_outcome_action(
                true,
                true,
                Ok(InvoiceResult::Invoice("lnbc1artist_a".to_string(), 100)),
                true,
                true,
            ),
            ZapOutcomeAction::DropStale
        );
        assert_eq!(
            decide_zap_outcome_action(true, true, Ok(InvoiceResult::V4vDirectPaid), true, true),
            ZapOutcomeAction::DropStale
        );
        assert_eq!(
            decide_zap_outcome_action(true, true, Err("boom".to_string()), true, true),
            ZapOutcomeAction::DropStale
        );
    }

    #[test]
    fn superseded_session_drops_all_post_fetch_outcomes_and_boostagram() {
        assert_eq!(
            decide_zap_outcome_action(
                false,
                false,
                Ok(InvoiceResult::Invoice("lnbc1artist_a".to_string(), 500)),
                true,
                true,
            ),
            ZapOutcomeAction::DropStale
        );
        assert_eq!(
            decide_zap_outcome_action(false, false, Ok(InvoiceResult::V4vDirectPaid), true, true),
            ZapOutcomeAction::DropStale
        );
        assert_eq!(
            decide_zap_outcome_action(false, false, Err("timeout".to_string()), true, true),
            ZapOutcomeAction::DropStale
        );
    }

    #[test]
    fn fresh_matching_session_applies_invoice_v4v_and_error() {
        assert_eq!(
            decide_zap_outcome_action(
                false,
                true,
                Ok(InvoiceResult::Invoice("lnbc1artist_b".to_string(), 210)),
                true,
                true,
            ),
            ZapOutcomeAction::ApplyInvoice("lnbc1artist_b".to_string(), 210)
        );
        assert_eq!(
            decide_zap_outcome_action(false, true, Ok(InvoiceResult::V4vDirectPaid), true, true),
            ZapOutcomeAction::ApplyV4vDirectPaid {
                publish_boostagram: true
            }
        );
        assert_eq!(
            decide_zap_outcome_action(false, true, Ok(InvoiceResult::V4vDirectPaid), true, false),
            ZapOutcomeAction::ApplyV4vDirectPaid {
                publish_boostagram: false
            }
        );
        assert_eq!(
            decide_zap_outcome_action(false, true, Err("lnurl error".to_string()), true, true),
            ZapOutcomeAction::ApplyError("lnurl error".to_string())
        );
    }

    #[test]
    fn non_zap_comment_clamping_respects_server_limit() {
        assert_eq!(clamp_non_zap_comment("Great track!", None), None);
        assert_eq!(clamp_non_zap_comment("Great track!", Some(0)), None);
        assert_eq!(clamp_non_zap_comment("   ", Some(50)), None);
        assert_eq!(
            clamp_non_zap_comment("  Great track!  ", Some(5)),
            Some("Great".to_string())
        );
        assert_eq!(
            clamp_non_zap_comment("Hi", Some(50)),
            Some("Hi".to_string())
        );
    }
}
