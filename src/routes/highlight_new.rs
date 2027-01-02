//! Standalone Highlight Studio (`/highlights/new`, NIP-84 Kind 9802).
//!
//! Built on `ComposerShell` with live NIP-32 ribbon colors, flexible source
//! binding (Web URL, Nostr `nevent`/`naddr`, or Book/DOI/External work),
//! optional surrounding context & author attribution, `ComposerTagChips`, and
//! `NostrPublishOptionsBar` (including optional Kind 1 feed announcement).
use crate::components::composer::{
    ComposerCard, ComposerField, ComposerSegmentedControl, ComposerShell, ComposerTagChips,
    ComposerWidth, NostrOptionsCaps, NostrOptionsState, NostrPublishOptionsBar, SegmentedOption,
};
use crate::components::toast::show_queued_toast;
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::routes::Route;
use crate::stores::create_menu_store::CreateAction;
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::profiles;
use crate::utils::nip84::{self, HighlightColor, HighlightSource, RichHighlightParams};
use crate::utils::nips::nip19_urls::note_route_id_with_kind;
use crate::utils::{is_valid_http_url, truncate_pubkey};
use dioxus::prelude::*;
use nostrblue_ui::toast::consume_toast;
use nostr::nips::nip19::{FromBech32, Nip19};
use nostr_sdk::prelude::{EventId, PublicKey};

