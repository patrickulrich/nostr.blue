use crate::components::composer::{
    ComposerCard, ComposerField, ComposerSegmentedControl, ComposerShell, ComposerWidth,
    SegmentedOption,
};
use crate::components::icons::{SearchIcon, XIcon};
use crate::components::UserAvatar;
use crate::hooks::use_profile_typeahead::{use_profile_typeahead, TypeaheadOptions};
use crate::routes::Route;
use crate::services::profile_search::ProfileSearchResult;
use crate::stores::chess::publish;
use crate::stores::chess::types::ChessColor;
use crate::stores::create_menu_store::CreateAction;
use crate::stores::ui::mention_mru;
use crate::utils::truncate_pubkey;
use dioxus::prelude::*;
use nostr::nips::nip19::ToBech32;
use nostr_sdk::prelude::PublicKey;

#[component]
pub fn ChessGameNew() -> Element {
    let mut selected_color = use_signal(|| ChessColor::White);
    let mut selected_opponent: Signal<Option<ProfileSearchResult>> = use_signal(|| None);
    let mut opponent_query = use_signal(String::new);
    let mut dropdown_open = use_signal(|| false);
    let mut highlighted_idx = use_signal(|| 0usize);
    let participants: Signal<Vec<PublicKey>> = use_signal(Vec::new);
    let mut is_creating = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let nav = navigator();

    let typeahead = use_profile_typeahead(
        opponent_query,
        dropdown_open,
        participants,
        TypeaheadOptions {
            limit: 8,
            ..Default::default()
        },
    );

    let results = typeahead.results();
    let is_searching = typeahead.is_searching();

    let mut select_result = move |res: ProfileSearchResult| {
        mention_mru::record_mention(&res.pubkey);
        selected_opponent.set(Some(res));
        opponent_query.set(String::new());
        dropdown_open.set(false);
        highlighted_idx.set(0);
        error.set(None);
    };

    let handle_submit = use_callback(move |_: ()| {
        if *is_creating.peek() {
            return;
        }
        let color = *selected_color.read();
        let opponent_pk = if let Some(ref picked) = *selected_opponent.peek() {
            Some(picked.pubkey)
        } else {
            let raw = opponent_query.peek().trim().to_string();
            if raw.is_empty() {
                None
            } else {
                match crate::utils::nips::nip19::parse_pubkey(&raw) {
                    Some(pk) => Some(pk),
                    None => {
                        error.set(Some(
                            "Select an opponent from search results or paste a valid npub / hex pubkey."
                                .to_string(),
                        ));
                        return;
                    }
                }
            }
        };

        is_creating.set(true);
        error.set(None);

        let nav = nav;
        spawn(async move {
            match publish::publish_challenge(color, opponent_pk).await {
                Ok(event_id) => {
                    let _ = nav.push(Route::ChessGameDetail {
                        game_id: event_id.to_hex(),
                    });
                }
                Err(e) => {
                    error.set(Some(e));
                    is_creating.set(false);
                }
            }
        });
    });

    let has_unsaved =
        selected_opponent.read().is_some() || !opponent_query.read().trim().is_empty();

    rsx! {
        ComposerShell {
            action: Some(CreateAction::ChessGame),
            title: "New Chess Game".to_string(),
            subtitle: Some("Issue an open or direct Nostr chess challenge".to_string()),
            width: ComposerWidth::Compact,
            back_route: Some(Route::ChessHome {}),
            submit_label: "Create Game".to_string(),
            submitting_label: "Creating…".to_string(),
            can_submit: !*is_creating.read(),
            is_submitting: *is_creating.read(),
            on_submit: handle_submit,
            error: error.read().clone(),
            on_dismiss_error: move |_| error.set(None),
            has_unsaved_changes: has_unsaved,

            ComposerCard {
                title: Some("Challenge Settings".to_string()),

                ComposerField { label: "Play As".to_string(),
                    ComposerSegmentedControl {
                        options: vec![
                            SegmentedOption::new("white", "♔ White"),
                            SegmentedOption::new("black", "♚ Black"),
                        ],
                        value: match *selected_color.read() {
                            ChessColor::White => "white".to_string(),
                            ChessColor::Black => "black".to_string(),
                        },
                        on_change: move |v| {
                            selected_color.set(if v == "black" {
                                ChessColor::Black
                            } else {
                                ChessColor::White
                            });
                        },
                    }
                }

                ComposerField {
                    label: "Opponent (optional)".to_string(),
                    helper: Some("Leave empty for an open challenge anyone can accept.".to_string()),
                    if let Some(picked) = selected_opponent.read().clone() {
                        {
                            let pk_hex = picked.pubkey.to_hex();
                            let display_name = picked.get_display_name();
                            let subtitle = picked
                                .nip05
                                .clone()
                                .filter(|s| !s.trim().is_empty())
                                .unwrap_or_else(|| {
                                    picked
                                        .pubkey
                                        .to_bech32()
                                        .map(|n| truncate_pubkey(&n))
                                        .unwrap_or_else(|_| truncate_pubkey(&pk_hex))
                                });
                            rsx! {
                                div { class: "flex items-center justify-between gap-2.5 px-3 py-2 rounded-xl border border-border bg-accent/40",
                                    div { class: "flex items-center gap-2.5 min-w-0",
                                        UserAvatar {
                                            picture: picked.picture.clone(),
                                            name: display_name.clone(),
                                            author_pubkey: Some(pk_hex),
                                            class: "w-8 h-8 rounded-full shrink-0".to_string(),
                                        }
                                        div { class: "min-w-0",
                                            div { class: "text-sm font-semibold text-foreground truncate",
                                                "{display_name}"
                                            }
                                            div { class: "text-xs text-muted-foreground truncate",
                                                "{subtitle}"
                                            }
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        aria_label: "Clear opponent",
                                        title: "Clear opponent (open challenge)",
                                        class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer shrink-0",
                                        onclick: move |_| {
                                            selected_opponent.set(None);
                                            opponent_query.set(String::new());
                                        },
                                        XIcon { class: "w-4 h-4".to_string() }
                                    }
                                }
                            }
                        }
                    } else {
                        div { class: "relative",
                            div { class: "relative flex items-center",
                                SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 pointer-events-none".to_string() }
                                input {
                                    r#type: "text",
                                    class: "w-full pl-9 pr-3.5 py-2.5 rounded-xl border border-border bg-background text-foreground text-sm placeholder:text-muted-foreground/60 focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                    placeholder: "Search by name, NIP-05, or paste npub…",
                                    value: "{opponent_query}",
                                    onfocus: move |_| dropdown_open.set(true),
                                    onblur: move |_| dropdown_open.set(false),
                                    oninput: move |e| {
                                        opponent_query.set(e.value());
                                        dropdown_open.set(true);
                                        highlighted_idx.set(0);
                                        error.set(None);
                                    },
                                    onkeydown: move |evt: Event<KeyboardData>| {
                                        if !*dropdown_open.read() {
                                            return;
                                        }
                                        let current_results = typeahead.results();
                                        let count = current_results.len();
                                        match evt.key() {
                                            Key::ArrowDown if count > 0 => {
                                                evt.prevent_default();
                                                let cur = *highlighted_idx.peek();
                                                highlighted_idx.set((cur + 1) % count);
                                            }
                                            Key::ArrowUp if count > 0 => {
                                                evt.prevent_default();
                                                let cur = *highlighted_idx.peek();
                                                highlighted_idx.set(if cur == 0 { count - 1 } else { cur - 1 });
                                            }
                                            Key::Enter if count > 0 => {
                                                evt.prevent_default();
                                                let idx = (*highlighted_idx.peek()).min(count - 1);
                                                if let Some(chosen) = current_results.get(idx).cloned() {
                                                    select_result(chosen);
                                                }
                                            }
                                            Key::Escape => {
                                                evt.prevent_default();
                                                dropdown_open.set(false);
                                            }
                                            _ => {}
                                        }
                                    },
                                }
                            }

                            if *dropdown_open.read() && (!results.is_empty() || is_searching) {
                                div { class: "absolute left-0 right-0 mt-1.5 rounded-xl border border-border bg-card shadow-lg z-30 max-h-64 overflow-y-auto scrollbar-styled py-1",
                                    if is_searching && results.is_empty() {
                                        div { class: "px-3.5 py-2.5 text-xs text-muted-foreground flex items-center gap-2",
                                            span { class: "inline-block w-3.5 h-3.5 border-2 border-primary border-t-transparent rounded-full animate-spin" }
                                            "Searching Nostr profiles…"
                                        }
                                    }
                                    for (idx, res) in results.iter().enumerate() {
                                        {
                                            let res_clone = res.clone();
                                            let pk_hex = res.pubkey.to_hex();
                                            let display_name = res.get_display_name();
                                            let subtitle = res
                                                .nip05
                                                .clone()
                                                .filter(|s| !s.trim().is_empty())
                                                .unwrap_or_else(|| {
                                                    res.pubkey
                                                        .to_bech32()
                                                        .map(|n| truncate_pubkey(&n))
                                                        .unwrap_or_else(|_| truncate_pubkey(&pk_hex))
                                                });
                                            let is_highlighted = *highlighted_idx.read() == idx;
                                            rsx! {
                                                button {
                                                    key: "{pk_hex}",
                                                    r#type: "button",
                                                    class: if is_highlighted {
                                                        "w-full px-3 py-2 text-left flex items-center gap-2.5 bg-accent transition cursor-pointer"
                                                    } else {
                                                        "w-full px-3 py-2 text-left flex items-center gap-2.5 hover:bg-accent/70 transition cursor-pointer"
                                                    },
                                                    onmousedown: move |evt| {
                                                        // Prevent input blur before selection completes
                                                        evt.prevent_default();
                                                    },
                                                    onclick: move |_| select_result(res_clone.clone()),
                                                    UserAvatar {
                                                        picture: res.picture.clone(),
                                                        name: display_name.clone(),
                                                        author_pubkey: Some(pk_hex),
                                                        class: "w-8 h-8 rounded-full shrink-0".to_string(),
                                                    }
                                                    div { class: "min-w-0 flex-1",
                                                        div { class: "flex items-center gap-1.5",
                                                            span { class: "text-sm font-medium text-foreground truncate",
                                                                "{display_name}"
                                                            }
                                                            if res.is_contact {
                                                                span { class: "px-1.5 py-0.5 text-[10px] font-semibold rounded-full bg-primary/12 text-primary shrink-0",
                                                                    "Following"
                                                                }
                                                            }
                                                        }
                                                        div { class: "text-xs text-muted-foreground truncate",
                                                            "{subtitle}"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    if is_searching && !results.is_empty() {
                                        div { class: "px-3 py-1.5 border-t border-border/60 text-[11px] text-muted-foreground flex items-center gap-1.5",
                                            span { class: "inline-block w-3 h-3 border-2 border-primary border-t-transparent rounded-full animate-spin" }
                                            "Searching relays for more matches…"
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
