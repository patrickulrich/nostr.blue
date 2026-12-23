//! Publishing modals for Attestations (`31871`), Attestation Requests (`31872`),
//! and Attestor Recommendations (`30392` + `31873`).

use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::{Modal, UserAvatar};
use crate::hooks::use_profile_typeahead::{use_profile_typeahead, TypeaheadOptions};
use crate::stores::social::attestation_store;
use crate::utils::format::truncate_pubkey;
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostr::event::Event;
use nostr::key::PublicKey;
use nostrblue_protocol::attestations::{AssertionRef, AttestationStatus};
use std::time::Duration;

fn default_d_tag_for(assertion_ref: &AssertionRef) -> String {
    let key = assertion_ref.canonical_key();
    let short: String = key.chars().take(32).collect();
    format!("att-{short}")
}

/// Modal composer to publish or update a kind-`31871` Attestation.
#[component]
pub fn AttestModal(
    assertion_ref: AssertionRef,
    #[props(default)] existing_d_tag: Option<String>,
    #[props(default)] initial_status: Option<AttestationStatus>,
    #[props(default)] request_ref: Option<String>,
    on_close: EventHandler<()>,
    #[props(default)] on_published: Option<EventHandler<Event>>,
) -> Element {
    let open = use_signal(|| true);
    let toast = consume_toast();
    let default_d = existing_d_tag
        .clone()
        .unwrap_or_else(|| default_d_tag_for(&assertion_ref));
    let mut d_tag = use_signal(move || default_d);
    let mut status = use_signal(move || initial_status.unwrap_or(AttestationStatus::Valid));
    let mut duration_preset = use_signal(|| "perpetual".to_string());
    let mut custom_days = use_signal(|| "90".to_string());
    let mut sync_nip40 = use_signal(|| false);
    let mut reasoning = use_signal(String::new);
    let mut submitting = use_signal(|| false);
    let mut error_msg = use_signal(|| None::<String>);

    let target_for_submit = assertion_ref.clone();
    let req_for_submit = request_ref.clone();

    let handle_submit = move |_| {
        let target = target_for_submit.clone();
        let req = req_for_submit.clone();
        let d = d_tag.read().trim().to_string();
        let st = *status.read();
        let preset = duration_preset.read().clone();
        let days_str = custom_days.read().clone();
        let sync_exp = *sync_nip40.read();
        let content = reasoning.read().trim().to_string();

        if d.is_empty() {
            error_msg.set(Some("Identifier (d-tag) is required.".to_string()));
            return;
        }
        let now = crate::platform::timestamp::now_secs();
        let (valid_from, valid_to) = match preset.as_str() {
            "30d" => (Some(now), Some(now.saturating_add(30 * 86_400))),
            "90d" => (Some(now), Some(now.saturating_add(90 * 86_400))),
            "365d" => (Some(now), Some(now.saturating_add(365 * 86_400))),
            "custom" => match days_str.trim().parse::<u64>() {
                Ok(days) if days > 0 && days <= 36_500 => {
                    (Some(now), Some(now.saturating_add(days.saturating_mul(86_400))))
                }
                _ => {
                    error_msg.set(Some("Enter a valid number of days (1–36500).".to_string()));
                    return;
                }
            },
            _ => (Some(now), None),
        };
        let nip40_expiration = if sync_exp { valid_to } else { None };

        submitting.set(true);
        error_msg.set(None);
        spawn(async move {
            match attestation_store::publish_attestation(
                &d,
                &target,
                None,
                st,
                valid_from,
                valid_to,
                nip40_expiration,
                req.as_deref(),
                &content,
            )
            .await
            {
                Ok(ev) => {
                    toast.success(
                        format!("Attestation ({}) published", st.as_str()),
                        ToastOptions::new()
                            .duration(Duration::from_secs(3))
                            .permanent(false),
                    );
                    if let Some(cb) = on_published {
                        cb.call(ev);
                    }
                    on_close.call(());
                }
                Err(e) => {
                    error_msg.set(Some(e));
                    submitting.set(false);
                }
            }
        });
    };

    let status_options = [
        (AttestationStatus::Valid, "✓ Valid", "Verified as accurate / authentic"),
        (AttestationStatus::Verifying, "⏳ Verifying", "Verification in progress"),
        (AttestationStatus::Invalid, "✕ Invalid", "Verified as false / disputed"),
        (AttestationStatus::Revoked, "⊘ Revoked", "Retract a prior attestation"),
    ];

    rsx! {
        Modal {
            open,
            size: ModalSize::Md,
            class: "bg-background p-6 mx-4 max-h-[85vh] overflow-y-auto scrollbar-styled".to_string(),
            on_close: Some(EventHandler::new(move |_| on_close.call(()))),
            div { class: "flex justify-between items-center mb-4",
                DialogTitle { class: "text-lg font-bold",
                    if existing_d_tag.is_some() {
                        "Update Attestation"
                    } else {
                        "Publish Attestation"
                    }
                }
                button {
                    r#type: "button",
                    class: "text-muted-foreground hover:text-foreground",
                    onclick: move |_| on_close.call(()),
                    "✕"
                }
            }
            div { class: "space-y-4",
                div { class: "p-2.5 rounded-lg bg-muted/50 border border-border text-xs font-mono truncate",
                    "Target: {assertion_ref.canonical_key()}"
                }
                div {
                    label { class: "block text-sm font-medium mb-2", "Attestation Status" }
                    div { class: "grid grid-cols-2 gap-2",
                        for (opt_status, opt_label, opt_hint) in status_options {
                            button {
                                r#type: "button",
                                class: if *status.read() == opt_status {
                                    "p-2.5 rounded-lg border-2 border-primary bg-primary/10 text-left transition"
                                } else {
                                    "p-2.5 rounded-lg border border-border hover:bg-accent/50 text-left transition"
                                },
                                onclick: move |_| status.set(opt_status),
                                div { class: "text-sm font-semibold", "{opt_label}" }
                                div { class: "text-[11px] text-muted-foreground", "{opt_hint}" }
                            }
                        }
                    }
                }
                div {
                    label { class: "block text-sm font-medium mb-1.5", "Validity Window" }
                    select {
                        class: "w-full px-3 py-2 text-sm bg-background border border-border rounded-lg",
                        value: "{duration_preset}",
                        onchange: move |e| duration_preset.set(e.value()),
                        option { value: "perpetual", "Perpetual (no end date)" }
                        option { value: "30d", "30 days from now" }
                        option { value: "90d", "90 days from now" }
                        option { value: "365d", "1 year from now" }
                        option { value: "custom", "Custom duration (days)" }
                    }
                    if duration_preset.read().as_str() == "custom" {
                        input {
                            r#type: "number",
                            min: "1",
                            max: "36500",
                            class: "mt-2 w-full px-3 py-2 text-sm bg-background border border-border rounded-lg",
                            value: "{custom_days}",
                            oninput: move |e| custom_days.set(e.value()),
                            placeholder: "Number of days",
                        }
                    }
                    if duration_preset.read().as_str() != "perpetual" {
                        label { class: "mt-2 flex items-center gap-2 text-xs text-muted-foreground cursor-pointer",
                            input {
                                r#type: "checkbox",
                                checked: *sync_nip40.read(),
                                onchange: move |e| sync_nip40.set(e.checked()),
                            }
                            "Also set NIP-40 relay expiration tag to match end date"
                        }
                    }
                }
                div {
                    label { class: "block text-sm font-medium mb-1.5", "Evidence / Reasoning (optional)" }
                    textarea {
                        class: "w-full px-3 py-2 text-sm bg-background border border-border rounded-lg resize-none",
                        rows: 3,
                        placeholder: "Describe how you verified this assertion or why it is invalid/revoked...",
                        value: "{reasoning}",
                        oninput: move |e| reasoning.set(e.value()),
                    }
                }
                if existing_d_tag.is_none() {
                    div {
                        label { class: "block text-xs font-medium text-muted-foreground mb-1",
                            "Identifier (d-tag, replaceable slot)"
                        }
                        input {
                            r#type: "text",
                            class: "w-full px-3 py-1.5 text-xs font-mono bg-background border border-border rounded-lg",
                            value: "{d_tag}",
                            oninput: move |e| d_tag.set(e.value()),
                        }
                    }
                }
                if let Some(err) = error_msg.read().as_ref() {
                    div { class: "text-xs text-red-500 bg-red-500/10 border border-red-500/20 rounded-lg p-2.5",
                        "{err}"
                    }
                }
                div { class: "flex justify-end gap-2 pt-2",
                    button {
                        r#type: "button",
                        class: "px-4 py-2 text-sm text-muted-foreground hover:text-foreground",
                        disabled: *submitting.read(),
                        onclick: move |_| on_close.call(()),
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        class: "px-4 py-2 text-sm font-medium bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 disabled:opacity-50",
                        disabled: *submitting.read(),
                        onclick: handle_submit,
                        if *submitting.read() {
                            "Publishing..."
                        } else {
                            "Publish Attestation"
                        }
                    }
                }
            }
        }
    }
}

