//! Custom feed editor form with mix-and-match sources, content-type toggles,
//! WoT/keyword/author filters, and a live preview backed by `feeds::planner`.

use super::helpers::{
    extract_list_hashtags, extract_list_relays, kind_badge_label, normalize_geohash,
    normalize_hashtag, normalize_relay_url, parse_author_input, source_badge_label,
    CUSTOM_FEED_ICONS,
};
use crate::components::icons::{
    CpuIcon, GlobeIcon, HashIcon, ListIcon, MapPinIcon, RadioIcon, UserIcon, UsersIcon, XIcon,
};
use crate::components::UserAvatar;
use crate::feeds::definition::{FeedDefinition, FeedSortOrder, FeedSource};
use crate::feeds::planner;
use crate::feeds::types::FeedItem;
use crate::hooks::use_profile_typeahead::{use_profile_typeahead, TypeaheadOptions};
use crate::hooks::{use_stale_guard, UserList};
use crate::stores::dvm_store::{
    self, DvmLiveness, DVM_PROVIDERS, DVM_PROVIDERS_LOADING, KIND_CONTENT_DISCOVERY,
};
use crate::stores::{nostr_client, profiles};
use crate::utils::format::{format_relative_time_or, truncate_pubkey};
use crate::utils::list_kinds::{INTEREST_LIST, INTEREST_SET, NAMED_PEOPLE, NAMED_RELAYS};
use dioxus::prelude::*;
use nostr_sdk::prelude::PublicKey;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SourceAddKind {
    PeopleList,
    InterestSet,
    Authors,
    Hashtags,
    Relay,
    RelaySet,
    Geohash,
    Dvm,
}

