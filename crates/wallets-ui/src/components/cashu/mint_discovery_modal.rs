use crate::components::icons::{CheckCircleIcon, CompassIcon, XIcon};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
use crate::stores::cashu;
use crate::stores::cashu::DiscoveredMint;
use crate::utils::format::format_npub_short;
use dioxus::prelude::*;
#[component]
pub fn CashuMintDiscoveryModal(
    on_close: EventHandler<()>,
    on_mint_selected: EventHandler<String>,
) -> Element {
    let open = use_signal(|| true);
    let mut is_loading = use_signal(|| true);
    let mut discovered_mints = use_signal(Vec::<DiscoveredMint>::new);
    let mut error_message = use_signal(|| Option::<String>::None);
    let mut selected_mint = use_signal(|| Option::<String>::None);
    let mut is_adding = use_signal(|| false);
    use_effect(move || {
        spawn(async move {
            match cashu::discover_mints().await {
                Ok(mints) => {
                    discovered_mints.set(mints);
                    is_loading.set(false);
                }
                Err(e) => {
                    error_message.set(Some(format!("Failed to discover mints: {}", e)));
                    is_loading.set(false);
                }
            }
        });
    });
    let mut on_add_mint = move |url: String| {
        is_adding.set(true);
        error_message.set(None);
        spawn(async move {
            match cashu::add_mint(&url).await {
                Ok(_) => {
                    is_adding.set(false);
                    on_mint_selected.call(url);
                    on_close.call(());
                }
                Err(e) => {
                    error_message.set(Some(format!("Failed to add mint: {}", e)));
                    is_adding.set(false);
                }
            }
        });
    };
    let existing_mints = use_memo(cashu::get_mints);
    let mints_with_display = use_memo(move || {
        discovered_mints
            .read()
            .iter()
            .map(|mint| {
                let display_name = mint.name.clone().unwrap_or_else(|| {
                    url::Url::parse(&mint.url)
                        .ok()
                        .and_then(|u| u.host_str().map(|h| h.to_string()))
                        .unwrap_or_else(|| mint.url.clone())
                });
                (mint.clone(), display_name)
            })
            .collect::<Vec<_>>()
    });
    rsx! {
        Modal {
            open: open,
            size: ModalSize::Lg,
            class: "max-h-[80vh] flex flex-col".to_string(),
            on_close: move |_| {
                if !*is_loading.read() && !*is_adding.read() {
                on_close.call(());
                }
            },
            div { class: "px-6 py-4 border-b border-border flex items-center justify-between shrink-0",
                DialogTitle { class: "text-lg font-bold flex items-center gap-2",
                    CompassIcon { class: "w-5 h-5 text-violet-500".to_string() }
                    "Discover Mints"
                }
                if !*is_loading.read() && !*is_adding.read() {
                    button {
                        r#type: "button",
                        aria_label: "Close",
                        class: "p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                        onclick: move |_| on_close.call(()),
                        XIcon { class: "w-5 h-5".to_string() }
                    }
                }
            }
            div { class: "p-6 overflow-y-auto scrollbar-styled flex-1",
                if let Some(msg) = error_message.read().as_ref() {
                    div { class: "bg-destructive/10 border border-destructive/30 rounded-xl p-4 mb-4",
                        p { class: "text-sm text-destructive", "{msg}" }
                    }
                }
                if *is_loading.read() {
                    div { class: "space-y-3 animate-pulse",
                        for idx in 0..4 {
                            div { key: "dm-sk-{idx}", class: "h-24 rounded-xl bg-muted/60 border border-border/50" }
                        }
                        p { class: "text-center text-xs text-muted-foreground pt-2", "Discovering mints via NIP-87…" }
                    }
                } else if discovered_mints.read().is_empty() {
                    div { class: "text-center py-12",
                        div { class: "w-12 h-12 rounded-full nb-orb-surface text-violet-500 flex items-center justify-center mx-auto mb-3",
                            CompassIcon { class: "w-5 h-5".to_string() }
                        }
                        h4 { class: "text-base font-semibold mb-1", "No mints discovered" }
                        p { class: "text-muted-foreground text-sm",
                            "No Cashu mint announcements found on the network. Try adding a mint manually."
                        }
                    }
                } else {
                    div { class: "space-y-3",
                        p { class: "text-sm text-muted-foreground mb-4",
                            "Mints discovered via NIP-87. Prioritized by people you follow, then recommendations."
                        }
                        for (mint , display_name) in mints_with_display.read().iter() {
                            {
                                let url = mint.url.clone();
                                let normalized_url = cashu::normalize_mint_url(&url);
                                let is_already_added = existing_mints
                                    .read()
                                    .iter()
                                    .any(|m| cashu::mint_matches(m, &normalized_url));
                                let is_selected = selected_mint.read().as_ref() == Some(&url);
                                let is_mainnet = mint.network.as_ref().map(|n| n == "mainnet").unwrap_or(true);
                                rsx! {
                                    div {
                                        key: "{url}",
                                        class: if is_selected { "bg-accent border-2 border-blue-500 rounded-lg p-4 cursor-pointer transition" } else if is_already_added { "bg-accent/30 border border-border rounded-lg p-4 opacity-60" } else { "bg-accent/50 border border-border rounded-lg p-4 cursor-pointer hover:border-blue-400 transition" },
                                        onclick: {
                                            let url = url.clone();
                                            move |_| {
                                                if !is_already_added {
                                                    selected_mint.set(Some(url.clone()));
                                                }
                                            }
                                        },
                                        div { class: "flex items-start justify-between gap-2",
                                            div { class: "flex-1 min-w-0",
                                                h4 { class: "font-semibold truncate", "{display_name}" }
                                                p { class: "text-xs text-muted-foreground truncate", "{mint.url}" }
                                            }
                                            div { class: "flex items-center gap-2 shrink-0",
                                                if !is_mainnet {
                                                    span { class: "px-2 py-0.5 text-xs bg-yellow-500/20 text-yellow-600 dark:text-yellow-400 rounded",
                                                        {mint.network.clone().unwrap_or_default()}
                                                    }
                                                }
                                                if is_already_added {
                                                    span { class: "px-2 py-0.5 text-xs bg-green-500/20 text-green-600 dark:text-green-400 rounded",
                                                        "Added"
                                                    }
                                                }
                                            }
                                        }
                                        if let Some(desc) = &mint.description {
                                            p { class: "text-sm text-muted-foreground mt-2 line-clamp-2", "{desc}" }
                                        }
                                        div { class: "flex items-center justify-between mt-3 pt-2 border-t border-border/50",
                                            div { class: "flex flex-wrap items-center gap-2 text-sm",
                                                if mint.followed_recommender_count > 0 {
                                                    span { class: "px-2 py-0.5 rounded-full bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 text-xs font-semibold",
                                                        "{mint.followed_recommender_count} followed"
                                                    }
                                                }
                                                if mint.recommendation_count > 0 {
                                                    {
                                                        let count = mint.recommendation_count;
                                                        let suffix = if count == 1 { "" } else { "s" };
                                                        rsx! {
                                                            CheckCircleIcon { class: "w-3.5 h-3.5 text-emerald-500 shrink-0".to_string() }
                                                            span { class: "text-muted-foreground", "{count} recommendation{suffix}" }
                                                        }
                                                    }
                                                } else {
                                                    span { class: "text-muted-foreground text-xs", "No recommendations yet" }
                                                }
                                            }
                                            if let Some(nuts) = &mint.nuts {
                                                span { class: "text-xs text-muted-foreground", "NUTs: {nuts}" }
                                            }
                                        }
                                        div { class: "flex flex-wrap gap-x-3 gap-y-1 mt-2 text-xs text-muted-foreground",
                                            span { title: "{mint.author_pubkey}", "Announced by: {format_npub_short(&mint.author_pubkey)}" }
                                            if let Some(mint_pk) = &mint.mint_pubkey {
                                                span { title: "{mint_pk}", "Mint key: {format_npub_short(mint_pk)}" }
                                            }
                                        }
                                        if !mint.recommendations.is_empty() {
                                            {
                                                let recs_with_content: Vec<_> = mint
                                                    .recommendations
                                                    .iter()
                                                    .filter(|r| !r.content.trim().is_empty())
                                                    .collect();
                                                if !recs_with_content.is_empty() {
                                                    rsx! {
                                                        div { class: "mt-3 pt-2 border-t border-border/30",
                                                            p { class: "text-xs font-semibold text-muted-foreground mb-2", "Reviews:" }
                                                            div { class: "space-y-2",
                                                                for rec in recs_with_content.iter().take(3) {
                                                                    div { class: "bg-background/50 rounded p-2",
                                                                        p { class: "text-xs text-foreground line-clamp-2", "\"{rec.content}\"" }
                                                                        p {
                                                                            class: "text-xs text-muted-foreground mt-1",
                                                                            title: "{rec.recommender}",
                                                                            "— {format_npub_short(&rec.recommender)}"
                                                                        }
                                                                    }
                                                                }
                                                                if recs_with_content.len() > 3 {
                                                                    p { class: "text-xs text-muted-foreground", "+{recs_with_content.len() - 3} more reviews" }
                                                                }
                                                            }
                                                        }
                                                    }
                                                } else {
                                                    rsx! {}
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
            div { class: "px-6 py-4 border-t border-border flex gap-3 shrink-0",
                button {
                    class: "flex-1 px-4 py-3 bg-accent hover:bg-accent/80 rounded-lg transition",
                    disabled: *is_adding.read(),
                    onclick: move |_| on_close.call(()),
                    "Cancel"
                }
                if let Some(url) = selected_mint.read().clone() {
                    button {
                        class: if *is_adding.read() { "flex-1 px-4 py-3 bg-blue-500 text-white font-semibold rounded-lg transition opacity-50 cursor-not-allowed" } else { "flex-1 px-4 py-3 bg-blue-500 hover:bg-blue-600 text-white font-semibold rounded-lg transition" },
                        disabled: *is_adding.read(),
                        onclick: move |_| on_add_mint(url.clone()),
                        if *is_adding.read() {
                            "Adding..."
                        } else {
                            "Add Mint"
                        }
                    }
                }
            }
        }
    }
}
