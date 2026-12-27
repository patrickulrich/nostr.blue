//! `/wiki/:slug`: an author's wiki pages when the slug is an `npub`, or
//! **Direct-to-Best Topic Resolution** (`WikiSlugTopic`) when it is a topic slug.
//!
//! Clicking any wikilink (`[term][]` / `[[term]]`) lands here and immediately
//! renders the highest-ranked version (WoT → `?prefer` → self → kind 10101
//! preferred authors → deferrals → `+`/`-` votes → recency) paired with a
//! `"N versions · Switch author"` drawer in `WikiViewer`. If no exact article
//! exists but kind `30819` redirects exist, displays a Wikipedia-style redirect
//! / disambiguation card cleanly.
use crate::components::icons::{ArrowLeftIcon, ArrowRightLineIcon, BookOpenIcon, PenSquareIcon};
use crate::components::viewers::{WikiAuthorViewer, WikiViewer};
use crate::components::WikiPageSkeleton;
use crate::hooks::use_stale_guard;
use crate::stores::wiki_store::{self, RankedWikiVersion};
use crate::stores::{auth_store, nostr_client};
use crate::utils::nip54::{normalize_wiki_dtag, WikiRedirect};
use dioxus::prelude::*;
use nostr::nips::nip19::ToBech32;

#[component]
pub fn WikiSlug(slug: String, #[props(default)] prefer: Option<String>) -> Element {
    if slug.starts_with("npub1") {
        rsx! { WikiAuthorViewer { pubkey: slug } }
    } else {
        rsx! { WikiSlugTopic { topic: slug, prefer } }
    }
}