#[component]
pub(super) fn CustomFeedEditor(
    initial: FeedDefinition,
    is_new: bool,
    all_lists: Signal<Vec<UserList>>,
    saving: ReadSignal<bool>,
    on_cancel: EventHandler<()>,
    on_save: EventHandler<(FeedDefinition, bool)>,
) -> Element {
    let mut draft = use_signal(move || initial);
    let mut active_adder = use_signal(|| None::<SourceAddKind>);
    let mut form_error = use_signal(|| None::<String>);

    // Source input states
    let mut hashtag_input = use_signal(String::new);
    let mut relay_input = use_signal(String::new);
    let mut geohash_input = use_signal(String::new);
    let mut dvm_input = use_signal(String::new);
    let mut author_query = use_signal(String::new);
    let mut author_enabled = use_signal(|| false);
    let empty_participants = use_signal(Vec::<PublicKey>::new);
    let author_typeahead = use_profile_typeahead(
        author_query,
        author_enabled,
        empty_participants,
        TypeaheadOptions {
            limit: 6,
            ..Default::default()
        },
    );

    // Filter input states
    let mut keyword_input = use_signal(String::new);
    let mut exclude_author_query = use_signal(String::new);
    let mut exclude_author_enabled = use_signal(|| false);
    let exclude_typeahead = use_profile_typeahead(
        exclude_author_query,
        exclude_author_enabled,
        empty_participants,
        TypeaheadOptions {
            limit: 6,
            ..Default::default()
        },
    );

    // Live preview state
    let mut preview_items = use_signal(Vec::<FeedItem>::new);
    let mut preview_loading = use_signal(|| false);
    let mut preview_error = use_signal(|| None::<String>);
    let mut preview_ran = use_signal(|| false);
    let preview_guard = use_stale_guard();

    let lists_snapshot = all_lists.read();
    let people_lists: Vec<UserList> = lists_snapshot
        .iter()
        .filter(|l| l.kind == NAMED_PEOPLE)
        .cloned()
        .collect();
    let interest_lists: Vec<UserList> = lists_snapshot
        .iter()
        .filter(|l| l.kind == INTEREST_LIST || l.kind == INTEREST_SET)
        .cloned()
        .collect();
    let relay_sets: Vec<UserList> = lists_snapshot
        .iter()
        .filter(|l| l.kind == NAMED_RELAYS)
        .cloned()
        .collect();
    drop(lists_snapshot);

    let run_preview = move |_| {
        let mut def = draft.peek().clone();
        def.content_types.ensure_non_empty();
        let stamp = preview_guard.bump();
        preview_loading.set(true);
        preview_error.set(None);
        preview_ran.set(true);
        spawn(async move {
            match planner::fetch_custom_feed_page(&def, None, 10).await {
                Ok(page) => {
                    // Clean up any temporary relays added solely for this preview.
                    if !page.added_relays.is_empty()
                        && let Some(client) = nostr_client::get_client()
                    {
                        for url in &page.added_relays {
                            let _ = client.remove_relay(url.as_str()).force().await;
                        }
                    }
                    if preview_guard.is_stale(stamp) {
                        return;
                    }
                    for item in &page.items {
                        profiles::queue_profile_request(item.event().pubkey.to_hex());
                    }
                    preview_items.set(page.items.into_iter().take(8).collect());
                }
                Err(e) => {
                    if preview_guard.is_stale(stamp) {
                        return;
                    }
                    preview_error.set(Some(e));
                }
            }
            if !preview_guard.is_stale(stamp) {
                preview_loading.set(false);
            }
        });
    };

    let mut add_source_unique = move |src: FeedSource| {
        let mut d = draft.write();
        if !d.sources.contains(&src) {
            d.sources.push(src);
        }
        form_error.set(None);
    };

    let mut add_author_to_sources = move |pubkey_hex: String| {
        let mut d = draft.write();
        if let Some(FeedSource::Authors { pubkeys }) = d
            .sources
            .iter_mut()
            .find(|s| matches!(s, FeedSource::Authors { .. }))
        {
            if !pubkeys.contains(&pubkey_hex) {
                pubkeys.push(pubkey_hex);
            }
        } else {
            d.sources.push(FeedSource::Authors {
                pubkeys: vec![pubkey_hex],
            });
        }
        author_query.set(String::new());
        author_enabled.set(false);
        form_error.set(None);
    };

    let mut add_excluded_author = move |pubkey_hex: String| {
        let mut d = draft.write();
        if !d.excluded_authors.contains(&pubkey_hex) {
            d.excluded_authors.push(pubkey_hex);
        }
        exclude_author_query.set(String::new());
        exclude_author_enabled.set(false);
    };

    let submit = move |open_after: bool| {
        let mut def = draft.read().clone();
        def.name = def.name.trim().to_string();
        if def.name.is_empty() {
            form_error.set(Some("Give your custom feed a name.".to_string()));
            return;
        }
        if def.sources.is_empty() {
            form_error.set(Some("Add at least one source to your feed.".to_string()));
            return;
        }
        def.content_types.ensure_non_empty();
        form_error.set(None);
        on_save.call((def, open_after));
    };
    let mut submit_save = submit;
    let mut submit_open = submit;

    let current = draft.read().clone();
    let has_following = current.sources.contains(&FeedSource::Following);
    let has_global = current.sources.contains(&FeedSource::Global);
    let current_adder = *active_adder.read();
    let is_saving = *saving.read();

    rsx! {
        div { class: "space-y-5 text-sm",
            if let Some(ref err) = *form_error.read() {
                div { class: "p-3 rounded-lg bg-destructive/10 border border-destructive/30 text-destructive text-xs font-medium",
                    "{err}"
                }
            }

            // 1. Identity
            div { class: "space-y-3",
                h4 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                    "Identity"
                }
                div { class: "flex flex-col sm:flex-row gap-3 items-start sm:items-center",
                    div { class: "flex items-center justify-center w-11 h-11 rounded-xl border border-border bg-muted/50 text-2xl shrink-0",
                        "{current.icon}"
                    }
                    input {
                        r#type: "text",
                        class: "flex-1 w-full px-3 py-2 rounded-lg border border-border bg-background text-sm focus:border-primary focus:outline-hidden",
                        placeholder: "Feed name (e.g., Bitcoin Art, Dev Notes, Local News)",
                        value: "{current.name}",
                        oninput: move |e| {
                            draft.write().name = e.value();
                            form_error.set(None);
                        },
                    }
                }
                div { class: "flex flex-wrap gap-1.5",
                    for icon in CUSTOM_FEED_ICONS.iter() {
                        button {
                            key: "icon-{icon}",
                            r#type: "button",
                            class: if current.icon == *icon {
                                "w-8 h-8 rounded-lg bg-primary/15 border border-primary text-base flex items-center justify-center"
                            } else {
                                "w-8 h-8 rounded-lg border border-border hover:bg-accent text-base flex items-center justify-center"
                            },
                            onclick: move |_| draft.write().icon = (*icon).to_string(),
                            "{icon}"
                        }
                    }
                }
                label { class: "inline-flex items-center gap-2 text-xs text-foreground cursor-pointer",
                    input {
                        r#type: "checkbox",
                        checked: current.pinned_to_home,
                        onchange: move |e| draft.write().pinned_to_home = e.checked(),
                    }
                    "Pin to Home feed switcher"
                }
            }

            // 2. Mix-and-match Sources
            div { class: "space-y-3 pt-4 border-t border-border",
                div { class: "flex flex-wrap items-center justify-between gap-2",
                    h4 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                        "Sources ({current.sources.len()})"
                    }
                    span { class: "text-[11px] text-muted-foreground",
                        "Authors, Global, and Relays combine (union); Hashtags and Geohashes filter every source."
                    }
                }

                // Active source chips
                if current.sources.is_empty() {
                    p { class: "text-xs text-muted-foreground italic",
                        "No sources yet — pick one below."
                    }
                } else {
                    div { class: "flex flex-wrap gap-2",
                        for (idx, src) in current.sources.iter().enumerate() {
                            div {
                                key: "src-{idx}",
                                class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-primary/10 text-primary text-xs font-medium",
                                match src {
                                    FeedSource::Following => rsx! { UsersIcon { class: "w-3.5 h-3.5 shrink-0".to_string() } },
                                    FeedSource::Global => rsx! { GlobeIcon { class: "w-3.5 h-3.5 shrink-0".to_string() } },
                                    FeedSource::PeopleList { .. } => rsx! { ListIcon { class: "w-3.5 h-3.5 shrink-0".to_string() } },
                                    FeedSource::InterestSet { .. } | FeedSource::Hashtags { .. } => rsx! { HashIcon { class: "w-3.5 h-3.5 shrink-0".to_string() } },
                                    FeedSource::Authors { .. } => rsx! { UserIcon { class: "w-3.5 h-3.5 shrink-0".to_string() } },
                                    FeedSource::Relay { .. } | FeedSource::RelaySet { .. } => rsx! { RadioIcon { class: "w-3.5 h-3.5 shrink-0".to_string() } },
                                    FeedSource::Geohash { .. } => rsx! { MapPinIcon { class: "w-3.5 h-3.5 shrink-0".to_string() } },
                                    FeedSource::Dvm { .. } => rsx! { CpuIcon { class: "w-3.5 h-3.5 shrink-0".to_string() } },
                                }
                                span { "{source_badge_label(src)}" }
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center justify-center hover:text-destructive transition ml-0.5",
                                    title: "Remove source",
                                    aria_label: "Remove source",
                                    onclick: move |_| {
                                        let mut d = draft.write();
                                        if idx < d.sources.len() {
                                            d.sources.remove(idx);
                                        }
                                    },
                                    XIcon { class: "w-3 h-3".to_string() }
                                }
                            }
                        }
                    }
                }

                // Add source buttons
                div { class: "flex flex-wrap gap-1.5",
                    button {
                        r#type: "button",
                        class: if has_following {
                            "px-2.5 py-1 rounded-lg text-xs font-medium bg-muted text-muted-foreground cursor-default"
                        } else {
                            "px-2.5 py-1 rounded-lg text-xs font-medium border border-border hover:bg-accent transition"
                        },
                        disabled: has_following,
                        onclick: move |_| add_source_unique(FeedSource::Following),
                        "+ Following"
                    }
                    button {
                        r#type: "button",
                        class: if has_global {
                            "px-2.5 py-1 rounded-lg text-xs font-medium bg-muted text-muted-foreground cursor-default"
                        } else {
                            "px-2.5 py-1 rounded-lg text-xs font-medium border border-border hover:bg-accent transition"
                        },
                        disabled: has_global,
                        onclick: move |_| add_source_unique(FeedSource::Global),
                        "+ Global"
                    }
                    for (kind, label) in [
                        (SourceAddKind::PeopleList, "+ People List"),
                        (SourceAddKind::InterestSet, "+ Interest Set"),
                        (SourceAddKind::Authors, "+ Authors"),
                        (SourceAddKind::Hashtags, "+ Hashtags"),
                        (SourceAddKind::Relay, "+ Relay"),
                        (SourceAddKind::RelaySet, "+ Relay Set"),
                        (SourceAddKind::Geohash, "+ Geohash"),
                        (SourceAddKind::Dvm, "+ DVM Feed"),
                    ] {
                        button {
                            key: "adder-{label}",
                            r#type: "button",
                            class: if current_adder == Some(kind) {
                                "px-2.5 py-1 rounded-lg text-xs font-semibold bg-primary text-primary-foreground"
                            } else {
                                "px-2.5 py-1 rounded-lg text-xs font-medium border border-border hover:bg-accent transition"
                            },
                            onclick: move |_| {
                                let next = if current_adder == Some(kind) { None } else { Some(kind) };
                                active_adder.set(next);
                                if next == Some(SourceAddKind::Authors) {
                                    author_enabled.set(true);
                                } else if next == Some(SourceAddKind::Dvm)
                                    && DVM_PROVIDERS.peek().is_empty()
                                    && !*DVM_PROVIDERS_LOADING.peek()
                                {
                                    spawn(async move {
                                        let _ = dvm_store::discover_content_dvms().await;
                                    });
                                }
                            },
                            "{label}"
                        }
                    }
                }

                // Active source sub-picker
                match current_adder {
                    Some(SourceAddKind::PeopleList) => rsx! {
                        div { class: "p-3 rounded-lg border border-border bg-muted/30 space-y-2",
                            if people_lists.is_empty() {
                                p { class: "text-xs text-muted-foreground",
                                    "No Kind-30000 People Lists found on your account yet."
                                }
                            } else {
                                div { class: "flex flex-wrap gap-1.5",
                                    for list in people_lists.iter() {
                                        {
                                            let ident = list.identifier.clone();
                                            let lname = list.name.clone();
                                            rsx! {
                                                button {
                                                    key: "pl-{list.id}",
                                                    r#type: "button",
                                                    class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-md border border-border bg-background hover:bg-accent text-xs font-medium",
                                                    onclick: move |_| {
                                                        add_source_unique(FeedSource::PeopleList {
                                                            identifier: ident.clone(),
                                                            name: lname.clone(),
                                                        });
                                                        active_adder.set(None);
                                                    },
                                                    ListIcon { class: "w-3.5 h-3.5 text-muted-foreground shrink-0".to_string() }
                                                    span { "{list.name}" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    },
                    Some(SourceAddKind::InterestSet) => rsx! {
                        div { class: "p-3 rounded-lg border border-border bg-muted/30 space-y-2",
                            if interest_lists.is_empty() {
                                p { class: "text-xs text-muted-foreground",
                                    "No NIP-51 Interest Lists (10015) or Interest Sets (30015) found yet. You can add hashtags directly using + Hashtags."
                                }
                            } else {
                                div { class: "flex flex-wrap gap-1.5",
                                    for list in interest_lists.iter() {
                                        {
                                            let ident = list.identifier.clone();
                                            let lname = list.name.clone();
                                            let extracted = extract_list_hashtags(list);
                                            let count = extracted.len();
                                            rsx! {
                                                button {
                                                    key: "is-{list.id}",
                                                    r#type: "button",
                                                    class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-md border border-border bg-background hover:bg-accent text-xs font-medium",
                                                    onclick: move |_| {
                                                        add_source_unique(FeedSource::InterestSet {
                                                            identifier: ident.clone(),
                                                            name: lname.clone(),
                                                            hashtags: extracted.clone(),
                                                        });
                                                        active_adder.set(None);
                                                    },
                                                    HashIcon { class: "w-3.5 h-3.5 text-muted-foreground shrink-0".to_string() }
                                                    span { "{list.name} ({count} tags)" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    },
                    Some(SourceAddKind::Authors) => {
                        let hits = author_typeahead.results();
                        rsx! {
                            div { class: "p-3 rounded-lg border border-border bg-muted/30 space-y-2",
                                div { class: "flex gap-2",
                                    input {
                                        r#type: "text",
                                        class: "flex-1 px-2.5 py-1.5 text-xs rounded-md border border-border bg-background",
                                        placeholder: "Search profile name, NIP-05, or paste npub1… / hex",
                                        value: "{author_query}",
                                        onfocus: move |_| author_enabled.set(true),
                                        oninput: move |e| {
                                            author_query.set(e.value());
                                            author_enabled.set(true);
                                        },
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-3 py-1.5 rounded-md bg-primary text-primary-foreground text-xs font-medium disabled:opacity-50",
                                        disabled: parse_author_input(&author_query.read()).is_none(),
                                        onclick: move |_| {
                                            let parsed = parse_author_input(&author_query.read());
                                            if let Some(hex) = parsed {
                                                add_author_to_sources(hex);
                                            }
                                        },
                                        "Add"
                                    }
                                }
                                if !hits.is_empty() {
                                    div { class: "max-h-40 overflow-y-auto scrollbar-styled divide-y divide-border rounded-md border border-border bg-background",
                                        for hit in hits.into_iter() {
                                            {
                                                let hex = hit.pubkey.to_hex();
                                                let display = hit
                                                    .display_name
                                                    .clone()
                                                    .or(hit.name.clone())
                                                    .unwrap_or_else(|| truncate_pubkey(&hex));
                                                rsx! {
                                                    button {
                                                        key: "ah-{hex}",
                                                        r#type: "button",
                                                        class: "w-full px-2.5 py-1.5 text-left hover:bg-accent flex items-center gap-2 text-xs",
                                                        onclick: move |_| add_author_to_sources(hex.clone()),
                                                        UserAvatar {
                                                            picture: hit.picture.clone(),
                                                            name: display.clone(),
                                                            class: "w-6 h-6 rounded-full shrink-0".to_string(),
                                                            disc_class: "bg-primary/20 text-primary text-[10px] font-bold".to_string(),
                                                            alt: display.clone(),
                                                        }
                                                        div { class: "min-w-0 flex-1",
                                                            div { class: "font-medium truncate", "{display}" }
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
                        }
                    }
                    Some(SourceAddKind::Hashtags) => rsx! {
                        div { class: "p-3 rounded-lg border border-border bg-muted/30 flex gap-2",
                            input {
                                r#type: "text",
                                class: "flex-1 px-2.5 py-1.5 text-xs rounded-md border border-border bg-background",
                                placeholder: "Comma or space-separated tags (e.g., bitcoin, photography, nostr)",
                                value: "{hashtag_input}",
                                oninput: move |e| hashtag_input.set(e.value()),
                            }
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 rounded-md bg-primary text-primary-foreground text-xs font-medium",
                                onclick: move |_| {
                                    let raw = hashtag_input.read().clone();
                                    let parsed: Vec<String> = raw
                                        .split(|c: char| c == ',' || c.is_whitespace())
                                        .filter_map(normalize_hashtag)
                                        .collect();
                                    if !parsed.is_empty() {
                                        let mut d = draft.write();
                                        if let Some(FeedSource::Hashtags { tags }) = d
                                            .sources
                                            .iter_mut()
                                            .find(|s| matches!(s, FeedSource::Hashtags { .. }))
                                        {
                                            for t in parsed {
                                                if !tags.contains(&t) {
                                                    tags.push(t);
                                                }
                                            }
                                        } else {
                                            d.sources.push(FeedSource::Hashtags { tags: parsed });
                                        }
                                        hashtag_input.set(String::new());
                                        active_adder.set(None);
                                    }
                                },
                                "Add"
                            }
                        }
                    },
                    Some(SourceAddKind::Relay) => rsx! {
                        div { class: "p-3 rounded-lg border border-border bg-muted/30 flex gap-2",
                            input {
                                r#type: "text",
                                class: "flex-1 px-2.5 py-1.5 text-xs rounded-md border border-border bg-background font-mono",
                                placeholder: "wss://relay.damus.io",
                                value: "{relay_input}",
                                oninput: move |e| relay_input.set(e.value()),
                            }
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 rounded-md bg-primary text-primary-foreground text-xs font-medium disabled:opacity-50",
                                disabled: normalize_relay_url(&relay_input.read()).is_none(),
                                onclick: move |_| {
                                    let parsed = normalize_relay_url(&relay_input.read());
                                    if let Some(url) = parsed {
                                        add_source_unique(FeedSource::Relay { url });
                                        relay_input.set(String::new());
                                        active_adder.set(None);
                                    }
                                },
                                "Add"
                            }
                        }
                    },
                    Some(SourceAddKind::RelaySet) => rsx! {
                        div { class: "p-3 rounded-lg border border-border bg-muted/30 space-y-2",
                            if relay_sets.is_empty() {
                                p { class: "text-xs text-muted-foreground",
                                    "No NIP-51 Kind-30002 Relay Sets found yet. Add individual relays via + Relay."
                                }
                            } else {
                                div { class: "flex flex-wrap gap-1.5",
                                    for list in relay_sets.iter() {
                                        {
                                            let lname = list.name.clone();
                                            let urls = extract_list_relays(list);
                                            let count = urls.len();
                                            rsx! {
                                                button {
                                                    key: "rs-{list.id}",
                                                    r#type: "button",
                                                    disabled: urls.is_empty(),
                                                    class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-md border border-border bg-background hover:bg-accent text-xs font-medium disabled:opacity-50",
                                                    onclick: move |_| {
                                                        if !urls.is_empty() {
                                                            add_source_unique(FeedSource::RelaySet {
                                                                name: lname.clone(),
                                                                urls: urls.clone(),
                                                            });
                                                            active_adder.set(None);
                                                        }
                                                    },
                                                    RadioIcon { class: "w-3.5 h-3.5 text-muted-foreground shrink-0".to_string() }
                                                    span { "{list.name} ({count})" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    },
                    Some(SourceAddKind::Geohash) => rsx! {
                        div { class: "p-3 rounded-lg border border-border bg-muted/30 flex gap-2",
                            input {
                                r#type: "text",
                                class: "flex-1 px-2.5 py-1.5 text-xs rounded-md border border-border bg-background font-mono",
                                placeholder: "Geohash prefix (e.g., 9q8yy, u33d)",
                                value: "{geohash_input}",
                                oninput: move |e| geohash_input.set(e.value()),
                            }
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 rounded-md bg-primary text-primary-foreground text-xs font-medium disabled:opacity-50",
                                disabled: normalize_geohash(&geohash_input.read()).is_none(),
                                onclick: move |_| {
                                    let parsed = normalize_geohash(&geohash_input.read());
                                    if let Some(prefix) = parsed {
                                        let mut d = draft.write();
                                        if let Some(FeedSource::Geohash { prefixes }) = d
                                            .sources
                                            .iter_mut()
                                            .find(|s| matches!(s, FeedSource::Geohash { .. }))
                                        {
                                            if !prefixes.contains(&prefix) {
                                                prefixes.push(prefix);
                                            }
                                        } else {
                                            d.sources.push(FeedSource::Geohash {
                                                prefixes: vec![prefix],
                                            });
                                        }
                                        geohash_input.set(String::new());
                                        active_adder.set(None);
                                    }
                                },
                                "Add"
                            }
                        }
                    },
                    Some(SourceAddKind::Dvm) => {
                        let dvm_providers: Vec<_> = DVM_PROVIDERS
                            .read()
                            .iter()
                            .filter(|p| p.supports_kind(KIND_CONTENT_DISCOVERY))
                            .take(8)
                            .cloned()
                            .collect();
                        let dvm_loading = *DVM_PROVIDERS_LOADING.read();
                        let parsed_manual = crate::routes::home::dvm_loader::parse_dvm_source_input(
                            &dvm_input.read(),
                        );
                        rsx! {
                            div { class: "p-3 rounded-lg border border-border bg-muted/30 space-y-2.5",
                                p { class: "text-[11px] text-muted-foreground",
                                    "Add a NIP-90 Content Discovery DVM (kind 5300 → 6300) by picking a discovered provider or pasting an npub, naddr, or hex pubkey."
                                }
                                div { class: "flex gap-2",
                                    input {
                                        r#type: "text",
                                        class: "flex-1 px-2.5 py-1.5 text-xs rounded-md border border-border bg-background font-mono",
                                        placeholder: "Paste DVM npub1…, naddr1…, or hex pubkey",
                                        value: "{dvm_input}",
                                        oninput: move |e| dvm_input.set(e.value()),
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-3 py-1.5 rounded-md bg-primary text-primary-foreground text-xs font-medium disabled:opacity-50",
                                        disabled: parsed_manual.is_none(),
                                        onclick: move |_| {
                                            let raw_dvm = dvm_input.peek().clone();
                                            if let Some(parsed) =
                                                crate::routes::home::dvm_loader::parse_dvm_source_input(
                                                    &raw_dvm,
                                                )
                                            {
                                                add_source_unique(FeedSource::Dvm {
                                                    pubkey: parsed.pubkey_hex,
                                                    d_tag: parsed.d_tag,
                                                    name: None,
                                                    relays: parsed.relays,
                                                });
                                                dvm_input.set(String::new());
                                                active_adder.set(None);
                                            }
                                        },
                                        "Add"
                                    }
                                }
                                if dvm_loading && dvm_providers.is_empty() {
                                    p { class: "text-xs text-muted-foreground",
                                        "Discovering NIP-90 kind:5300 feed DVMs…"
                                    }
                                } else {
                                    div { class: "flex flex-wrap gap-1.5",
                                        button {
                                            r#type: "button",
                                            class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-md border border-border bg-background hover:bg-accent text-xs font-medium",
                                            onclick: move |_| {
                                                add_source_unique(FeedSource::Dvm {
                                                    pubkey: dvm_store::DEFAULT_CONTENT_DVM.to_string(),
                                                    d_tag: None,
                                                    name: Some("Default Feed DVM".to_string()),
                                                    relays: Vec::new(),
                                                });
                                                active_adder.set(None);
                                            },
                                            CpuIcon { class: "w-3.5 h-3.5 text-primary shrink-0".to_string() }
                                            span { "Default Feed DVM" }
                                        }
                                        for provider in dvm_providers.iter() {
                                            {
                                                let pk_hex = provider.pubkey.to_hex();
                                                let d_tag = (!provider.d_tag.trim().is_empty())
                                                    .then(|| provider.d_tag.clone());
                                                let pname = provider.name.clone();
                                                let dot_class = match provider.liveness {
                                                    DvmLiveness::Online => "w-2 h-2 rounded-full bg-emerald-500 shrink-0",
                                                    DvmLiveness::Recent => "w-2 h-2 rounded-full bg-sky-500 shrink-0",
                                                    DvmLiveness::Unknown => "w-2 h-2 rounded-full bg-muted-foreground/40 shrink-0",
                                                };
                                                rsx! {
                                                    button {
                                                        key: "dvm-{provider.key}",
                                                        r#type: "button",
                                                        class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-md border border-border bg-background hover:bg-accent text-xs font-medium",
                                                        onclick: move |_| {
                                                            add_source_unique(FeedSource::Dvm {
                                                                pubkey: pk_hex.clone(),
                                                                d_tag: d_tag.clone(),
                                                                name: Some(pname.clone()),
                                                                relays: Vec::new(),
                                                            });
                                                            active_adder.set(None);
                                                        },
                                                        span { class: "{dot_class}" }
                                                        span { class: "truncate max-w-[160px]", "{provider.name}" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    None => rsx! {},
                }
            }

            // 3. Content Types
            div { class: "space-y-3 pt-4 border-t border-border",
                h4 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                    "Content Types"
                }
                div { class: "grid grid-cols-2 sm:grid-cols-3 gap-2 text-xs",
                    label { class: "flex items-center gap-2 p-2 rounded-lg border border-border hover:bg-accent/40 cursor-pointer",
                        input {
                            r#type: "checkbox",
                            checked: current.content_types.notes,
                            onchange: move |e| {
                                let mut d = draft.write();
                                d.content_types.notes = e.checked();
                                d.content_types.ensure_non_empty();
                            },
                        }
                        "Notes (Kind 1)"
                    }
                    label { class: "flex items-center gap-2 p-2 rounded-lg border border-border hover:bg-accent/40 cursor-pointer",
                        input {
                            r#type: "checkbox",
                            checked: current.content_types.reposts,
                            onchange: move |e| {
                                let mut d = draft.write();
                                d.content_types.reposts = e.checked();
                                d.content_types.ensure_non_empty();
                            },
                        }
                        "Reposts"
                    }
                    label { class: "flex items-center gap-2 p-2 rounded-lg border border-border hover:bg-accent/40 cursor-pointer",
                        input {
                            r#type: "checkbox",
                            checked: current.content_types.topic_posts,
                            onchange: move |e| {
                                let mut d = draft.write();
                                d.content_types.topic_posts = e.checked();
                                d.content_types.ensure_non_empty();
                            },
                        }
                        "Topic Posts"
                    }
                    label { class: "flex items-center gap-2 p-2 rounded-lg border border-border hover:bg-accent/40 cursor-pointer",
                        input {
                            r#type: "checkbox",
                            checked: current.content_types.photos,
                            onchange: move |e| {
                                let mut d = draft.write();
                                d.content_types.photos = e.checked();
                                d.content_types.ensure_non_empty();
                            },
                        }
                        "Photos"
                    }
                    label { class: "flex items-center gap-2 p-2 rounded-lg border border-border hover:bg-accent/40 cursor-pointer",
                        input {
                            r#type: "checkbox",
                            checked: current.content_types.videos,
                            onchange: move |e| {
                                let mut d = draft.write();
                                d.content_types.videos = e.checked();
                                d.content_types.ensure_non_empty();
                            },
                        }
                        "Videos"
                    }
                    label { class: "flex items-center gap-2 p-2 rounded-lg border border-border hover:bg-accent/40 cursor-pointer",
                        input {
                            r#type: "checkbox",
                            checked: current.content_types.shorts,
                            onchange: move |e| {
                                let mut d = draft.write();
                                d.content_types.shorts = e.checked();
                                d.content_types.ensure_non_empty();
                            },
                        }
                        "Shorts"
                    }
                    label { class: "flex items-center gap-2 p-2 rounded-lg border border-border hover:bg-accent/40 cursor-pointer",
                        input {
                            r#type: "checkbox",
                            checked: current.content_types.voice,
                            onchange: move |e| {
                                let mut d = draft.write();
                                d.content_types.voice = e.checked();
                                d.content_types.ensure_non_empty();
                            },
                        }
                        "Voice"
                    }
                    label { class: "flex items-center gap-2 p-2 rounded-lg border border-border hover:bg-accent/40 cursor-pointer",
                        input {
                            r#type: "checkbox",
                            checked: current.content_types.articles,
                            onchange: move |e| {
                                let mut d = draft.write();
                                d.content_types.articles = e.checked();
                                d.content_types.ensure_non_empty();
                            },
                        }
                        "Articles"
                    }
                    label { class: "flex items-center gap-2 p-2 rounded-lg border border-border hover:bg-accent/40 cursor-pointer",
                        input {
                            r#type: "checkbox",
                            checked: current.content_types.polls,
                            onchange: move |e| {
                                let mut d = draft.write();
                                d.content_types.polls = e.checked();
                                d.content_types.ensure_non_empty();
                            },
                        }
                        "Polls"
                    }
                    label { class: "flex items-center gap-2 p-2 rounded-lg border border-border hover:bg-accent/40 cursor-pointer",
                        input {
                            r#type: "checkbox",
                            checked: current.content_types.highlights,
                            onchange: move |e| {
                                let mut d = draft.write();
                                d.content_types.highlights = e.checked();
                                d.content_types.ensure_non_empty();
                            },
                        }
                        "Highlights"
                    }
                }
            }

            // 4. Filters & Display
            div { class: "space-y-3 pt-4 border-t border-border",
                h4 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                    "Filters & Ordering"
                }
                div { class: "flex flex-wrap items-center gap-4 text-xs",
                    label { class: "inline-flex items-center gap-2 cursor-pointer",
                        input {
                            r#type: "checkbox",
                            checked: current.include_replies,
                            onchange: move |e| draft.write().include_replies = e.checked(),
                        }
                        "Include replies (shows Replying to @name)"
                    }
                    label { class: "inline-flex items-center gap-2 cursor-pointer",
                        input {
                            r#type: "checkbox",
                            checked: current.wot_only,
                            onchange: move |e| draft.write().wot_only = e.checked(),
                        }
                        "Web of Trust (WoT) only"
                    }
                    div { class: "flex items-center gap-1.5 ml-auto",
                        span { class: "text-muted-foreground", "Sort:" }
                        for (ord, lbl) in [
                            (FeedSortOrder::Chronological, "Latest"),
                            (FeedSortOrder::Engagement, "Engagement"),
                        ] {
                            button {
                                key: "sort-{lbl}",
                                r#type: "button",
                                class: if current.sort_order == ord {
                                    "px-2.5 py-1 rounded-md bg-primary text-primary-foreground font-semibold"
                                } else {
                                    "px-2.5 py-1 rounded-md border border-border hover:bg-accent"
                                },
                                onclick: move |_| draft.write().sort_order = ord,
                                "{lbl}"
                            }
                        }
                    }
                }

                // Excluded keywords
                div { class: "space-y-1.5",
                    label { class: "text-xs font-medium text-muted-foreground", "Excluded keywords" }
                    div { class: "flex gap-2",
                        input {
                            r#type: "text",
                            class: "flex-1 px-2.5 py-1.5 text-xs rounded-md border border-border bg-background",
                            placeholder: "Add word or phrase to filter out",
                            value: "{keyword_input}",
                            oninput: move |e| keyword_input.set(e.value()),
                        }
                        button {
                            r#type: "button",
                            class: "px-3 py-1.5 rounded-md border border-border hover:bg-accent text-xs font-medium",
                            onclick: move |_| {
                                let raw = keyword_input.read().clone();
                                let mut d = draft.write();
                                for kw in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                                    let norm = kw.to_lowercase();
                                    if !d.excluded_keywords.contains(&norm) {
                                        d.excluded_keywords.push(norm);
                                    }
                                }
                                keyword_input.set(String::new());
                            },
                            "Add"
                        }
                    }
                    if !current.excluded_keywords.is_empty() {
                        div { class: "flex flex-wrap gap-1.5",
                            for (idx, kw) in current.excluded_keywords.iter().enumerate() {
                                span {
                                    key: "kw-{kw}",
                                    class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-muted text-xs",
                                    "\"{kw}\""
                                    button {
                                        r#type: "button",
                                        class: "hover:text-destructive",
                                        onclick: move |_| {
                                            let mut d = draft.write();
                                            if idx < d.excluded_keywords.len() {
                                                d.excluded_keywords.remove(idx);
                                            }
                                        },
                                        "×"
                                    }
                                }
                            }
                        }
                    }
                }

                // Excluded authors
                div { class: "space-y-1.5",
                    label { class: "text-xs font-medium text-muted-foreground", "Excluded authors" }
                    div { class: "flex gap-2",
                        input {
                            r#type: "text",
                            class: "flex-1 px-2.5 py-1.5 text-xs rounded-md border border-border bg-background",
                            placeholder: "Search author or paste npub1… to exclude",
                            value: "{exclude_author_query}",
                            onfocus: move |_| exclude_author_enabled.set(true),
                            oninput: move |e| {
                                exclude_author_query.set(e.value());
                                exclude_author_enabled.set(true);
                            },
                        }
                        button {
                            r#type: "button",
                            class: "px-3 py-1.5 rounded-md border border-border hover:bg-accent text-xs font-medium disabled:opacity-50",
                            disabled: parse_author_input(&exclude_author_query.read()).is_none(),
                            onclick: move |_| {
                                let parsed = parse_author_input(&exclude_author_query.read());
                                if let Some(hex) = parsed {
                                    add_excluded_author(hex);
                                }
                            },
                            "Exclude"
                        }
                    }
                    if *exclude_author_enabled.read() && !exclude_author_query.read().trim().is_empty() {
                        {
                            let hits = exclude_typeahead.results();
                            if !hits.is_empty() {
                                rsx! {
                                    div { class: "max-h-32 overflow-y-auto scrollbar-styled divide-y divide-border rounded-md border border-border bg-background",
                                        for hit in hits.into_iter() {
                                            {
                                                let hex = hit.pubkey.to_hex();
                                                let display = hit
                                                    .display_name
                                                    .clone()
                                                    .or(hit.name.clone())
                                                    .unwrap_or_else(|| truncate_pubkey(&hex));
                                                rsx! {
                                                    button {
                                                        key: "exh-{hex}",
                                                        r#type: "button",
                                                        class: "w-full px-2.5 py-1.5 text-left hover:bg-accent flex items-center gap-2 text-xs",
                                                        onclick: move |_| add_excluded_author(hex.clone()),
                                                        span { class: "font-medium truncate", "{display}" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            } else {
                                rsx! {}
                            }
                        }
                    }
                    if !current.excluded_authors.is_empty() {
                        div { class: "flex flex-wrap gap-1.5",
                            for (idx, pk) in current.excluded_authors.iter().enumerate() {
                                {
                                    let prof = profiles::get_profile_tracked(pk);
                                    let label = prof
                                        .as_ref()
                                        .and_then(profiles::display_name_or_name)
                                        .unwrap_or_else(|| truncate_pubkey(pk));
                                    rsx! {
                                        span {
                                            key: "ex-{pk}",
                                            class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-destructive/10 text-destructive text-xs",
                                            "@{label}"
                                            button {
                                                r#type: "button",
                                                onclick: move |_| {
                                                    let mut d = draft.write();
                                                    if idx < d.excluded_authors.len() {
                                                        d.excluded_authors.remove(idx);
                                                    }
                                                },
                                                "×"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // 5. Live Preview Panel
            div { class: "space-y-2.5 pt-4 border-t border-border",
                div { class: "flex items-center justify-between gap-2",
                    h4 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                        "Live Preview"
                    }
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 rounded-lg border border-border hover:bg-accent text-xs font-medium transition disabled:opacity-50",
                        disabled: *preview_loading.read() || current.sources.is_empty(),
                        onclick: run_preview,
                        if *preview_loading.read() {
                            "Loading preview…"
                        } else if *preview_ran.read() {
                            "Refresh Preview"
                        } else {
                            "Preview Feed"
                        }
                    }
                }
                if let Some(ref err) = *preview_error.read() {
                    p { class: "text-xs text-destructive", "Preview failed: {err}" }
                } else if *preview_loading.read() {
                    div { class: "space-y-2",
                        for i in 0..3 {
                            div { key: "ps-{i}", class: "h-12 rounded-lg bg-muted animate-pulse" }
                        }
                    }
                } else if *preview_ran.read() {
                    if preview_items.read().is_empty() {
                        p { class: "text-xs text-muted-foreground py-3 text-center rounded-lg border border-dashed border-border",
                            "No matching posts found right now. Try broadening your sources or content types."
                        }
                    } else {
                        div { class: "max-h-56 overflow-y-auto scrollbar-styled divide-y divide-border rounded-lg border border-border bg-muted/20",
                            for item in preview_items.read().iter() {
                                {
                                    let ev = item.event();
                                    let pk_hex = ev.pubkey.to_hex();
                                    let prof = profiles::get_profile_tracked(&pk_hex);
                                    let author_name = prof
                                        .as_ref()
                                        .and_then(profiles::display_name_or_name)
                                        .unwrap_or_else(|| truncate_pubkey(&pk_hex));
                                    let rel = format_relative_time_or(ev.created_at.as_secs(), "now");
                                    let kind_lbl = kind_badge_label(ev.kind);
                                    let snippet: String = ev
                                        .content
                                        .split_whitespace()
                                        .collect::<Vec<_>>()
                                        .join(" ")
                                        .chars()
                                        .take(140)
                                        .collect();
                                    rsx! {
                                        div {
                                            key: "prev-{ev.id}",
                                            class: "p-2.5 space-y-1",
                                            div { class: "flex items-center justify-between gap-2 text-xs",
                                                span { class: "font-semibold truncate", "{author_name}" }
                                                div { class: "flex items-center gap-1.5 shrink-0",
                                                    span { class: "px-1.5 py-0.5 rounded bg-muted text-[10px] font-medium text-muted-foreground",
                                                        "{kind_lbl}"
                                                    }
                                                    span { class: "text-[11px] text-muted-foreground", "{rel}" }
                                                }
                                            }
                                            if !snippet.is_empty() {
                                                p { class: "text-xs text-muted-foreground line-clamp-2", "{snippet}" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    p { class: "text-xs text-muted-foreground",
                        "Click \"Preview Feed\" to test your sources and filters against live relays before saving."
                    }
                }
            }

            // 6. Action Footer
            div { class: "flex items-center justify-between gap-2 pt-4 border-t border-border",
                button {
                    r#type: "button",
                    class: "px-3 py-2 rounded-lg border border-border hover:bg-accent text-xs font-medium transition",
                    disabled: is_saving,
                    onclick: move |_| on_cancel.call(()),
                    "Back"
                }
                div { class: "flex items-center gap-2",
                    button {
                        r#type: "button",
                        class: "px-3.5 py-2 rounded-lg border border-border hover:bg-accent text-xs font-medium transition disabled:opacity-50",
                        disabled: is_saving,
                        onclick: move |_| submit_save(false),
                        if is_saving { "Saving…" } else if is_new { "Save Feed" } else { "Save Changes" }
                    }
                    button {
                        r#type: "button",
                        class: "px-4 py-2 rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold transition disabled:opacity-50",
                        disabled: is_saving,
                        onclick: move |_| submit_open(true),
                        if is_saving { "Saving…" } else { "Save & Open" }
                    }
                }
            }
        }
    }
}
