//! Portable Reputation card for `/settings/mostro` (`mostro` v0.20.5).
//!
//! Lets users export a cryptographically signed kind-38388 reputation
//! attestation from a daemon advertising `reputation_issuer`, sign an optional
//! `ReputationRebind` authorization when migrating identity keys, and import a
//! verified attestation onto a destination daemon advertising
//! `reputation_import_issuers`.

use crate::components::CopyButton;
use crate::stores::mostro::{
    reputation_portability::{self, SAVED_ATTESTATIONS},
    MOSTRO_KEYS, MOSTRO_NODE_CONFIG, MOSTRO_PRIVACY_MODE, OWN_REPUTATION,
};
use crate::utils::format::truncate_pubkey;
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use std::time::Duration;

#[component]
pub fn ReputationPortabilityCard() -> Element {
    use_effect(move || {
        reputation_portability::init_from_cache();
    });

    let node_cfg = MOSTRO_NODE_CONFIG.read().clone();
    let privacy = *MOSTRO_PRIVACY_MODE.read();
    let own_rep = OWN_REPUTATION.read().clone();
    let my_identity_hex = match &*MOSTRO_KEYS.read() {
        crate::stores::mostro::keys::MostroKeyState::Ready(k) => {
            k.identity_keys.public_key().to_hex()
        }
        _ => String::new(),
    };

    let mut export_dest = use_signal(String::new);
    let mut export_rebind = use_signal(String::new);
    let mut show_rebind_helper = use_signal(|| false);
    let mut rebind_issuer = use_signal(String::new);
    let mut rebind_new_dest = use_signal(String::new);
    let mut rebind_signed = use_signal(|| Option::<String>::None);
    let mut exporting = use_signal(|| false);
    let mut export_error = use_signal(|| Option::<String>::None);
    let mut confirm_different_dest = use_signal(|| false);

    let mut import_json = use_signal(String::new);
    let mut importing = use_signal(|| false);
    let mut import_error = use_signal(|| Option::<String>::None);

    let Some(cfg) = node_cfg else {
        return rsx! {};
    };

    let export_supported = cfg.reputation_issuer.is_some();
    let import_supported = cfg.reputation_import_enabled;
    let saved = SAVED_ATTESTATIONS.read().clone();

    let dest_trimmed = export_dest.read().trim().to_string();
    let is_different_dest = if dest_trimmed.is_empty() {
        false
    } else if let Ok(parsed_pk) = nostr::prelude::PublicKey::parse(&dest_trimmed) {
        !parsed_pk.to_hex().eq_ignore_ascii_case(&my_identity_hex)
    } else {
        !dest_trimmed.eq_ignore_ascii_case(&my_identity_hex)
    };
    let lnp2pbot_url = if my_identity_hex.is_empty() {
        None
    } else {
        reputation_portability::build_lnp2pbot_reputation_url(&my_identity_hex)
    };

    let preview = {
        let raw = import_json.read();
        if raw.trim().is_empty() {
            None
        } else {
            Some(reputation_portability::parse_attestation_for_import(&raw))
        }
    };
    let import_preview_valid = match &preview {
        Some(Ok((att, _))) => {
            let issuer_hex = att.issuer.to_hex();
            let trusted = cfg
                .reputation_import_issuers
                .iter()
                .any(|k| k.eq_ignore_ascii_case(&issuer_hex));
            let is_self_issued = cfg
                .reputation_issuer
                .as_deref()
                .is_some_and(|own| own.eq_ignore_ascii_case(&issuer_hex))
                || cfg.pubkey.eq_ignore_ascii_case(&issuer_hex);
            trusted && !is_self_issued
        }
        _ => false,
    };

    let on_export = move |_| {
        let dest = export_dest.read().trim().to_string();
        let rebind = {
            let r = export_rebind.read().trim().to_string();
            if r.is_empty() { None } else { Some(r) }
        };
        exporting.set(true);
        export_error.set(None);
        spawn(async move {
            match reputation_portability::export_reputation_from_active_daemon(&dest, rebind).await
            {
                Ok(att) => {
                    confirm_different_dest.set(false);
                    export_rebind.set(String::new());
                    let toast = consume_toast();
                    toast.info(
                        "Reputation exported".to_string(),
                        ToastOptions::new()
                            .description(format!(
                                "Issued attestation for {} reviews ({}★).",
                                att.reviews,
                                att.rating_text()
                            ))
                            .duration(Duration::from_secs(5)),
                    );
                }
                Err(e) => export_error.set(Some(e)),
            }
            exporting.set(false);
        });
    };

    let on_import = move |_| {
        let raw = import_json.read().trim().to_string();
        if raw.is_empty() {
            import_error.set(Some("Paste a signed kind-38388 attestation JSON first.".to_string()));
            return;
        }
        importing.set(true);
        import_error.set(None);
        spawn(async move {
            match reputation_portability::import_reputation_to_active_daemon(&raw).await {
                Ok(()) => {
                    import_json.set(String::new());
                    let toast = consume_toast();
                    toast.info(
                        "Reputation imported".to_string(),
                        ToastOptions::new()
                            .description("Your portable reputation has been merged on this daemon.".to_string())
                            .duration(Duration::from_secs(5)),
                    );
                }
                Err(e) => import_error.set(Some(e)),
            }
            importing.set(false);
        });
    };

    rsx! {
        div { class: "p-4 bg-card border border-border rounded-lg space-y-4",
            div { class: "flex items-center justify-between gap-2",
                div {
                    h3 { class: "text-sm font-semibold", "Portable Reputation (v2)" }
                    p { class: "text-xs text-muted-foreground",
                        "Carry your verified trading history between Mostro daemons via signed kind-38388 attestations."
                    }
                }
                div { class: "flex gap-1.5 shrink-0",
                    if export_supported {
                        span { class: "px-2 py-0.5 text-[11px] rounded bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 font-medium",
                            "Export Ready"
                        }
                    }
                    if import_supported {
                        span { class: "px-2 py-0.5 text-[11px] rounded bg-blue-500/15 text-blue-700 dark:text-blue-300 font-medium",
                            "Import Ready"
                        }
                    }
                }
            }

            if privacy {
                div { class: "p-3 rounded-lg bg-amber-500/10 border border-amber-500/30 text-xs text-amber-700 dark:text-amber-300",
                    "Full Privacy Mode is enabled. Switch to Identity (Reputation) Mode above to export or import portable reputation."
                }
            } else if !export_supported && !import_supported {
                p { class: "text-xs text-muted-foreground",
                    "The active daemon does not advertise reputation export (`reputation_issuer`) or import (`reputation_import_issuers`) in its kind-38385 info event."
                }
            } else {
                // Export Section
                if export_supported {
                    div { class: "p-3 rounded-lg border border-border bg-muted/20 space-y-3",
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                "Export From Active Daemon"
                            }
                            if let Some(ref rep) = own_rep {
                                span { class: "text-xs font-mono text-muted-foreground",
                                    "{rep.reviews} reviews · {rep.rating:.2}★"
                                }
                            }
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Requires at least 10 completed native trades and 5 native ratings. Leave destination blank to bind to your current Mostro identity key (recommended when moving across daemons with the same mnemonic)."
                        }
                        div { class: "space-y-1.5",
                            label { class: "text-xs font-medium", "Destination Identity Pubkey (optional, defaults to yours)" }
                            input {
                                class: "w-full px-3 py-2 bg-background border border-border rounded-lg text-xs font-mono",
                                r#type: "text",
                                placeholder: "{my_identity_hex}",
                                value: "{export_dest}",
                                oninput: move |e| {
                                    export_dest.set(e.value());
                                    confirm_different_dest.set(false);
                                },
                                disabled: *exporting.read(),
                            }
                        }
                        if is_different_dest {
                            label { class: "flex items-start gap-2 p-2.5 rounded-lg border border-amber-500/30 bg-amber-500/10 text-xs text-amber-700 dark:text-amber-300 cursor-pointer",
                                input {
                                    r#type: "checkbox",
                                    class: "mt-0.5",
                                    checked: *confirm_different_dest.read(),
                                    onchange: move |e| confirm_different_dest.set(e.checked()),
                                }
                                span {
                                    "I confirm this destination identity pubkey. Export bindings are sticky on the issuer and require a signed Rebind Authorization to change later."
                                }
                            }
                        }
                        div { class: "space-y-1.5",
                            div { class: "flex items-center justify-between",
                                label { class: "text-xs font-medium text-muted-foreground", "Rebind Authorization JSON (only if moving an existing binding)" }
                                button {
                                    r#type: "button",
                                    class: "text-xs text-primary hover:underline",
                                    onclick: {
                                        let default_issuer = cfg.reputation_issuer.clone().unwrap_or_default();
                                        move |_| {
                                            let cur = *show_rebind_helper.read();
                                            if !cur && rebind_issuer.peek().trim().is_empty() && !default_issuer.is_empty() {
                                                rebind_issuer.set(default_issuer.clone());
                                            }
                                            show_rebind_helper.set(!cur);
                                        }
                                    },
                                    if *show_rebind_helper.read() { "Hide rebind signer" } else { "Sign rebind with current key" }
                                }
                            }
                            textarea {
                                class: "w-full px-3 py-2 bg-background border border-border rounded-lg text-xs font-mono min-h-[60px]",
                                placeholder: "Optional kind-38388 ReputationRebind event JSON...",
                                value: "{export_rebind}",
                                oninput: move |e| export_rebind.set(e.value()),
                                disabled: *exporting.read(),
                            }
                        }
                        if *show_rebind_helper.read() {
                            div { class: "p-3 rounded-lg border border-border bg-background space-y-2",
                                p { class: "text-xs font-medium", "Sign Rebind Authorization (as currently bound identity)" }
                                input {
                                    class: "w-full px-2.5 py-1.5 bg-muted/40 border border-border rounded text-xs font-mono",
                                    placeholder: "Issuer pubkey (hex or npub)",
                                    value: "{rebind_issuer}",
                                    oninput: move |e| rebind_issuer.set(e.value()),
                                }
                                input {
                                    class: "w-full px-2.5 py-1.5 bg-muted/40 border border-border rounded text-xs font-mono",
                                    placeholder: "New destination pubkey (hex or npub)",
                                    value: "{rebind_new_dest}",
                                    oninput: move |e| rebind_new_dest.set(e.value()),
                                }
                                button {
                                    r#type: "button",
                                    class: "px-3 py-1.5 bg-secondary text-secondary-foreground rounded text-xs font-medium",
                                    onclick: move |_| {
                                        match reputation_portability::sign_rebind_authorization(
                                            &rebind_issuer.read(),
                                            &rebind_new_dest.read(),
                                        ) {
                                            Ok(json) => {
                                                rebind_signed.set(Some(json));
                                                export_error.set(None);
                                            }
                                            Err(e) => export_error.set(Some(e)),
                                        }
                                    },
                                    "Sign Rebind Event"
                                }
                                if let Some(ref signed) = *rebind_signed.read() {
                                    div { class: "flex items-center justify-between gap-2 pt-1",
                                        span { class: "text-[11px] text-emerald-600 dark:text-emerald-400", "Rebind JSON signed" }
                                        CopyButton {
                                            value: signed.clone(),
                                            class: "px-2 py-1 border border-border rounded text-xs".to_string(),
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(ref err) = *export_error.read() {
                            p { class: "text-xs text-red-500", "{err}" }
                        }
                        button {
                            class: "w-full px-3 py-2 bg-primary text-primary-foreground rounded-lg text-xs font-semibold disabled:opacity-50",
                            disabled: *exporting.read() || (is_different_dest && !*confirm_different_dest.read()),
                            onclick: on_export,
                            if *exporting.read() { "Exporting attestation…" } else { "Export Reputation Attestation" }
                        }
                    }
                }

                // Import Section
                if import_supported {
                    div { class: "p-3 rounded-lg border border-border bg-muted/20 space-y-3",
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                "Import To Active Daemon"
                            }
                            span { class: "text-[11px] text-muted-foreground",
                                "{cfg.reputation_import_issuers.len()} trusted issuer(s)"
                            }
                        }
                        if !saved.is_empty() {
                            div { class: "space-y-1",
                                p { class: "text-[11px] text-muted-foreground", "Saved attestations on this device:" }
                                div { class: "flex flex-wrap gap-1.5",
                                    for att in saved.iter() {
                                        {
                                            let json_for_use = att.event_json.clone();
                                            let expired = att.is_expired(crate::platform::timestamp::now_secs());
                                            let label = format!(
                                                "{}★ ({} reviews) · {}{}",
                                                att.rating_text(),
                                                att.reviews,
                                                truncate_pubkey(&att.issuer_hex),
                                                if expired { " (expired)" } else { "" }
                                            );
                                            rsx! {
                                                button {
                                                    key: "{att.event_id}",
                                                    r#type: "button",
                                                    class: if expired {
                                                        "px-2 py-1 text-[11px] rounded border border-border/60 bg-background/50 text-muted-foreground hover:bg-accent transition"
                                                    } else {
                                                        "px-2 py-1 text-[11px] rounded border border-border bg-background hover:bg-accent transition"
                                                    },
                                                    onclick: move |_| {
                                                        import_json.set(json_for_use.clone());
                                                        import_error.set(None);
                                                    },
                                                    "{label}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        textarea {
                            class: "w-full px-3 py-2 bg-background border border-border rounded-lg text-xs font-mono min-h-[72px]",
                            placeholder: "Paste signed kind-38388 ReputationAttestation event JSON...",
                            value: "{import_json}",
                            oninput: move |e| {
                                import_json.set(e.value());
                                import_error.set(None);
                            },
                            disabled: *importing.read(),
                        }
                        if let Some(ref res) = preview {
                            match res {
                                Ok((att, is_expired)) => {
                                    let issuer_hex = att.issuer.to_hex();
                                    let trusted = cfg
                                        .reputation_import_issuers
                                        .iter()
                                        .any(|k| k.eq_ignore_ascii_case(&issuer_hex));
                                    let is_self_issued = cfg
                                        .reputation_issuer
                                        .as_deref()
                                        .is_some_and(|own| own.eq_ignore_ascii_case(&issuer_hex))
                                        || cfg.pubkey.eq_ignore_ascii_case(&issuer_hex);
                                    rsx! {
                                        div { class: "p-2.5 rounded border border-border bg-background text-xs space-y-1",
                                            div { class: "flex items-center justify-between gap-2 flex-wrap",
                                                span { class: "font-medium",
                                                    "Verified: {att.rating_text()}★ ({att.reviews} reviews)"
                                                }
                                                div { class: "flex items-center gap-1",
                                                    if *is_expired {
                                                        span { class: "px-1.5 py-0.5 text-[10px] rounded bg-amber-500/15 text-amber-700 dark:text-amber-300",
                                                            "Expired (Receipt Recovery)"
                                                        }
                                                    }
                                                    if is_self_issued {
                                                        span { class: "px-1.5 py-0.5 text-[10px] rounded bg-red-500/15 text-red-600 dark:text-red-400",
                                                            "Self-Issued (Blocked)"
                                                        }
                                                    } else {
                                                        span {
                                                            class: if trusted {
                                                                "px-1.5 py-0.5 text-[10px] rounded bg-emerald-500/15 text-emerald-700 dark:text-emerald-300"
                                                            } else {
                                                                "px-1.5 py-0.5 text-[10px] rounded bg-red-500/15 text-red-600 dark:text-red-400"
                                                            },
                                                            if trusted { "Trusted Issuer" } else { "Untrusted Issuer" }
                                                        }
                                                    }
                                                }
                                            }
                                            p { class: "text-[11px] text-muted-foreground font-mono truncate",
                                                "Issuer: {truncate_pubkey(&issuer_hex)}"
                                            }
                                        }
                                    }
                                }
                                Err(err) => rsx! {
                                    p { class: "text-xs text-red-500", "{err}" }
                                },
                            }
                        }
                        if let Some(ref err) = *import_error.read() {
                            p { class: "text-xs text-red-500", "{err}" }
                        }
                        button {
                            class: "w-full px-3 py-2 bg-blue-600 hover:bg-blue-700 text-white rounded-lg text-xs font-semibold disabled:opacity-50",
                            disabled: *importing.read() || !import_preview_valid,
                            onclick: on_import,
                            if *importing.read() { "Importing attestation…" } else { "Import Reputation" }
                        }
                        if let Some(ref tg_url) = lnp2pbot_url {
                            div { class: "pt-2 border-t border-border/60 flex items-center justify-between gap-2 flex-wrap",
                                div { class: "min-w-0",
                                    p { class: "text-xs font-medium", "Migrate from lnp2pBot (Telegram)" }
                                    p { class: "text-[11px] text-muted-foreground",
                                        "Request a signed attestation bound to your Mostro identity key, then paste it above."
                                    }
                                }
                                div { class: "flex items-center gap-1.5 shrink-0",
                                    CopyButton {
                                        value: tg_url.clone(),
                                        class: "px-2 py-1 border border-border rounded text-xs".to_string(),
                                    }
                                    a {
                                        href: "{tg_url}",
                                        target: "_blank",
                                        rel: "noopener noreferrer",
                                        class: "px-2.5 py-1 rounded bg-sky-600 hover:bg-sky-700 text-white text-xs font-medium",
                                        "Open @lnp2pBot"
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Saved Attestations Export Backup List
            if !saved.is_empty() {
                div { class: "pt-2 border-t border-border/60 space-y-2",
                    p { class: "text-xs font-semibold text-muted-foreground", "Saved Attestations" }
                    for att in saved.iter() {
                        {
                            let json_copy = att.event_json.clone();
                            let json_dl = att.event_json.clone();
                            let file_name = format!("mostro-reputation-{}.json", &att.event_id[..att.event_id.len().min(8)]);
                            rsx! {
                                div {
                                    key: "{att.event_id}",
                                    class: "p-2.5 rounded border border-border bg-muted/30 flex items-center justify-between gap-2 text-xs",
                                    div { class: "min-w-0",
                                        p { class: "font-medium truncate",
                                            "{att.rating_text()}★ · {att.reviews} reviews"
                                            if let Some(ref lbl) = att.source_daemon_label {
                                                " ({lbl})"
                                            }
                                        }
                                        p { class: "text-[11px] text-muted-foreground font-mono truncate",
                                            "Issuer {truncate_pubkey(&att.issuer_hex)}"
                                        }
                                    }
                                    div { class: "flex items-center gap-1.5 shrink-0",
                                        CopyButton {
                                            value: json_copy,
                                            class: "px-2 py-1 border border-border rounded text-xs".to_string(),
                                        }
                                        button {
                                            r#type: "button",
                                            class: "px-2 py-1 border border-border rounded text-xs hover:bg-accent transition",
                                            onclick: move |_| {
                                                let _ = crate::platform::download::save_file(
                                                    &file_name,
                                                    &json_dl,
                                                    "application/json",
                                                );
                                            },
                                            "Save"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
