//! NKBIP-02 "Related via Embeddings" Collapsible Panel (`kind 1987`).
//!
//! Runs non-blocking background similarity matching against cached/fetched `kind 1987`
//! embeddings sharing the exact same `(model, dimensions)` space. Stays completely hidden
//! when zero embeddings exist for the active event so un-embedded documents remain clean.
use crate::components::icons::{BookOpenIcon, ChevronDownIcon, SparklesIcon};
use crate::hooks::use_stale_guard;
use crate::routes::Route;
use crate::stores::embedding_store::{self, RelatedEmbeddingHit};
use crate::stores::nostr_client;
use crate::utils::route_for_kind::content_label_for_kind;
use dioxus::prelude::*;

#[component]
pub fn RelatedEmbeddingsPanel(
    source_event_id: String,
    #[props(default = 5)] limit: usize,
) -> Element {
    let mut hits = use_signal(Vec::<RelatedEmbeddingHit>::new);
    let mut expanded = use_signal(|| false);
    let guard = use_stale_guard();

    let client_init = *nostr_client::CLIENT_INITIALIZED.read();
    use_effect(use_reactive(
        (&source_event_id, &client_init),
        move |(ev_id, init)| {
            if !init || ev_id.is_empty() {
                return;
            }
            let token = guard.bump();
            hits.set(Vec::new());
            spawn(async move {
                if let Ok(found) =
                    embedding_store::fetch_related_events_for_source(&ev_id, limit).await
                    && !guard.is_stale(token)
                {
                    hits.set(found);
                }
            });
        },
    ));

    let items = hits.read().clone();
    if items.is_empty() {
        return rsx! {};
    }

    let is_open = *expanded.read();
    let model_name = items[0].model.clone();
    let dims = items[0].dimensions;

    rsx! {
        div { class: "mt-6 rounded-2xl border border-border/60 bg-card/70 overflow-hidden",
            button {
                r#type: "button",
                class: "w-full px-4 py-3 flex items-center justify-between gap-2 text-left hover:bg-accent/40 transition cursor-pointer",
                onclick: move |_| expanded.set(!is_open),
                div { class: "flex items-center gap-2 min-w-0 flex-wrap",
                    SparklesIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                    span { class: "text-sm font-semibold text-foreground",
                        "Related via Embeddings"
                    }
                    span { class: "px-2 py-0.5 rounded-full text-[11px] font-medium bg-primary/10 text-primary",
                        "{items.len()}"
                    }
                    span { class: "px-2 py-0.5 rounded-full text-[11px] font-mono bg-muted text-muted-foreground truncate max-w-[200px]",
                        "{model_name} · {dims}d"
                    }
                }
                ChevronDownIcon {
                    class: if is_open {
                        "w-4 h-4 text-muted-foreground transition-transform shrink-0".to_string()
                    } else {
                        "w-4 h-4 text-muted-foreground transition-transform -rotate-90 shrink-0".to_string()
                    },
                }
            }
            if is_open {
                div { class: "border-t border-border/60 divide-y divide-border/50",
                    for hit in items.iter() {
                        {
                            let pct = (hit.score * 100.0).round() as u32;
                            let kind_label = content_label_for_kind(hit.kind);
                            rsx! {
                                Link {
                                    key: "{hit.source_event_id}",
                                    to: Route::AddressViewer { address: hit.address.clone() },
                                    class: "flex items-center justify-between gap-3 px-4 py-2.5 hover:bg-accent/50 transition",
                                    div { class: "flex items-center gap-2.5 min-w-0",
                                        BookOpenIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                                        span { class: "text-sm font-medium text-foreground truncate",
                                            "{hit.title}"
                                        }
                                    }
                                    div { class: "flex items-center gap-2 shrink-0 text-xs",
                                        span { class: "px-2 py-0.5 rounded-full bg-muted text-muted-foreground",
                                            "{kind_label}"
                                        }
                                        span { class: "font-mono text-primary font-semibold",
                                            "{pct}%"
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