#[component]
pub fn HighlightNew(
    url: Option<String>,
    quote: Option<String>,
    source_addr: Option<String>,
    source_event: Option<String>,
) -> Element {
    let nav = navigator();
    let toast = consume_toast();

    let url = nostrblue_core::stores::ui::resolve_router_query_param(
        &["/highlights/new"],
        "url",
        url,
    );
    let quote = nostrblue_core::stores::ui::resolve_router_query_param(
        &["/highlights/new"],
        "quote",
        quote,
    );
    let source_addr = nostrblue_core::stores::ui::resolve_router_query_param(
        &["/highlights/new"],
        "source_addr",
        source_addr,
    );
    let source_event = nostrblue_core::stores::ui::resolve_router_query_param(
        &["/highlights/new"],
        "source_event",
        source_event,
    );

    let initial_mode = if source_addr.is_some() || source_event.is_some() {
        "nostr".to_string()
    } else {
        "url".to_string()
    };
    let initial_nostr_ref = source_addr.or(source_event).unwrap_or_default();

    let mut passage = use_signal(move || quote.unwrap_or_default());
    let mut color = use_signal(|| HighlightColor::Gold);
    let mut source_mode = use_signal(move || initial_mode);
    let mut source_url = use_signal(move || url.unwrap_or_default());
    let mut source_nostr = use_signal(move || initial_nostr_ref);
    let mut source_work_id = use_signal(String::new);
    let mut context_text = use_signal(String::new);
    let mut commentary = use_signal(String::new);
    let mut author_query = use_signal(String::new);
    let mut attributed_author = use_signal(|| None::<(String, String)>);
    let tags = use_signal(Vec::<String>::new);
    let nostr_options = use_signal(NostrOptionsState::default);
    let mut is_publishing = use_signal(|| false);
    let mut error_msg = use_signal(|| None::<String>);

    let content_hash = use_memo(move || {
        calculate_multi_hash(&[
            &passage.read(),
            &source_url.read(),
            &source_nostr.read(),
            &source_work_id.read(),
            &context_text.read(),
            &commentary.read(),
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);

    let can_submit = use_memo(move || {
        !passage.read().trim().is_empty() && !*is_publishing.read() && *HAS_SIGNER.read()
    });

    // Cached profile autocomplete for author attribution
    let author_matches: Vec<(String, String)> = {
        let q = author_query.read().trim().to_string();
        if q.len() >= 2 && attributed_author.read().is_none() {
            if let Ok(pk) = PublicKey::parse(&q) {
                let hex = pk.to_hex();
                let label = profiles::get_cached_profile(&hex)
                    .and_then(|p| p.display_name.or(p.name))
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| truncate_pubkey(&hex));
                vec![(hex, label)]
            } else {
                profiles::search_cached_profiles(&q.to_ascii_lowercase(), 5)
                    .into_iter()
                    .map(|p| {
                        let label = p
                            .display_name
                            .clone()
                            .or_else(|| p.name.clone())
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| truncate_pubkey(&p.pubkey));
                        (p.pubkey, label)
                    })
                    .collect()
            }
        } else {
            Vec::new()
        }
    };

    let handle_submit = use_callback(move |_: ()| {
        if !*can_submit.peek() {
            return;
        }
        let passage_val = passage.peek().trim().to_string();
        if passage_val.is_empty() {
            error_msg.set(Some("Enter the passage you want to highlight.".to_string()));
            return;
        }

        let mode = source_mode.peek().clone();
        let (parsed_source, external_ids, external_kind): (
            HighlightSource,
            Vec<String>,
            Option<String>,
        ) = match mode.as_str() {
            "url" => {
                let raw = source_url.peek().trim().to_string();
                if raw.is_empty() {
                    (HighlightSource::Unknown, Vec::new(), None)
                } else if is_valid_http_url(&raw) {
                    (HighlightSource::Url(raw), Vec::new(), None)
                } else {
                    error_msg.set(Some(
                        "Source URL must start with http:// or https://".to_string(),
                    ));
                    return;
                }
            }
            "nostr" => {
                let raw = source_nostr.peek().trim().trim_start_matches("nostr:").to_string();
                if raw.is_empty() {
                    (HighlightSource::Unknown, Vec::new(), None)
                } else {
                    match decode_nostr_highlight_source(&raw) {
                        Ok(src) => (src, Vec::new(), None),
                        Err(e) => {
                            error_msg.set(Some(e));
                            return;
                        }
                    }
                }
            }
            "work" => {
                let raw = source_work_id.peek().trim().to_string();
                if raw.is_empty() {
                    (HighlightSource::Unknown, Vec::new(), None)
                } else {
                    let kind_hint = raw.split(':').next().map(|s| s.to_ascii_lowercase());
                    (HighlightSource::Unknown, vec![raw], kind_hint)
                }
            }
            _ => (HighlightSource::Unknown, Vec::new(), None),
        };

        let ctx_val = {
            let s = context_text.peek().trim().to_string();
            (!s.is_empty()).then_some(s)
        };
        let comment_val = {
            let s = commentary.peek().trim().to_string();
            (!s.is_empty()).then_some(s)
        };
        let color_val = *color.peek();
        let hashtags_val = tags.peek().clone();
        let attributed = attributed_author
            .peek()
            .as_ref()
            .map(|(pk, _)| vec![pk.clone()])
            .unwrap_or_default();
        let opts = nostr_options.peek().to_publish_options();
        let extra_tags = opts.to_nostr_tags();
        let promote = opts.promote_to_feed;

        is_publishing.set(true);
        error_msg.set(None);
        let toast_api = toast;

        spawn(async move {
            let res = nip84::create_standalone_highlight(
                RichHighlightParams {
                    content: &passage_val,
                    source: parsed_source,
                    context: ctx_val.as_deref(),
                    comment: comment_val.as_deref(),
                    hashtags: hashtags_val.clone(),
                    external_ids,
                    external_kind: external_kind.as_deref(),
                    color: Some(color_val),
                    alt: Some("NIP-84 Highlight"),
                },
                &attributed,
                extra_tags,
            )
            .await;

            match res {
                Ok(event) => {
                    if promote {
                        let _ = nip84::publish_highlight_quote_note(
                            &event,
                            comment_val.as_deref(),
                            &hashtags_val,
                        )
                        .await;
                    }
                    show_queued_toast(toast_api, "Highlight");
                    unsaved.mark_saved(*content_hash.peek());
                    is_publishing.set(false);
                    let route_id = note_route_id_with_kind(
                        &event.id.to_hex(),
                        Some(&event.pubkey.to_hex()),
                        Some(event.kind),
                    );
                    nav.push(Route::AddressViewer { address: route_id });
                }
                Err(e) => {
                    error_msg.set(Some(e));
                    is_publishing.set(false);
                }
            }
        });
    });

    let active_color = *color.read();
    let passage_len = passage.read().chars().count();

    rsx! {
        ComposerShell {
            action: Some(CreateAction::Highlight),
            title: "New Highlight".to_string(),
            subtitle: Some("NIP-84 · Kind 9802 · Save & share a passage".to_string()),
            width: ComposerWidth::Compact,
            back_route: Some(Route::Highlights {
                source: None,
                tag: None,
            }),
            submit_label: "Publish Highlight".to_string(),
            submitting_label: "Publishing…".to_string(),
            can_submit: *can_submit.read(),
            is_submitting: *is_publishing.read(),
            on_submit: handle_submit,
            has_unsaved_changes: *unsaved.is_dirty.read(),
            error: error_msg.read().clone(),
            on_dismiss_error: move |_| error_msg.set(None),

            // Editorial pull-quote card
            ComposerCard {
                title: Some("Highlighted Passage".to_string()),
                div { class: "rounded-2xl bg-muted/40 border border-border/70 p-4",
                    div { class: "border-l-4 {active_color.border_class()} pl-4",
                        textarea {
                            id: "highlight-passage",
                            class: "w-full bg-transparent nb-font-editorial text-base sm:text-lg leading-relaxed text-foreground placeholder:text-muted-foreground/60 focus:outline-hidden resize-y min-h-[110px]",
                            placeholder: "Paste or write the passage worth remembering…",
                            value: "{passage}",
                            disabled: *is_publishing.read(),
                            oninput: move |evt| passage.set(evt.value()),
                        }
                    }
                    div { class: "flex items-center justify-between gap-2 pt-3 mt-2 border-t border-border/50",
                        div { class: "flex items-center gap-1.5 flex-wrap",
                            span { class: "text-[11px] font-medium text-muted-foreground mr-1", "Ribbon:" }
                            for c in HighlightColor::ALL {
                                {
                                    let opt = *c;
                                    let selected = active_color == opt;
                                    rsx! {
                                        button {
                                            key: "{opt.id()}",
                                            r#type: "button",
                                            title: "{opt.label()}",
                                            aria_label: "{opt.label()} ribbon",
                                            aria_pressed: selected,
                                            class: if selected {
                                                "w-5 h-5 rounded-full {opt.swatch_class()} ring-2 ring-offset-2 ring-offset-background ring-blue-500 transition cursor-pointer"
                                            } else {
                                                "w-4 h-4 rounded-full {opt.swatch_class()} opacity-70 hover:opacity-100 transition cursor-pointer"
                                            },
                                            onclick: move |_| color.set(opt),
                                        }
                                    }
                                }
                            }
                        }
                        span { class: "text-[11px] text-muted-foreground tabular-nums",
                            "{passage_len} chars"
                        }
                    }
                }
            }

            // Source & Attribution
            ComposerCard {
                title: Some("Source & Attribution".to_string()),
                ComposerSegmentedControl {
                    options: vec![
                        SegmentedOption::new("url", "Web URL"),
                        SegmentedOption::new("nostr", "Nostr Event"),
                        SegmentedOption::new("work", "Book / DOI"),
                    ],
                    value: source_mode.read().clone(),
                    on_change: move |next: String| source_mode.set(next),
                }

                match source_mode.read().as_str() {
                    "url" => rsx! {
                        ComposerField { label: "Web Page URL".to_string(),
                            input {
                                r#type: "url",
                                class: "w-full px-3.5 py-2.5 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                placeholder: "https://example.com/article",
                                value: "{source_url}",
                                disabled: *is_publishing.read(),
                                oninput: move |evt| source_url.set(evt.value()),
                            }
                        }
                    },
                    "nostr" => rsx! {
                        ComposerField {
                            label: "Nostr Reference".to_string(),
                            helper: Some("Paste an naddr1…, nevent1…, note1…, or coordinate (30023:pubkey:slug)".to_string()),
                            input {
                                r#type: "text",
                                class: "w-full px-3.5 py-2.5 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                placeholder: "naddr1… or nevent1…",
                                value: "{source_nostr}",
                                disabled: *is_publishing.read(),
                                oninput: move |evt| source_nostr.set(evt.value()),
                            }
                        }
                    },
                    _ => rsx! {
                        ComposerField {
                            label: "NIP-73 External Identifier".to_string(),
                            helper: Some("Examples: isbn:9780765382030, doi:10.1000/182, isan:0000-0000-401A".to_string()),
                            input {
                                r#type: "text",
                                class: "w-full px-3.5 py-2.5 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                placeholder: "isbn:9780765382030",
                                value: "{source_work_id}",
                                disabled: *is_publishing.read(),
                                oninput: move |evt| source_work_id.set(evt.value()),
                            }
                        }
                    },
                }

                ComposerField {
                    label: "Context or Citation (optional)".to_string(),
                    helper: Some("Surrounding paragraph or short reference (e.g. Chapter 4, p. 82)".to_string()),
                    textarea {
                        class: "w-full px-3.5 py-2 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 resize-y",
                        rows: "2",
                        placeholder: "Surrounding text or page reference…",
                        value: "{context_text}",
                        disabled: *is_publishing.read(),
                        oninput: move |evt| context_text.set(evt.value()),
                    }
                }

                ComposerField {
                    label: "Original Author on Nostr (optional)".to_string(),
                    if let Some((ref pk, ref label)) = *attributed_author.read() {
                        div { class: "inline-flex items-center gap-2 px-3 py-1.5 rounded-full bg-blue-500/12 text-blue-600 dark:text-blue-400 text-xs font-medium",
                            span { "{label}" }
                            span { class: "opacity-70", "({truncate_pubkey(pk)})" }
                            button {
                                r#type: "button",
                                class: "hover:text-foreground cursor-pointer",
                                onclick: move |_| {
                                    attributed_author.set(None);
                                    author_query.set(String::new());
                                },
                                crate::components::icons::XIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    } else {
                        div { class: "relative",
                            input {
                                r#type: "text",
                                class: "w-full px-3.5 py-2 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                placeholder: "Search cached profiles or paste npub1…",
                                value: "{author_query}",
                                disabled: *is_publishing.read(),
                                oninput: move |evt| author_query.set(evt.value()),
                            }
                            if !author_matches.is_empty() {
                                div { class: "mt-1.5 rounded-xl border border-border bg-card shadow-lg divide-y divide-border/50 overflow-hidden",
                                    for (pk, name) in author_matches {
                                        {
                                            let pk_pick = pk.clone();
                                            let name_pick = name.clone();
                                            rsx! {
                                                button {
                                                    key: "{pk}",
                                                    r#type: "button",
                                                    class: "w-full px-3 py-2 text-left text-xs hover:bg-accent transition flex items-center justify-between cursor-pointer",
                                                    onclick: move |_| {
                                                        attributed_author.set(Some((pk_pick.clone(), name_pick.clone())));
                                                        author_query.set(String::new());
                                                    },
                                                    span { class: "font-medium text-foreground", "{name}" }
                                                    span { class: "text-muted-foreground font-mono", "{truncate_pubkey(&pk)}" }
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

            // Reflection & Tags
            ComposerCard {
                title: Some("Commentary & Topics".to_string()),
                ComposerField { label: "Your Reflection (optional)".to_string(),
                    textarea {
                        class: "w-full px-3.5 py-2.5 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 resize-y",
                        rows: "3",
                        placeholder: "Why did this passage stand out to you?",
                        value: "{commentary}",
                        disabled: *is_publishing.read(),
                        oninput: move |evt| commentary.set(evt.value()),
                    }
                }
                ComposerField { label: "Topics".to_string(),
                    ComposerTagChips {
                        tags,
                        placeholder: "Add topic (e.g. philosophy, bitcoin, engineering)…".to_string(),
                        disabled: *is_publishing.read(),
                    }
                }
            }

            NostrPublishOptionsBar {
                state: nostr_options,
                caps: NostrOptionsCaps::LONGFORM,
                event_kind: nip84::KIND_HIGHLIGHT,
                disabled: *is_publishing.read(),
            }
        }
    }
}

fn decode_nostr_highlight_source(raw: &str) -> Result<HighlightSource, String> {
    if let Ok(nip19) = Nip19::from_bech32(raw) {
        return match nip19 {
            Nip19::Coordinate(c) => {
                let coord = format!(
                    "{}:{}:{}",
                    c.coordinate.kind.as_u16(),
                    c.coordinate.public_key.to_hex(),
                    c.coordinate.identifier
                );
                let relay = c.relays.first().map(|r| r.to_string());
                Ok(HighlightSource::Article {
                    coordinate: coord,
                    relay_hint: relay,
                })
            }
            Nip19::Event(ev) => Ok(HighlightSource::Event {
                event_id: ev.event_id.to_hex(),
                relay_hint: ev.relays.first().map(|r| r.to_string()),
            }),
            Nip19::EventId(id) => Ok(HighlightSource::Event {
                event_id: id.to_hex(),
                relay_hint: None,
            }),
            _ => Err("Unsupported Nostr identifier — expected naddr1, nevent1, or note1.".to_string()),
        };
    }

    // Raw coordinate `kind:pubkey:d-tag`
    let parts: Vec<&str> = raw.splitn(3, ':').collect();
    if parts.len() == 3
        && parts[0].parse::<u16>().is_ok()
        && PublicKey::from_hex(parts[1]).is_ok()
    {
        return Ok(HighlightSource::Article {
            coordinate: raw.to_string(),
            relay_hint: None,
        });
    }

    // Raw 64-char hex event ID
    if let Ok(id) = EventId::from_hex(raw) {
        return Ok(HighlightSource::Event {
            event_id: id.to_hex(),
            relay_hint: None,
        });
    }

    Err("Enter a valid naddr1…, nevent1…, note1…, event ID, or kind:pubkey:slug coordinate.".to_string())
}