#[component]
fn WikiSlugTopic(topic: String, #[props(default)] prefer: Option<String>) -> Element {
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut ranked = use_signal(Vec::<RankedWikiVersion>::new);
    let mut redirects = use_signal(Vec::<WikiRedirect>::new);
    let guard = use_stale_guard();

    let topic_for_effect = topic.clone();
    let prefer_for_effect = prefer.clone();
    use_effect(use_reactive(
        (&topic_for_effect, &prefer_for_effect),
        move |(t, pref)| {
            if !*nostr_client::CLIENT_INITIALIZED.read() {
                return;
            }
            let token = guard.bump();
            loading.set(true);
            error.set(None);
            ranked.set(Vec::new());
            redirects.set(Vec::new());
            spawn(async move {
                let (pages_res, redir_res) = futures::future::join(
                    wiki_store::fetch_wiki_pages_by_topic(&t),
                    wiki_store::fetch_wiki_redirects_for_slug(&t),
                )
                .await;
                if guard.is_stale(token) {
                    return;
                }
                let redir_list = redir_res.unwrap_or_default();
                redirects.set(redir_list);
                match pages_res {
                    Ok(pages) => {
                        let sorted =
                            wiki_store::rank_wiki_topic_versions(pages, pref.as_deref()).await;
                        if !guard.is_stale(token) {
                            ranked.set(sorted);
                            loading.set(false);
                        }
                    }
                    Err(e) => {
                        if !guard.is_stale(token) {
                            error.set(Some(e));
                            loading.set(false);
                        }
                    }
                }
            });
        },
    ));

    let ranked_list = ranked.read().clone();
    let normalized = normalize_wiki_dtag(&topic);
    let redirect_targets: Vec<String> = {
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for r in redirects.read().iter() {
            let resolved = wiki_store::resolve_redirect_chain(&r.to);
            let norm_target = normalize_wiki_dtag(&resolved);
            if !norm_target.is_empty()
                && norm_target != normalized
                && seen.insert(norm_target.clone())
            {
                out.push(norm_target);
            }
        }
        out
    };
    let is_authenticated = auth_store::AUTH_STATE.read().is_authenticated;

    // Direct-to-Best: immediately render the highest-ranked version with the version switcher!
    if !*loading.read()
        && let Some(best) = ranked_list.first()
    {
        let best_npub = best
            .page
            .event
            .pubkey
            .to_bech32()
            .unwrap_or_else(|_| best.page.event.pubkey.to_hex());
        return rsx! {
            WikiViewer {
                npub: best_npub,
                identifier: best.page.article.identifier.clone(),
                prefetched: Some(best.page.clone()),
                topic_versions: Some(ranked_list),
            }
        };
    }

    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "h-[52px] px-3 sm:px-4 flex items-center gap-2",
                    Link {
                        to: crate::route_paths::wiki_home(),
                        aria_label: "Back to Wiki",
                        class: "p-2 -ml-1 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition shrink-0",
                        ArrowLeftIcon { class: "w-5 h-5".to_string() }
                    }
                    h1 { class: "nb-font-editorial text-base sm:text-lg font-bold tracking-tight text-foreground truncate flex-1",
                        "{topic}"
                    }
                }
            }

            div { class: "max-w-4xl mx-auto px-4 py-6",
                if !*nostr_client::CLIENT_INITIALIZED.read() || *loading.read() {
                    WikiPageSkeleton {}
                } else if let Some(ref e) = *error.read() {
                    div { class: "rounded-2xl p-5 bg-destructive/10 border border-destructive/30 text-sm text-destructive",
                        "Error loading topic \"{topic}\": {e}"
                    }
                } else if !redirect_targets.is_empty() {
                    div { class: "space-y-5",
                        div { class: "rounded-2xl bg-blue-500/8 border border-blue-500/25 p-5 space-y-3",
                            h2 { class: "nb-font-editorial text-xl font-bold text-foreground",
                                "Redirected from \"{topic}\""
                            }
                            p { class: "text-sm text-muted-foreground",
                                "No direct wiki page exists for this slug, but community redirects point to:"
                            }
                            div { class: "flex flex-wrap gap-2 pt-1",
                                for target in redirect_targets.iter() {
                                    Link {
                                        key: "{target}",
                                        to: crate::route_paths::wiki_slug(&(target.clone()), (prefer.clone()).as_deref()),
                                        class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition",
                                        span { "{target}" }
                                        ArrowRightLineIcon { class: "w-4 h-4".to_string() }
                                    }
                                }
                            }
                        }
                        if is_authenticated {
                            div { class: "text-center pt-2",
                                Link {
                                    to: crate::route_paths::wiki_new(
                                        None,
                                        None,
                                        Some(if normalized.is_empty() {
                                            topic.as_str()
                                        } else {
                                            normalized.as_str()
                                        }),
                                    ),
                                    class: "text-sm text-primary hover:underline",
                                    "Or create a dedicated \"{topic}\" page instead"
                                }
                            }
                        }
                    }
                } else {
                    div { class: "flex flex-col items-center justify-center py-16 text-center space-y-4",
                        div { class: "nb-orb-surface w-14 h-14 rounded-2xl flex items-center justify-center text-primary",
                            BookOpenIcon { class: "w-7 h-7".to_string() }
                        }
                        div { class: "space-y-1 max-w-md",
                            h2 { class: "text-lg font-semibold text-foreground",
                                "No Article Yet for \"{topic}\""
                            }
                            p { class: "text-sm text-muted-foreground",
                                "Be the first author to write a NIP-54 wiki entry on this topic."
                            }
                        }
                        if is_authenticated {
                            Link {
                                class: "inline-flex items-center gap-2 px-4 py-2 bg-primary text-primary-foreground rounded-full text-sm font-medium hover:bg-primary/90 transition",
                                to: crate::route_paths::wiki_new(
                                    None,
                                    None,
                                    Some(if normalized.is_empty() {
                                        topic.as_str()
                                    } else {
                                        normalized.as_str()
                                    }),
                                ),
                                PenSquareIcon { class: "w-4 h-4".to_string() }
                                "Create \"{topic}\""
                            }
                        }
                    }
                }
            }
        }
    }
}
