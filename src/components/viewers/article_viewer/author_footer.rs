//! Author Bio Card + "More from [Author]" essays footer for `ArticleViewer`.

use crate::components::icons::ZapIcon;
use crate::components::{ArticleCard, ArticleCardVariant, Nip05Badge, UserAvatar};
use crate::hooks::{use_author_metadata, use_follow_action, use_stale_guard};
use crate::routes::Route;
use crate::stores::social::wot_store;
use crate::stores::{auth_store, nostr_client, profiles};
use crate::utils::article_meta::get_identifier;
use crate::utils::format::format_npub_short;
use crate::utils::{is_valid_http_url, truncate_pubkey};
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event as NostrEvent, PublicKey};

#[component]
pub fn ArticleAuthorFooter(
    author_pubkey: String,
    current_identifier: Option<String>,
    on_open_zap: EventHandler<()>,
) -> Element {
    let meta = use_author_metadata(author_pubkey.clone());
    let follow = use_follow_action(author_pubkey.clone());
    let mut more_articles = use_signal(Vec::<NostrEvent>::new);
    let more_guard = use_stale_guard();

    let is_self = auth_store::get_pubkey()
        .as_deref()
        .is_some_and(|pk| pk.eq_ignore_ascii_case(&author_pubkey));

    use_effect(use_reactive(
        (&author_pubkey, &current_identifier),
        move |(pk_hex, cur_id)| {
            let Ok(pk) = PublicKey::from_hex(&pk_hex) else {
                more_articles.set(Vec::new());
                return;
            };
            let stamp = more_guard.bump();
            spawn(async move {
                if let Ok(list) = nostr_client::fetch_articles_by_author(pk, 12).await
                    && !more_guard.is_stale(stamp)
                {
                    let filtered: Vec<NostrEvent> = list
                        .into_iter()
                        .filter(|e| get_identifier(e) != cur_id)
                        .take(3)
                        .collect();
                    more_articles.set(filtered);
                }
            });
        },
    ));

    let display_name = meta
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&author_pubkey));
    let picture = meta
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone())
        .filter(|u| !u.trim().is_empty() && is_valid_http_url(u));
    let about = meta
        .read()
        .as_ref()
        .and_then(|m| m.about.clone())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let nip05 = meta
        .read()
        .as_ref()
        .and_then(|m| m.nip05.clone())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let profile_route = Route::AddressViewer {
        address: crate::utils::nips::nip19_urls::profile_route_id(&author_pubkey),
    };
    let more_list = more_articles.read().clone();
    let _wot_ver = *wot_store::WOT_VERSION.read();
    let (mutual_sample, mutual_total) = if !is_self && wot_store::is_wot_active() {
        wot_store::mutual_followers_of(&author_pubkey, 3)
    } else {
        (Vec::new(), 0)
    };
    let mutual_text = if mutual_total > 0 {
        let names: Vec<String> = mutual_sample
            .iter()
            .take(2)
            .map(|pk| {
                profiles::get_profile_tracked(pk)
                    .and_then(|m| profiles::display_name_or_name(&m))
                    .unwrap_or_else(|| format_npub_short(pk))
            })
            .collect();
        let remaining = mutual_total.saturating_sub(names.len());
        match (names.as_slice(), remaining) {
            ([a], 0) => Some(format!("Followed by {a} you follow")),
            ([a, b], 0) => Some(format!("Followed by {a} and {b} you follow")),
            ([a, b], 1) => Some(format!("Followed by {a}, {b}, and 1 other you follow")),
            ([a, b], n) => Some(format!("Followed by {a}, {b}, and {n} others you follow")),
            ([a], n) => Some(format!("Followed by {a} and {n} others you follow")),
            _ => Some(format!("Followed by {mutual_total} people you follow")),
        }
    } else {
        None
    };

    rsx! {
        section { class: "mt-10 pt-8 border-t border-border space-y-8",
            // Author Bio Card
            div { class: "p-5 sm:p-6 rounded-2xl bg-card/70 border border-border space-y-4",
                div { class: "flex items-start justify-between gap-4 flex-wrap",
                    Link {
                        to: profile_route.clone(),
                        class: "flex items-center gap-3.5 min-w-0 flex-1 group",
                        UserAvatar {
                            picture,
                            name: display_name.clone(),
                            class: "w-14 h-14 rounded-full overflow-hidden shrink-0".to_string(),
                            disc_class: "bg-muted text-lg font-semibold text-muted-foreground".to_string(),
                            alt: display_name.clone(),
                        }
                        div { class: "min-w-0",
                            div { class: "text-[11px] font-semibold uppercase tracking-[0.14em] text-muted-foreground",
                                "Written by"
                            }
                            div { class: "nb-font-editorial text-xl font-bold text-foreground group-hover:text-blue-500 transition-colors truncate",
                                "{display_name}"
                            }
                            if let Some(ref handle) = nip05 {
                                div { class: "mt-0.5",
                                    Nip05Badge {
                                        pubkey: author_pubkey.clone(),
                                        nip05: handle.clone(),
                                        show_address: true,
                                    }
                                }
                            }
                        }
                    }
                    div { class: "flex items-center gap-2 shrink-0",
                        if !is_self {
                            button {
                                r#type: "button",
                                disabled: follow.disabled(),
                                class: if *follow.is_following.read() {
                                    "px-4 py-1.5 rounded-full text-xs font-semibold border border-border text-foreground hover:bg-accent transition cursor-pointer disabled:opacity-50"
                                } else {
                                    "px-4 py-1.5 rounded-full text-xs font-semibold bg-gradient-to-r from-blue-500 to-blue-600 text-white shadow-sm hover:opacity-95 transition cursor-pointer disabled:opacity-50"
                                },
                                onclick: move |_| follow.toggle.call(()),
                                if *follow.is_following.read() {
                                    "Following"
                                } else {
                                    "Follow"
                                }
                            }
                        }
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full text-xs font-semibold border border-amber-500/35 bg-amber-500/10 text-amber-600 dark:text-amber-400 hover:bg-amber-500/20 transition cursor-pointer",
                            onclick: move |_| on_open_zap.call(()),
                            ZapIcon { class: "w-3.5 h-3.5".to_string(), filled: true }
                            span { "Tip Author" }
                        }
                    }
                }
                if let Some(ref text) = mutual_text {
                    div { class: "flex items-center gap-2 text-xs text-muted-foreground",
                        div { class: "flex -space-x-1.5 shrink-0",
                            for m_pk in mutual_sample.iter() {
                                {
                                    let m_meta = profiles::get_profile_tracked(m_pk);
                                    let m_name = m_meta
                                        .as_ref()
                                        .and_then(profiles::display_name_or_name)
                                        .unwrap_or_else(|| format_npub_short(m_pk));
                                    let m_pic = m_meta
                                        .and_then(|m| m.picture)
                                        .filter(|u| !u.trim().is_empty() && is_valid_http_url(u));
                                    rsx! {
                                        UserAvatar {
                                            key: "art-mut-{m_pk}",
                                            picture: m_pic,
                                            name: m_name.clone(),
                                            class: "w-5 h-5 rounded-full ring-2 ring-card overflow-hidden".to_string(),
                                            disc_class: "bg-muted text-[9px] font-semibold text-muted-foreground".to_string(),
                                            alt: m_name,
                                        }
                                    }
                                }
                            }
                        }
                        span { class: "truncate", "{text}" }
                    }
                }
                if let Some(ref bio) = about {
                    p { class: "text-sm text-muted-foreground leading-relaxed line-clamp-3",
                        "{bio}"
                    }
                }
            }

            // More from Author
            if !more_list.is_empty() {
                div { class: "space-y-3",
                    div { class: "flex items-center justify-between pb-2 border-b border-border/70",
                        h2 { class: "text-[11px] font-bold uppercase tracking-[0.16em] text-muted-foreground",
                            "More from {display_name}"
                        }
                        Link {
                            to: profile_route,
                            class: "text-xs font-semibold text-blue-500 hover:underline",
                            "View profile"
                        }
                    }
                    div { class: "divide-y divide-border/70",
                        for item in more_list {
                            ArticleCard {
                                key: "more-author-{item.id}",
                                event: item,
                                variant: ArticleCardVariant::Dispatch,
                            }
                        }
                    }
                }
            }
        }
    }
}
