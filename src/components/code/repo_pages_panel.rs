//! NIP-5A Static Pages Panel (kind 35128 + Blossom).
//!
//! Displays publishing status, gateway/URL controls, real clipboard copying,
//! reactive slug validation, and manifest publishing/deletion for repo owners.

use crate::components::icons::{CheckCircleIcon, CopyIcon, GlobeIcon, TrashIcon};
use crate::components::ConfirmModal;
use crate::hooks::use_stale_guard;
use crate::services::pages;
use crate::stores::nostr_client::{CLIENT_INITIALIZED, HAS_SIGNER};
use crate::utils::nip34::Repository;
use crate::utils::nips::nip5a::{
    build_nsite_url, is_reserved_slug, slug_to_nsite_dtag, SiteManifest, DEFAULT_GATEWAY,
    KNOWN_GATEWAYS,
};
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};

#[component]
pub fn RepoPagesPanel(
    repo: Repository,
    naddr: String,
    is_owner: bool,
    #[props(default = false)] expanded_by_default: bool,
) -> Element {
    let toast = consume_toast();
    let mut manifest = use_signal(|| None::<SiteManifest>);
    let mut loading = use_signal(|| false);
    let mut publishing = use_signal(|| false);
    let mut deleting = use_signal(|| false);
    let mut show_delete_confirm = use_signal(|| false);
    let mut slug_input = use_signal(String::new);
    let mut slug_error = use_signal(|| None::<String>);
    let mut message = use_signal(|| None::<String>);
    let mut progress_text = use_signal(|| None::<String>);
    let mut gateway = use_signal(|| DEFAULT_GATEWAY.to_string());
    let fetch_guard = use_stale_guard();

    let repo_display = repo.display_name().to_string();
    let default_dtag = slug_to_nsite_dtag(&repo_display);
    let pubkey = repo.pubkey.clone();
    let effective_dtag = {
        let input = slug_input.read();
        if input.trim().is_empty() {
            default_dtag.clone()
        } else {
            slug_to_nsite_dtag(&input)
        }
    };
    let site_url = build_nsite_url(&gateway.read(), &pubkey, Some(&effective_dtag));

    let pk_for_effect = pubkey.clone();
    let dtag_for_effect = effective_dtag.clone();
    use_effect(use_reactive!(|(pk_for_effect, dtag_for_effect)| {
        if !*CLIENT_INITIALIZED.read() {
            return;
        }
        let stamp = fetch_guard.bump();
        let pk = pk_for_effect.clone();
        let dt = dtag_for_effect.clone();
        loading.set(true);
        spawn(async move {
            let res = pages::fetch_pages_manifest(&pk, Some(&dt)).await;
            if fetch_guard.is_stale(stamp) {
                return;
            }
            match res {
                Ok(m) => manifest.set(m),
                Err(_) => manifest.set(None),
            }
            loading.set(false);
        });
    }));

    let has_signer = *HAS_SIGNER.read();
    let can_publish = is_owner
        && has_signer
        && !*publishing.read()
        && !*deleting.read()
        && slug_error.read().is_none()
        && !effective_dtag.is_empty();

    let naddr_publish = naddr.clone();
    let dtag_publish = effective_dtag.clone();
    let title_publish = repo_display.clone();
    let source_url = repo.web.first().cloned().or_else(|| repo.clone.first().cloned());
    let pk_after_publish = pubkey.clone();
    let dtag_after_publish = effective_dtag.clone();

    let panel_body = rsx! {
        div { class: "px-4 pb-4 space-y-4 border-t border-border/70 pt-4",
            if let Some(msg) = message.read().as_ref() {
                div { class: "text-sm px-3 py-2 rounded-xl bg-accent/50 text-foreground",
                    "{msg}"
                }
            }

            if let Some(err) = slug_error.read().as_ref() {
                div { class: "text-sm px-3 py-2 rounded-xl bg-destructive/15 text-destructive",
                    "{err}"
                }
            }

            if *loading.read() {
                div { class: "h-5 w-48 rounded bg-muted animate-pulse" }
            } else if let Some(m) = manifest.read().as_ref() {
                div { class: "flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 text-emerald-600 dark:text-emerald-400",
                        CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { class: "text-sm text-foreground",
                            "Published: {m.path_count()} files"
                        }
                    }
                    if is_owner && has_signer {
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1 px-2.5 py-1 text-xs rounded-lg text-destructive hover:bg-destructive/10 transition cursor-pointer disabled:opacity-50",
                            disabled: *deleting.read() || *publishing.read(),
                            onclick: move |_| show_delete_confirm.set(true),
                            TrashIcon { class: "w-3.5 h-3.5".to_string() }
                            "Unpublish"
                        }
                    }
                }
            } else {
                div { class: "text-sm text-muted-foreground",
                    "No static site manifest published yet for this identifier."
                }
            }

            if is_owner {
                div { class: "space-y-1",
                    label { class: "text-xs font-medium text-muted-foreground uppercase tracking-wide",
                        "Site Name"
                    }
                    input {
                        class: "w-full bg-background border border-border rounded-xl px-3 py-2 text-sm text-foreground placeholder:text-muted-foreground focus:outline-none focus:ring-2 focus:ring-primary/50",
                        placeholder: "{default_dtag}",
                        value: "{slug_input}",
                        oninput: move |e| {
                            let val = e.value();
                            slug_input.set(val.clone());
                            let candidate = if val.trim().is_empty() {
                                default_dtag.clone()
                            } else {
                                slug_to_nsite_dtag(&val)
                            };
                            if is_reserved_slug(&candidate) {
                                slug_error.set(Some(format!("'{}' is a reserved site identifier", candidate)));
                            } else {
                                slug_error.set(None);
                            }
                        },
                    }
                    p { class: "text-xs text-muted-foreground font-mono",
                        "NIP-5A d-tag: {effective_dtag}"
                    }
                }
            }

            div { class: "space-y-1",
                label { class: "text-xs font-medium text-muted-foreground uppercase tracking-wide",
                    "Gateway"
                }
                select {
                    class: "w-full bg-background border border-border rounded-xl px-3 py-2 text-sm text-foreground focus:outline-none focus:ring-2 focus:ring-primary/50",
                    value: "{gateway}",
                    onchange: move |e| gateway.set(e.value()),
                    for gw in KNOWN_GATEWAYS {
                        option { key: "{gw}", value: "{gw}", "{gw}" }
                    }
                }
            }

            div { class: "space-y-1",
                label { class: "text-xs font-medium text-muted-foreground uppercase tracking-wide",
                    "Live URL"
                }
                div { class: "flex items-center gap-2 p-2 rounded-xl bg-muted/50 border border-border/60",
                    if let Some(href) = crate::utils::validation::safe_external_href(&site_url) {
                        a {
                            href: "{href}",
                            target: "_blank",
                            rel: "noopener noreferrer",
                            class: "text-sm text-primary hover:underline truncate flex-1 font-mono",
                            "{site_url}"
                        }
                    } else {
                        span { class: "text-sm text-muted-foreground truncate flex-1 font-mono", "{site_url}" }
                    }
                    button {
                        r#type: "button",
                        aria_label: "Copy site URL",
                        title: "Copy URL",
                        class: "p-1.5 hover:bg-accent rounded-lg transition text-muted-foreground hover:text-foreground cursor-pointer shrink-0",
                        onclick: {
                            let url = site_url.clone();
                            move |_| {
                                let url = url.clone();
                                spawn(async move {
                                    match crate::platform::clipboard::copy_to_clipboard(&url).await {
                                        Ok(_) => {
                                            toast.success("Copied Pages URL".to_string(), ToastOptions::new());
                                        }
                                        Err(e) => {
                                            toast.error(format!("Copy failed: {}", e), ToastOptions::new());
                                        }
                                    }
                                });
                            }
                        },
                        CopyIcon { class: "w-4 h-4".to_string() }
                    }
                }
            }

            if let Some(prog) = progress_text.read().as_ref() {
                p { class: "text-xs text-muted-foreground font-mono", "{prog}" }
            }

            if is_owner && has_signer {
                div { class: "pt-1",
                    button {
                        r#type: "button",
                        class: if !can_publish {
                            "w-full px-4 py-2.5 rounded-full text-sm font-medium bg-muted text-muted-foreground cursor-not-allowed"
                        } else {
                            "w-full px-4 py-2.5 rounded-full text-sm font-medium bg-gradient-to-r from-blue-500 to-blue-600 text-white shadow-sm hover:opacity-95 transition cursor-pointer"
                        },
                        disabled: !can_publish,
                        onclick: move |_| {
                            let naddr = naddr_publish.clone();
                            let dtag = dtag_publish.clone();
                            let title = title_publish.clone();
                            let source = source_url.clone();
                            let pk_refresh = pk_after_publish.clone();
                            let dtag_refresh = dtag_after_publish.clone();
                            let stamp = fetch_guard.bump();
                            spawn(async move {
                                publishing.set(true);
                                message.set(None);
                                progress_text.set(Some("Preparing static assets...".to_string()));
                                match pages::publish_pages_manifest(
                                    &naddr,
                                    &dtag,
                                    Some(title),
                                    None,
                                    source,
                                    None,
                                    Some(Box::new(move |p| {
                                        let mut pt = progress_text;
                                        pt.set(Some(format!(
                                            "{} ({}/{})",
                                            p.current_file, p.uploaded, p.total
                                        )));
                                    })),
                                )
                                .await
                                {
                                    Ok(result) => {
                                        message.set(Some(format!(
                                            "Published {} static files to Blossom & Nostr.",
                                            result.path_count
                                        )));
                                        if let Ok(Some(m)) =
                                            pages::fetch_pages_manifest(&pk_refresh, Some(&dtag_refresh))
                                                .await
                                            && !fetch_guard.is_stale(stamp)
                                        {
                                            manifest.set(Some(m));
                                        }
                                    }
                                    Err(e) => {
                                        message.set(Some(format!("Publish error: {}", e)));
                                    }
                                }
                                progress_text.set(None);
                                publishing.set(false);
                            });
                        },
                        if *publishing.read() {
                            "Publishing..."
                        } else {
                            "Push Static Site Manifest"
                        }
                    }
                }
            }
        }
    };

    let delete_confirm_dtag = effective_dtag.clone();
    rsx! {
        div { class: "bg-card border border-border/60 rounded-2xl shadow-xs overflow-hidden",
            if expanded_by_default {
                div { class: "px-4 py-3.5 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2",
                        GlobeIcon { class: "w-4 h-4 text-blue-500".to_string() }
                        span { class: "text-foreground font-semibold text-sm", "Static Pages (NIP-5A)" }
                    }
                    if manifest.read().is_some() {
                        span { class: "text-xs font-medium bg-emerald-500/15 text-emerald-700 dark:text-emerald-400 px-2.5 py-0.5 rounded-full",
                            "Published"
                        }
                    }
                }
                {panel_body}
            } else {
                details { class: "group",
                    summary { class: "px-4 py-3.5 cursor-pointer select-none hover:bg-accent/50 transition flex items-center justify-between gap-2 list-none",
                        div { class: "flex items-center gap-2",
                            GlobeIcon { class: "w-4 h-4 text-blue-500".to_string() }
                            span { class: "text-foreground font-semibold text-sm", "Static Pages (NIP-5A)" }
                        }
                        if manifest.read().is_some() {
                            span { class: "text-xs font-medium bg-emerald-500/15 text-emerald-700 dark:text-emerald-400 px-2.5 py-0.5 rounded-full",
                                "Published"
                            }
                        }
                    }
                    {panel_body}
                }
            }
        }

        if *show_delete_confirm.read() {
            ConfirmModal {
                title: "Unpublish Static Site?".to_string(),
                message: format!(
                    "This publishes a NIP-09 deletion request for the '{}' static pages manifest.",
                    delete_confirm_dtag
                ),
                confirm_text: Some("Unpublish".to_string()),
                cancel_text: Some("Cancel".to_string()),
                destructive: true,
                on_cancel: move |_| show_delete_confirm.set(false),
                on_confirm: move |_| {
                    show_delete_confirm.set(false);
                    if let Some(m) = manifest.read().clone() {
                        spawn(async move {
                            deleting.set(true);
                            match pages::delete_pages_manifest(&m).await {
                                Ok(_) => {
                                    manifest.set(None);
                                    message.set(Some("Deletion request published.".to_string()));
                                }
                                Err(e) => {
                                    message.set(Some(format!("Delete error: {}", e)));
                                }
                            }
                            deleting.set(false);
                        });
                    }
                },
            }
        }
    }
}