/// Modal composer to publish a kind-`31872` Attestation Request.
#[component]
pub fn RequestAttestationModal(
    assertion_ref: AssertionRef,
    on_close: EventHandler<()>,
    #[props(default)] on_published: Option<EventHandler<Event>>,
) -> Element {
    let open = use_signal(|| true);
    let toast = consume_toast();
    let mut query = use_signal(String::new);
    let enabled = use_signal(|| true);
    let participants = use_signal(Vec::<PublicKey>::new);
    let typeahead = use_profile_typeahead(query, enabled, participants, TypeaheadOptions::default());

    let mut selected_attestors = use_signal(Vec::<(String, String)>::new);
    let mut instructions = use_signal(String::new);
    #[cfg(feature = "cashu")]
    let mut cashu_token = use_signal(String::new);
    let mut submitting = use_signal(|| false);
    let mut error_msg = use_signal(|| None::<String>);

    let target_for_submit = assertion_ref.clone();

    let handle_submit = move |_| {
        let target = target_for_submit.clone();
        let attestor_hexes: Vec<String> = selected_attestors
            .read()
            .iter()
            .map(|(pk, _)| pk.clone())
            .collect();
        let content = instructions.read().trim().to_string();
        #[cfg(feature = "cashu")]
        let token_opt: Option<String> = {
            let trimmed = cashu_token.read().trim().to_string();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        };
        #[cfg(not(feature = "cashu"))]
        let token_opt: Option<String> = None;

        let d_tag = format!(
            "req-{}-{}",
            crate::platform::timestamp::now_secs(),
            target.canonical_key().chars().take(16).collect::<String>()
        );
        submitting.set(true);
        error_msg.set(None);
        spawn(async move {
            match attestation_store::publish_attestation_request(
                &d_tag,
                &target,
                None,
                &attestor_hexes,
                token_opt.as_deref(),
                &content,
            )
            .await
            {
                Ok(ev) => {
                    toast.success(
                        "Attestation request published".to_string(),
                        ToastOptions::new()
                            .duration(Duration::from_secs(3))
                            .permanent(false),
                    );
                    if let Some(cb) = on_published {
                        cb.call(ev);
                    }
                    on_close.call(());
                }
                Err(e) => {
                    error_msg.set(Some(e));
                    submitting.set(false);
                }
            }
        });
    };

    let search_hits = typeahead.results();
    let show_dropdown = !query.read().trim().is_empty() && !search_hits.is_empty();

    rsx! {
        Modal {
            open,
            size: ModalSize::Md,
            class: "bg-background p-6 mx-4 max-h-[85vh] overflow-y-auto scrollbar-styled".to_string(),
            on_close: Some(EventHandler::new(move |_| on_close.call(()))),
            div { class: "flex justify-between items-center mb-4",
                DialogTitle { class: "text-lg font-bold", "Request Attestation" }
                button {
                    r#type: "button",
                    class: "text-muted-foreground hover:text-foreground",
                    onclick: move |_| on_close.call(()),
                    "✕"
                }
            }
            div { class: "space-y-4",
                div { class: "p-2.5 rounded-lg bg-muted/50 border border-border text-xs font-mono truncate",
                    "Target: {assertion_ref.canonical_key()}"
                }
                div { class: "relative",
                    label { class: "block text-sm font-medium mb-1.5",
                        "Requested Attestors (optional — leave empty for open request)"
                    }
                    if !selected_attestors.read().is_empty() {
                        div { class: "flex flex-wrap gap-1.5 mb-2",
                            for (pk, label) in selected_attestors.read().clone() {
                                {
                                    let pk_rm = pk.clone();
                                    rsx! {
                                        span {
                                            key: "{pk}",
                                            class: "inline-flex items-center gap-1 px-2 py-0.5 text-xs rounded-full bg-primary/10 text-primary border border-primary/20",
                                            "{label}"
                                            button {
                                                r#type: "button",
                                                class: "hover:text-destructive",
                                                onclick: move |_| {
                                                    selected_attestors.write().retain(|(k, _)| k != &pk_rm);
                                                },
                                                "×"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    input {
                        r#type: "text",
                        class: "w-full px-3 py-2 text-sm bg-background border border-border rounded-lg",
                        placeholder: "Search by name, NIP-05, or npub...",
                        value: "{query}",
                        oninput: move |e| query.set(e.value()),
                    }
                    if show_dropdown {
                        div { class: "mt-1 max-h-48 overflow-y-auto scrollbar-styled rounded-lg border border-border bg-card shadow-lg divide-y divide-border",
                            for hit in search_hits.into_iter().take(6) {
                                {
                                    let pk_hex = hit.pubkey.to_hex();
                                    let display = hit.get_display_name();
                                    let pk_add = pk_hex.clone();
                                    let label_add = display.clone();
                                    rsx! {
                                        button {
                                            key: "{pk_hex}",
                                            r#type: "button",
                                            class: "w-full px-3 py-2 flex items-center gap-2 text-left hover:bg-accent transition",
                                            onclick: move |_| {
                                                let mut list = selected_attestors.write();
                                                if !list.iter().any(|(k, _)| k == &pk_add) {
                                                    list.push((pk_add.clone(), label_add.clone()));
                                                }
                                                drop(list);
                                                query.set(String::new());
                                            },
                                            UserAvatar {
                                                picture: hit.picture.clone(),
                                                name: display.clone(),
                                                class: "w-6 h-6 rounded-full shrink-0".to_string(),
                                                disc_class: "bg-accent text-foreground text-[10px] font-bold".to_string(),
                                                alt: "Avatar".to_string(),
                                                author_pubkey: Some(pk_hex.clone()),
                                            }
                                            div { class: "min-w-0",
                                                div { class: "text-xs font-medium truncate", "{display}" }
                                                if let Some(ref nip05) = hit.nip05 {
                                                    div { class: "text-[11px] text-muted-foreground truncate", "{nip05}" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                div {
                    label { class: "block text-sm font-medium mb-1.5", "Instructions / Context (optional)" }
                    textarea {
                        class: "w-full px-3 py-2 text-sm bg-background border border-border rounded-lg resize-none",
                        rows: 3,
                        placeholder: "What would you like verified? Provide supporting links or instructions...",
                        value: "{instructions}",
                        oninput: move |e| instructions.set(e.value()),
                    }
                }
                {
                    #[cfg(feature = "cashu")]
                    {
                        rsx! {
                            div {
                                label { class: "block text-sm font-medium mb-1", "Optional Cashu Bounty Token" }
                                input {
                                    r#type: "text",
                                    class: "w-full px-3 py-2 text-xs font-mono bg-background border border-border rounded-lg",
                                    placeholder: "cashuA... or cashuB... (P2PK-locked recommended)",
                                    value: "{cashu_token}",
                                    oninput: move |e| cashu_token.set(e.value()),
                                }
                                p { class: "mt-1 text-[11px] text-muted-foreground",
                                    "Public Nostr events are visible to everyone — lock Cashu bounty tokens to the attestor's pubkey (P2PK) before attaching."
                                }
                            }
                        }
                    }
                    #[cfg(not(feature = "cashu"))]
                    {
                        rsx! {}
                    }
                }
                if let Some(err) = error_msg.read().as_ref() {
                    div { class: "text-xs text-red-500 bg-red-500/10 border border-red-500/20 rounded-lg p-2.5",
                        "{err}"
                    }
                }
                div { class: "flex justify-end gap-2 pt-2",
                    button {
                        r#type: "button",
                        class: "px-4 py-2 text-sm text-muted-foreground hover:text-foreground",
                        disabled: *submitting.read(),
                        onclick: move |_| on_close.call(()),
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        class: "px-4 py-2 text-sm font-medium bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 disabled:opacity-50",
                        disabled: *submitting.read(),
                        onclick: handle_submit,
                        if *submitting.read() {
                            "Publishing..."
                        } else {
                            "Send Request"
                        }
                    }
                }
            }
        }
    }
}

/// Modal to recommend a user as a Trusted Attestor for a specific assertion kind
/// (dual-writes kind `30392` `t=trusted-attestor` + legacy `31873`).
#[component]
pub fn RecommendAttestorModal(
    target_pubkey_hex: String,
    on_close: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let toast = consume_toast();
    let mut selected_kind = use_signal(|| "1".to_string());
    let mut custom_kind = use_signal(String::new);
    let mut reason = use_signal(String::new);
    let mut submitting = use_signal(|| false);
    let mut error_msg = use_signal(|| None::<String>);

    let target_pk = target_pubkey_hex.clone();
    let handle_submit = move |_| {
        let pk = target_pk.clone();
        let kind_str = if selected_kind.read().as_str() == "custom" {
            custom_kind.read().clone()
        } else {
            selected_kind.read().clone()
        };
        let Ok(kind_num) = kind_str.trim().parse::<u16>() else {
            error_msg.set(Some("Enter a valid Nostr event kind number (0–65535).".to_string()));
            return;
        };
        let note = reason.read().trim().to_string();
        submitting.set(true);
        error_msg.set(None);
        spawn(async move {
            match attestation_store::publish_attestor_recommendation(&pk, kind_num, &note).await {
                Ok(_) => {
                    toast.success(
                        format!("Recommended as attestor for kind {kind_num}"),
                        ToastOptions::new()
                            .duration(Duration::from_secs(3))
                            .permanent(false),
                    );
                    on_close.call(());
                }
                Err(e) => {
                    error_msg.set(Some(e));
                    submitting.set(false);
                }
            }
        });
    };

    rsx! {
        Modal {
            open,
            size: ModalSize::Md,
            class: "bg-background p-6 mx-4".to_string(),
            on_close: Some(EventHandler::new(move |_| on_close.call(()))),
            div { class: "flex justify-between items-center mb-4",
                DialogTitle { class: "text-lg font-bold", "Recommend as Attestor" }
                button {
                    r#type: "button",
                    class: "text-muted-foreground hover:text-foreground",
                    onclick: move |_| on_close.call(()),
                    "✕"
                }
            }
            div { class: "space-y-4",
                p { class: "text-xs text-muted-foreground",
                    "Endorse {truncate_pubkey(&target_pubkey_hex)} as a trusted attestor (publishes Trusted Lists kind 30392 + legacy kind 31873)."
                }
                div {
                    label { class: "block text-sm font-medium mb-1.5", "Assertion Kind" }
                    select {
                        class: "w-full px-3 py-2 text-sm bg-background border border-border rounded-lg",
                        value: "{selected_kind}",
                        onchange: move |e| selected_kind.set(e.value()),
                        option { value: "1", "Kind 1 — Notes" }
                        option { value: "30023", "Kind 30023 — Articles" }
                        option { value: "30402", "Kind 30402 — Marketplace Products" }
                        option { value: "30301", "Kind 30301 — App / Software Releases" }
                        option { value: "30617", "Kind 30617 — Git Repositories" }
                        option { value: "custom", "Custom kind..." }
                    }
                    if selected_kind.read().as_str() == "custom" {
                        input {
                            r#type: "number",
                            min: "0",
                            max: "65535",
                            class: "mt-2 w-full px-3 py-2 text-sm bg-background border border-border rounded-lg",
                            placeholder: "Event kind number",
                            value: "{custom_kind}",
                            oninput: move |e| custom_kind.set(e.value()),
                        }
                    }
                }
                div {
                    label { class: "block text-sm font-medium mb-1.5", "Endorsement Note (optional)" }
                    textarea {
                        class: "w-full px-3 py-2 text-sm bg-background border border-border rounded-lg resize-none",
                        rows: 3,
                        placeholder: "Why do you trust this attestor for this domain?",
                        value: "{reason}",
                        oninput: move |e| reason.set(e.value()),
                    }
                }
                if let Some(err) = error_msg.read().as_ref() {
                    div { class: "text-xs text-red-500", "{err}" }
                }
                div { class: "flex justify-end gap-2 pt-2",
                    button {
                        r#type: "button",
                        class: "px-4 py-2 text-sm text-muted-foreground hover:text-foreground",
                        disabled: *submitting.read(),
                        onclick: move |_| on_close.call(()),
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        class: "px-4 py-2 text-sm font-medium bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 disabled:opacity-50",
                        disabled: *submitting.read(),
                        onclick: handle_submit,
                        if *submitting.read() {
                            "Publishing..."
                        } else {
                            "Recommend Attestor"
                        }
                    }
                }
            }
        }
    }
}
