//! DVM Feed Selector Modal Component
//!
//! Modal for selecting a `kind 5300` Content Discovery DVM provider in `/explore`,
//! with search, live status dots, favorite pinning, and quick link to `/dvm`.

use crate::components::icons::{
    CheckIcon, CompassIcon, CpuIcon, ExternalLinkIcon, SearchIcon, StarFilledIcon, StarIcon, XIcon,
};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
use crate::routes::Route;
use crate::stores::dvm_store::{
    self, DvmLiveness, DVM_PROVIDERS, DVM_PROVIDERS_LOADING, FAVORITE_DVMS,
    KIND_CONTENT_DISCOVERY, SELECTED_DVM_PROVIDER,
};
use crate::utils::is_valid_http_url;
use dioxus::prelude::*;
use nostr::key::PublicKey;

#[component]
pub fn DvmSelectorModal(
    on_close: EventHandler<()>,
    on_select: EventHandler<Option<PublicKey>>,
) -> Element {
    let open = use_signal(|| true);
    let mut query = use_signal(String::new);
    let q_lower = query.read().trim().to_lowercase();
    let favorites = FAVORITE_DVMS.read().clone();
    let providers: Vec<_> = DVM_PROVIDERS
        .read()
        .iter()
        .filter(|p| p.supports_kind(KIND_CONTENT_DISCOVERY))
        .filter(|p| {
            q_lower.is_empty()
                || p.name.to_lowercase().contains(&q_lower)
                || p.about
                    .as_deref()
                    .is_some_and(|a| a.to_lowercase().contains(&q_lower))
        })
        .cloned()
        .collect();
    let loading = *DVM_PROVIDERS_LOADING.read();
    let selected = *SELECTED_DVM_PROVIDER.read();

    rsx! {
        Modal {
            open: open,
            size: ModalSize::Md,
            class: "max-h-[82vh] overflow-hidden flex flex-col".to_string(),
            on_close: Some(EventHandler::new(move |_| {
                on_close.call(());
            })),
            div { class: "px-4 py-3 border-b border-border/70 flex items-center justify-between gap-2",
                div { class: "flex items-center gap-2",
                    CompassIcon { class: "w-4 h-4 text-blue-500".to_string() }
                    DialogTitle { class: "text-base font-semibold", "Select Feed Algorithm" }
                }
                button {
                    r#type: "button",
                    class: "p-1.5 hover:bg-accent rounded-lg text-muted-foreground hover:text-foreground transition cursor-pointer",
                    onclick: move |_| on_close.call(()),
                    "aria-label": "Close dialog",
                    XIcon { class: "w-4 h-4".to_string() }
                }
            }

            div { class: "px-4 py-2.5 border-b border-border/60 bg-muted/20",
                div { class: "relative",
                    SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                    input {
                        r#type: "text",
                        placeholder: "Filter content discovery DVMs...",
                        class: "w-full pl-9 pr-3 py-1.5 rounded-xl bg-background border border-border text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                        value: "{query}",
                        oninput: move |evt| query.set(evt.value()),
                    }
                }
            }

            div { class: "overflow-y-auto scrollbar-styled max-h-[54vh] divide-y divide-border/50",
                button {
                    r#type: "button",
                    class: "w-full px-4 py-3 text-left hover:bg-accent/60 transition flex items-center justify-between gap-3 cursor-pointer",
                    onclick: move |_| on_select.call(None),
                    div { class: "flex items-center gap-3 min-w-0",
                        div { class: "w-9 h-9 rounded-xl bg-blue-500/10 text-blue-500 flex items-center justify-center shrink-0",
                            CompassIcon { class: "w-4 h-4".to_string() }
                        }
                        div { class: "min-w-0",
                            div { class: "text-sm font-semibold text-foreground", "Default Feed DVM" }
                            div { class: "text-xs text-muted-foreground truncate", "Trending global content discovery" }
                        }
                    }
                    if selected.is_none() {
                        CheckIcon { class: "w-4 h-4 text-emerald-500 shrink-0".to_string() }
                    }
                }

                if loading && providers.is_empty() {
                    div { class: "px-4 py-8 text-center text-muted-foreground",
                        div { class: "flex items-center justify-center gap-2 text-xs",
                            span { class: "inline-block w-4 h-4 border-2 border-blue-500 border-t-transparent rounded-full animate-spin" }
                            "Discovering NIP-90 feed DVMs..."
                        }
                    }
                } else if providers.is_empty() {
                    div { class: "px-4 py-8 text-center text-muted-foreground text-xs",
                        "No matching content discovery DVMs found."
                    }
                } else {
                    for provider in providers {
                        {
                            let is_selected = selected == Some(provider.pubkey);
                            let is_fav = favorites.iter().any(|k| k == &provider.key);
                            let provider_pubkey = provider.pubkey;
                            let provider_for_fav = provider.clone();
                            let liveness_dot = match provider.liveness {
                                DvmLiveness::Online => "bg-emerald-500",
                                DvmLiveness::Recent => "bg-sky-500",
                                DvmLiveness::Unknown => "bg-muted-foreground/30",
                            };
                            rsx! {
                                div {
                                    key: "{provider.key}",
                                    class: "w-full px-4 py-2.5 hover:bg-accent/60 transition flex items-center gap-3",
                                    button {
                                        r#type: "button",
                                        class: "flex-1 min-w-0 flex items-center gap-3 text-left cursor-pointer",
                                        onclick: move |_| on_select.call(Some(provider_pubkey)),
                                        div { class: "relative w-9 h-9 rounded-xl bg-muted border border-border/60 flex items-center justify-center overflow-hidden shrink-0",
                                            if let Some(picture) = provider.picture.as_deref().filter(|u| is_valid_http_url(u)) {
                                                img {
                                                    src: "{picture}",
                                                    class: "w-full h-full object-cover",
                                                    alt: "{provider.name}",
                                                }
                                            } else {
                                                CpuIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                            }
                                            span {
                                                title: "{provider.liveness.label()}",
                                                class: "absolute bottom-0.5 right-0.5 w-2 h-2 rounded-full ring-2 ring-background {liveness_dot}",
                                            }
                                        }
                                        div { class: "flex-1 min-w-0",
                                            div { class: "flex items-center gap-1.5",
                                                span { class: "text-sm font-medium truncate text-foreground", "{provider.name}" }
                                                if provider.personalized {
                                                    span { class: "px-1.5 py-0.5 rounded-md bg-blue-500/10 text-blue-500 text-[10px] font-medium shrink-0",
                                                        "Personalized"
                                                    }
                                                }
                                            }
                                            if let Some(about) = &provider.about {
                                                div { class: "text-xs text-muted-foreground line-clamp-1", "{about}" }
                                            }
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        aria_label: if is_fav { "Remove from favorites" } else { "Pin to favorite feeds" },
                                        class: "p-1.5 rounded-lg hover:bg-accent text-muted-foreground hover:text-amber-500 transition cursor-pointer shrink-0",
                                        onclick: move |_| dvm_store::toggle_favorite_dvm(&provider_for_fav),
                                        if is_fav {
                                            StarFilledIcon { class: "w-4 h-4 text-amber-500".to_string() }
                                        } else {
                                            StarIcon { class: "w-4 h-4".to_string() }
                                        }
                                    }
                                    if is_selected {
                                        CheckIcon { class: "w-4 h-4 text-emerald-500 shrink-0".to_string() }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            div { class: "px-4 py-3 border-t border-border/70 bg-muted/30 flex items-center justify-between gap-2",
                span { class: "text-xs text-muted-foreground", "Explore more NIP-90 services" }
                Link {
                    to: Route::DVM {},
                    onclick: move |_| on_close.call(()),
                    class: "inline-flex items-center gap-1 text-xs font-semibold text-blue-500 hover:text-blue-600 transition",
                    "Browse DVM Hub"
                    ExternalLinkIcon { class: "w-3.5 h-3.5".to_string() }
                }
            }
        }
    }
}
