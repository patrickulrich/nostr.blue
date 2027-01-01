use crate::components::custom_feeds::helpers::{
    build_dvm_feed_definition, normalize_relay_url, upsert_custom_feed,
};
use crate::components::icons::{
    CheckIcon, ChevronDownIcon, CpuIcon, EditIcon, FilterIcon, GlobeIcon, ListIcon, LockIcon,
    MessageCircleIcon, PlusIcon, RadioIcon, RefreshIcon, ShieldIcon, SparklesIcon, UsersIcon,
};
use crate::components::{PopoverBackdrop, PublishQueueIndicator};
use crate::feeds::definition::{FeedDefinition, FeedSource, HomeContentTypes};
use crate::hooks::UserList;
use crate::routes::home::types::FeedType;
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::stores::dvm_store::{
    self, DvmLiveness, DVM_PROVIDERS, DVM_PROVIDERS_LOADING, KIND_CONTENT_DISCOVERY,
};
use crate::stores::relay;
use crate::stores::settings_store::{self, AppSettingsStoreExt, SETTINGS};
use crate::stores::social::wot_store;
use crate::stores::ui::i18n::tr;
use crate::utils::get_item_count;
use dioxus::prelude::*;

#[component]
pub(super) fn HomeFeedHeader(
    is_authenticated: bool,
    mut feed_type: Signal<FeedType>,
    mut open_feed_wot_only: Signal<bool>,
    feed_loading: bool,
    people_lists: Memo<Vec<UserList>>,
    relay_lists: Memo<Vec<UserList>>,
    on_refresh: EventHandler<()>,
    #[props(default = None)] on_manage_custom_feeds: Option<EventHandler<()>>,
    #[props(default = None)] on_edit_custom_feed: Option<EventHandler<FeedDefinition>>,
) -> Element {
    let mut show_dropdown = use_signal(|| false);
    let mut show_content_settings = use_signal(|| false);
    let mut relay_url_input = use_signal(String::new);
    let mut relay_input_error = use_signal(|| None::<String>);
    let mut dvm_input = use_signal(String::new);
    let mut dvm_input_error = use_signal(|| None::<String>);

    let home_settings = SETTINGS.resolve().home_feed().read().clone();
    let content_types = home_settings.content_types;
    let extra_count = content_types.extra_count();
    let all_custom_feeds = home_settings.custom_feeds;
    let pinned_custom_feeds: Vec<_> = all_custom_feeds
        .iter()
        .filter(|f| f.pinned_to_home)
        .cloned()
        .collect();

    let active_feed = feed_type.read().clone();
    let supports_wot = active_feed.supports_wot_toggle();
    let wot_active = wot_store::is_wot_active();
    let wot_only = *open_feed_wot_only.read();
    let filter_badge_count = extra_count + usize::from(supports_wot && wot_only);
    let wot_toggle_desc: &'static str = if wot_active {
        "Show posts from your network & trusted providers"
    } else {
        "Follow accounts or add NIP-85 providers to enable"
    };
    let refresh_label = tr("feed.refresh");

    let mut submit_relay_jump = move || {
        let raw = relay_url_input.read().clone();
        match normalize_relay_url(&raw) {
            Some(valid_url) => {
                let domain = valid_url
                    .trim_start_matches("wss://")
                    .trim_start_matches("ws://")
                    .trim_end_matches('/')
                    .to_string();
                feed_type.set(FeedType::RelayFeed {
                    url: valid_url,
                    name: domain,
                });
                relay_url_input.set(String::new());
                relay_input_error.set(None);
                show_dropdown.set(false);
            }
            None => {
                relay_input_error.set(Some("Enter a valid relay host or wss:// URL".to_string()));
            }
        }
    };

    let mut submit_dvm_jump = move |pin: bool| {
        let raw = dvm_input.peek().clone();
        match crate::routes::home::dvm_loader::parse_dvm_source_input(&raw) {
            Some(parsed) => {
                let label = parsed.d_tag.clone().unwrap_or_else(|| {
                    format!("DVM {}", crate::utils::truncate_pubkey(&parsed.pubkey_hex))
                });
                open_or_pin_dvm(
                    feed_type,
                    show_dropdown,
                    parsed.pubkey_hex,
                    parsed.d_tag,
                    label,
                    parsed.relays,
                    pin,
                );
                dvm_input.set(String::new());
                dvm_input_error.set(None);
            }
            None => {
                dvm_input_error.set(Some(
                    "Enter a valid DVM npub, naddr, or hex pubkey".to_string(),
                ));
            }
        }
    };

    rsx! {
        div { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
            // Row 1: Unified 52px frosted hub header aligned with PhotosHeader
            div { class: "h-[52px] px-3 sm:px-4 flex items-center justify-between gap-2",
                div { class: "flex items-center gap-2 min-w-0",
                    div { class: "lg:hidden shrink-0",
                        MobileMenuAvatarTrigger {}
                    }
                    if is_authenticated {
                        div { class: "relative min-w-0",
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-2 px-3 py-1.5 rounded-full bg-muted/60 hover:bg-accent text-foreground text-sm sm:text-base font-bold transition cursor-pointer max-w-[230px] sm:max-w-[320px]",
                                aria_expanded: *show_dropdown.read(),
                                aria_haspopup: "dialog",
                                onclick: move |_| {
                                    let next = !*show_dropdown.peek();
                                    show_content_settings.set(false);
                                    show_dropdown.set(next);
                                    if next
                                        && DVM_PROVIDERS.peek().is_empty()
                                        && !*DVM_PROVIDERS_LOADING.peek()
                                    {
                                        spawn(async move {
                                            let _ = dvm_store::discover_content_dvms().await;
                                        });
                                    }
                                },
                                {render_active_feed_icon(&active_feed)}
                                span { class: "truncate", "{active_feed.label()}" }
                                span {
                                    class: if *show_dropdown.read() {
                                        "text-muted-foreground transition-transform rotate-180 flex items-center shrink-0"
                                    } else {
                                        "text-muted-foreground transition-transform flex items-center shrink-0"
                                    },
                                    aria_hidden: "true",
                                    ChevronDownIcon { class: "w-4 h-4".to_string() }
                                }
                            }
                            if *show_dropdown.read() {
                                PopoverBackdrop {
                                    z_class: "z-30".to_string(),
                                    on_close: move |_| {
                                        show_dropdown.set(false);
                                        relay_input_error.set(None);
                                        dvm_input_error.set(None);
                                    },
                                }
                                div {
                                    role: "menu",
                                    class: "absolute top-full left-0 mt-2 w-[296px] sm:w-[320px] max-h-[75vh] overflow-y-auto scrollbar-styled bg-card border border-border rounded-2xl shadow-xl z-40 py-1.5",
                                    // Core Feeds (Following, Following + Replies, Global)
                                    div { class: "px-3.5 pt-1.5 pb-1 text-[11px] font-semibold text-muted-foreground uppercase tracking-wider",
                                        "Feeds"
                                    }
                                    button {
                                        r#type: "button",
                                        role: "menuitem",
                                        class: "w-full px-3.5 py-2.5 text-left hover:bg-accent transition flex items-center justify-between gap-2.5 cursor-pointer",
                                        onclick: move |_| {
                                            feed_type.set(FeedType::Following);
                                            show_dropdown.set(false);
                                        },
                                        div { class: "flex items-center gap-2.5 min-w-0",
                                            span { class: "w-7 h-7 rounded-lg bg-primary/10 text-primary flex items-center justify-center shrink-0",
                                                UsersIcon { class: "w-4 h-4".to_string() }
                                            }
                                            div { class: "min-w-0",
                                                div { class: "text-sm font-semibold truncate", "{tr(\"feed.following\")}" }
                                                div { class: "text-xs text-muted-foreground truncate",
                                                    "{tr(\"feed.following_desc\")}"
                                                }
                                            }
                                        }
                                        if active_feed == FeedType::Following {
                                            CheckIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        role: "menuitem",
                                        class: "w-full px-3.5 py-2.5 text-left hover:bg-accent transition flex items-center justify-between gap-2.5 cursor-pointer",
                                        onclick: move |_| {
                                            feed_type.set(FeedType::FollowingWithReplies);
                                            show_dropdown.set(false);
                                        },
                                        div { class: "flex items-center gap-2.5 min-w-0",
                                            span { class: "w-7 h-7 rounded-lg bg-muted text-muted-foreground flex items-center justify-center shrink-0",
                                                MessageCircleIcon { class: "w-4 h-4".to_string() }
                                            }
                                            div { class: "min-w-0",
                                                div { class: "text-sm font-semibold truncate", "{tr(\"feed.following_replies\")}" }
                                                div { class: "text-xs text-muted-foreground truncate",
                                                    "{tr(\"feed.following_replies_desc\")}"
                                                }
                                            }
                                        }
                                        if active_feed == FeedType::FollowingWithReplies {
                                            CheckIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        role: "menuitem",
                                        class: "w-full px-3.5 py-2.5 text-left hover:bg-accent transition flex items-center justify-between gap-2.5 cursor-pointer",
                                        onclick: move |_| {
                                            feed_type.set(FeedType::Global);
                                            show_dropdown.set(false);
                                        },
                                        div { class: "flex items-center gap-2.5 min-w-0",
                                            span { class: "w-7 h-7 rounded-lg bg-muted text-muted-foreground flex items-center justify-center shrink-0",
                                                GlobeIcon { class: "w-4 h-4".to_string() }
                                            }
                                            div { class: "min-w-0",
                                                div { class: "text-sm font-semibold truncate", "{tr(\"feed.global\")}" }
                                                div { class: "text-xs text-muted-foreground truncate",
                                                    "{tr(\"feed.global_desc\")}"
                                                }
                                            }
                                        }
                                        if active_feed == FeedType::Global {
                                            CheckIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                                        }
                                    }

                                    // Custom Feeds
                                    if !all_custom_feeds.is_empty() {
                                        div { class: "my-1.5 border-t border-border/70" }
                                        div { class: "px-3.5 pt-1 pb-1 text-[11px] font-semibold text-muted-foreground uppercase tracking-wider",
                                            "Custom Feeds"
                                        }
                                        for custom in all_custom_feeds.iter() {
                                            {
                                                let def_for_click = custom.clone();
                                                let is_selected = matches!(
                                                    &active_feed,
                                                    FeedType::Custom(d) if d.id == custom.id
                                                );
                                                let summary = custom.source_summary();
                                                rsx! {
                                                    button {
                                                        key: "custom-{custom.id}",
                                                        r#type: "button",
                                                        role: "menuitem",
                                                        class: "w-full px-3.5 py-2 text-left hover:bg-accent transition flex items-center justify-between gap-2 cursor-pointer",
                                                        onclick: move |_| {
                                                            feed_type.set(FeedType::Custom(Box::new(def_for_click.clone())));
                                                            show_dropdown.set(false);
                                                        },
                                                        div { class: "flex items-center gap-2.5 min-w-0",
                                                            span { class: "w-7 h-7 rounded-lg bg-muted flex items-center justify-center text-sm shrink-0",
                                                                "{custom.icon}"
                                                            }
                                                            div { class: "min-w-0",
                                                                div { class: "text-sm font-medium truncate", "{custom.name}" }
                                                                div { class: "text-xs text-muted-foreground truncate", "{summary}" }
                                                            }
                                                        }
                                                        if is_selected {
                                                            CheckIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    if let Some(on_manage) = on_manage_custom_feeds {
                                        div { class: "my-1 border-t border-border/70" }
                                        button {
                                            r#type: "button",
                                            role: "menuitem",
                                            class: "w-full px-3.5 py-2.5 text-left text-sm font-semibold text-primary hover:bg-accent transition flex items-center gap-2 cursor-pointer",
                                            onclick: move |_| {
                                                show_dropdown.set(false);
                                                on_manage.call(());
                                            },
                                            SparklesIcon { class: "w-4 h-4 shrink-0".to_string() }
                                            span { "Create / Manage Custom Feeds" }
                                        }
                                    }

                                    // Algorithmic DVM Feeds (NIP-90 kind:5300)
                                    {
                                        let discovered_dvms: Vec<_> = DVM_PROVIDERS
                                            .read()
                                            .iter()
                                            .filter(|p| p.supports_kind(KIND_CONTENT_DISCOVERY))
                                            .take(5)
                                            .cloned()
                                            .collect();
                                        let dvm_loading = *DVM_PROVIDERS_LOADING.read();
                                        let is_dvm_pinned = |pk: &str, dt: &Option<String>| -> bool {
                                            pinned_custom_feeds.iter().any(|f| {
                                                f.is_dvm_only()
                                                    && f.sources.iter().any(|s| {
                                                        matches!(
                                                            s,
                                                            FeedSource::Dvm { pubkey, d_tag, .. }
                                                            if pubkey.eq_ignore_ascii_case(pk) && d_tag == dt
                                                        )
                                                    })
                                            })
                                        };
                                        let default_pk = dvm_store::DEFAULT_CONTENT_DVM.to_string();
                                        let default_pinned = is_dvm_pinned(&default_pk, &None);
                                        let dvm_input_valid =
                                            crate::routes::home::dvm_loader::parse_dvm_source_input(
                                                &dvm_input.read(),
                                            )
                                            .is_some();
                                        rsx! {
                                            div { class: "my-1.5 border-t border-border/70" }
                                            div { class: "px-3.5 pt-1 pb-1 flex items-center justify-between text-[11px] font-semibold text-muted-foreground uppercase tracking-wider",
                                                span { "DVM Feeds (NIP-90)" }
                                                if dvm_loading {
                                                    span { class: "text-[10px] font-normal normal-case", "Discovering…" }
                                                }
                                            }
                                            if discovered_dvms.is_empty() {
                                                div { class: "px-3.5 py-2 hover:bg-accent transition flex items-center justify-between gap-2",
                                                    button {
                                                        r#type: "button",
                                                        role: "menuitem",
                                                        class: "flex-1 min-w-0 text-left flex items-center gap-2.5 cursor-pointer",
                                                        onclick: {
                                                            let pk = default_pk.clone();
                                                            move |_| {
                                                                open_or_pin_dvm(
                                                                    feed_type,
                                                                    show_dropdown,
                                                                    pk.clone(),
                                                                    None,
                                                                    "Default Feed DVM".to_string(),
                                                                    Vec::new(),
                                                                    false,
                                                                );
                                                            }
                                                        },
                                                        span { class: "w-7 h-7 rounded-lg bg-muted text-primary flex items-center justify-center shrink-0",
                                                            CpuIcon { class: "w-4 h-4".to_string() }
                                                        }
                                                        div { class: "min-w-0",
                                                            div { class: "text-sm font-medium truncate", "Default Feed DVM" }
                                                            div { class: "text-xs text-muted-foreground truncate", "Kind 5300 content discovery" }
                                                        }
                                                    }
                                                    if default_pinned {
                                                        span { class: "px-2 py-0.5 rounded-full bg-primary/15 text-primary text-[10px] font-semibold shrink-0",
                                                            "Pinned"
                                                        }
                                                    } else {
                                                        button {
                                                            r#type: "button",
                                                            class: "px-2 py-1 rounded-md border border-border hover:bg-background text-[11px] font-medium text-foreground transition shrink-0 cursor-pointer",
                                                            onclick: {
                                                                let pk = default_pk.clone();
                                                                move |_| {
                                                                    open_or_pin_dvm(
                                                                        feed_type,
                                                                        show_dropdown,
                                                                        pk.clone(),
                                                                        None,
                                                                        "Default Feed DVM".to_string(),
                                                                        Vec::new(),
                                                                        true,
                                                                    );
                                                                }
                                                            },
                                                            "Pin"
                                                        }
                                                    }
                                                }
                                            } else {
                                                for provider in discovered_dvms.iter() {
                                                    {
                                                        let pk_hex = provider.pubkey.to_hex();
                                                        let d_tag = (!provider.d_tag.trim().is_empty())
                                                            .then(|| provider.d_tag.clone());
                                                        let pname = provider.name.clone();
                                                        let already_pinned = is_dvm_pinned(&pk_hex, &d_tag);
                                                        let dot_class = match provider.liveness {
                                                            DvmLiveness::Online => "w-2 h-2 rounded-full bg-emerald-500 shrink-0",
                                                            DvmLiveness::Recent => "w-2 h-2 rounded-full bg-sky-500 shrink-0",
                                                            DvmLiveness::Unknown => "w-2 h-2 rounded-full bg-muted-foreground/40 shrink-0",
                                                        };
                                                        let pk_open = pk_hex.clone();
                                                        let dt_open = d_tag.clone();
                                                        let name_open = pname.clone();
                                                        rsx! {
                                                            div {
                                                                key: "sw-dvm-{provider.key}",
                                                                class: "px-3.5 py-2 hover:bg-accent transition flex items-center justify-between gap-2",
                                                                button {
                                                                    r#type: "button",
                                                                    role: "menuitem",
                                                                    class: "flex-1 min-w-0 text-left flex items-center gap-2.5 cursor-pointer",
                                                                    onclick: move |_| {
                                                                        open_or_pin_dvm(
                                                                            feed_type,
                                                                            show_dropdown,
                                                                            pk_open.clone(),
                                                                            dt_open.clone(),
                                                                            name_open.clone(),
                                                                            Vec::new(),
                                                                            false,
                                                                        );
                                                                    },
                                                                    span { class: "w-7 h-7 rounded-lg bg-muted text-primary flex items-center justify-center shrink-0 relative",
                                                                        CpuIcon { class: "w-4 h-4".to_string() }
                                                                        span { class: "absolute -bottom-0.5 -right-0.5 ring-2 ring-card {dot_class}" }
                                                                    }
                                                                    div { class: "min-w-0",
                                                                        div { class: "text-sm font-medium truncate", "{provider.name}" }
                                                                        div { class: "text-xs text-muted-foreground truncate",
                                                                            "{provider.about.as_deref().unwrap_or(\"Kind 5300 content discovery\")}"
                                                                        }
                                                                    }
                                                                }
                                                                if already_pinned {
                                                                    span { class: "px-2 py-0.5 rounded-full bg-primary/15 text-primary text-[10px] font-semibold shrink-0",
                                                                        "Pinned"
                                                                    }
                                                                } else {
                                                                    button {
                                                                        r#type: "button",
                                                                        class: "px-2 py-1 rounded-md border border-border hover:bg-background text-[11px] font-medium text-foreground transition shrink-0 cursor-pointer",
                                                                        onclick: move |_| {
                                                                            open_or_pin_dvm(
                                                                                feed_type,
                                                                                show_dropdown,
                                                                                pk_hex.clone(),
                                                                                d_tag.clone(),
                                                                                pname.clone(),
                                                                                Vec::new(),
                                                                                true,
                                                                            );
                                                                        },
                                                                        "Pin"
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            div { class: "mt-1 pt-2 px-3 pb-1 border-t border-border/60 space-y-1.5",
                                                div { class: "flex gap-1.5",
                                                    input {
                                                        class: "flex-1 min-w-0 text-xs font-mono px-2.5 py-1.5 bg-muted/70 border border-border rounded-lg focus:outline-none focus:ring-1 focus:ring-primary",
                                                        r#type: "text",
                                                        placeholder: "DVM npub1… / naddr1… / hex",
                                                        value: "{dvm_input}",
                                                        oninput: move |e| {
                                                            dvm_input.set(e.value());
                                                            dvm_input_error.set(None);
                                                        },
                                                        onkeydown: move |e: KeyboardEvent| {
                                                            if e.key() == Key::Enter {
                                                                e.prevent_default();
                                                                submit_dvm_jump(true);
                                                            }
                                                        },
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        disabled: !dvm_input_valid,
                                                        class: "px-3 py-1.5 text-xs font-semibold bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 disabled:opacity-50 transition shrink-0 cursor-pointer",
                                                        onclick: move |_| submit_dvm_jump(true),
                                                        "Pin"
                                                    }
                                                }
                                                if let Some(ref err) = *dvm_input_error.read() {
                                                    p { class: "text-[11px] text-destructive px-0.5", "{err}" }
                                                }
                                            }
                                        }
                                    }

                                    // People Lists
                                    if !people_lists.read().is_empty() {
                                        div { class: "my-1.5 border-t border-border/70" }
                                        div { class: "px-3.5 pt-1 pb-1 text-[11px] font-semibold text-muted-foreground uppercase tracking-wider",
                                            "{tr(\"feed.your_lists\")}"
                                        }
                                        for list in people_lists.read().iter() {
                                            {
                                                let list_for_select = list.clone();
                                                let is_selected = matches!(
                                                    &active_feed,
                                                    FeedType::PeopleList(l) if l.id == list.id
                                                );
                                                let display_count = match list.total_member_count {
                                                    Some(count) => count.to_string(),
                                                    None if list.has_private_content => {
                                                        format!("{}+", get_item_count(&list.tags))
                                                    }
                                                    None => get_item_count(&list.tags).to_string(),
                                                };
                                                rsx! {
                                                    button {
                                                        key: "pl-{list.id}",
                                                        r#type: "button",
                                                        role: "menuitem",
                                                        class: "w-full px-3.5 py-2 text-left hover:bg-accent transition flex items-center justify-between gap-2 cursor-pointer",
                                                        onclick: move |_| {
                                                            feed_type.set(FeedType::PeopleList(Box::new(list_for_select.clone())));
                                                            show_dropdown.set(false);
                                                        },
                                                        div { class: "flex items-center gap-2.5 min-w-0",
                                                            span { class: "w-7 h-7 rounded-lg bg-muted text-muted-foreground flex items-center justify-center shrink-0",
                                                                ListIcon { class: "w-4 h-4".to_string() }
                                                            }
                                                            div { class: "min-w-0",
                                                                div { class: "text-sm font-medium flex items-center gap-1.5 truncate",
                                                                    span { class: "truncate", "{list.name}" }
                                                                    if list.has_private_content {
                                                                        span { title: "Includes private members",
                                                                            LockIcon { class: "w-3.5 h-3.5 text-muted-foreground shrink-0".to_string() }
                                                                        }
                                                                    }
                                                                }
                                                                div { class: "text-xs text-muted-foreground", "{display_count} members" }
                                                            }
                                                        }
                                                        if is_selected {
                                                            CheckIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    // Reactive Relay Feeds + Relay Sets + validated wss:// quick-jump
                                    {
                                        let favorite_relays = {
                                            let relays = relay::nip65::FAVORITE_RELAYS.read().clone();
                                            if relays.is_empty() {
                                                relay::nip65::default_favorite_relays()
                                            } else {
                                                relays
                                            }
                                        };
                                        let rlists = relay_lists.read().clone();
                                        rsx! {
                                            div { class: "my-1.5 border-t border-border/70" }
                                            div { class: "px-3.5 pt-1 pb-1 text-[11px] font-semibold text-muted-foreground uppercase tracking-wider",
                                                "{tr(\"feed.relay_feeds\")}"
                                            }
                                            for url in &favorite_relays {
                                                {
                                                    let url_for_click = url.clone();
                                                    let is_selected = matches!(
                                                        &active_feed,
                                                        FeedType::RelayFeed { url: u, .. } if u == url
                                                    );
                                                    let domain = url
                                                        .trim_start_matches("wss://")
                                                        .trim_start_matches("ws://")
                                                        .trim_end_matches('/')
                                                        .to_string();
                                                    rsx! {
                                                        button {
                                                            key: "fav-{url}",
                                                            r#type: "button",
                                                            role: "menuitem",
                                                            class: "w-full px-3.5 py-2 text-left hover:bg-accent transition flex items-center justify-between gap-2 cursor-pointer",
                                                            onclick: move |_| {
                                                                feed_type.set(FeedType::RelayFeed {
                                                                    url: url_for_click.clone(),
                                                                    name: domain.clone(),
                                                                });
                                                                show_dropdown.set(false);
                                                            },
                                                            div { class: "flex items-center gap-2.5 min-w-0",
                                                                span { class: "w-7 h-7 rounded-lg bg-muted text-muted-foreground flex items-center justify-center shrink-0",
                                                                    RadioIcon { class: "w-4 h-4".to_string() }
                                                                }
                                                                div { class: "min-w-0",
                                                                    div { class: "text-sm font-medium truncate", "{domain}" }
                                                                    div { class: "text-[11px] text-muted-foreground truncate", "{url}" }
                                                                }
                                                            }
                                                            if is_selected {
                                                                CheckIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            for list in rlists.iter() {
                                                {
                                                    let list_relay_urls: Vec<String> = list
                                                        .tags
                                                        .iter()
                                                        .filter_map(|tag| {
                                                            let s = tag.as_slice();
                                                            if s.first().map(|v| v.as_str()) == Some("relay") {
                                                                s.get(1).and_then(|v| normalize_relay_url(v))
                                                            } else {
                                                                None
                                                            }
                                                        })
                                                        .collect();
                                                    let list_name_for_set = list.name.clone();
                                                    let is_selected = matches!(
                                                        &active_feed,
                                                        FeedType::RelaySetFeed { name, urls }
                                                        if name == &list.name && urls == &list_relay_urls
                                                    );
                                                    let relay_count = list_relay_urls.len();
                                                    rsx! {
                                                        button {
                                                            key: "rlist-{list.id}",
                                                            r#type: "button",
                                                            role: "menuitem",
                                                            disabled: list_relay_urls.is_empty(),
                                                            class: "w-full px-3.5 py-2 text-left hover:bg-accent transition flex items-center justify-between gap-2 disabled:opacity-50 cursor-pointer",
                                                            onclick: move |_| {
                                                                if !list_relay_urls.is_empty() {
                                                                    feed_type.set(FeedType::RelaySetFeed {
                                                                        name: list_name_for_set.clone(),
                                                                        urls: list_relay_urls.clone(),
                                                                    });
                                                                    show_dropdown.set(false);
                                                                }
                                                            },
                                                            div { class: "flex items-center gap-2.5 min-w-0",
                                                                span { class: "w-7 h-7 rounded-lg bg-muted text-muted-foreground flex items-center justify-center shrink-0",
                                                                    RadioIcon { class: "w-4 h-4".to_string() }
                                                                }
                                                                div { class: "min-w-0",
                                                                    div { class: "text-sm font-medium truncate", "{list.name}" }
                                                                    div { class: "text-xs text-muted-foreground", "{relay_count} relays" }
                                                                }
                                                            }
                                                            if is_selected {
                                                                CheckIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            div { class: "mt-1.5 pt-2 px-3 pb-1 border-t border-border/70 space-y-1.5",
                                                div { class: "flex gap-1.5",
                                                    input {
                                                        class: "flex-1 min-w-0 text-xs font-mono px-2.5 py-1.5 bg-muted/70 border border-border rounded-lg focus:outline-none focus:ring-1 focus:ring-primary",
                                                        r#type: "text",
                                                        placeholder: "wss://relay.example.com",
                                                        value: "{relay_url_input}",
                                                        oninput: move |e| {
                                                            relay_url_input.set(e.value());
                                                            relay_input_error.set(None);
                                                        },
                                                        onkeydown: move |e: KeyboardEvent| {
                                                            if e.key() == Key::Enter {
                                                                e.prevent_default();
                                                                submit_relay_jump();
                                                            }
                                                        },
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        disabled: normalize_relay_url(&relay_url_input.read()).is_none(),
                                                        class: "px-3 py-1.5 text-xs font-semibold bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 disabled:opacity-50 transition shrink-0 cursor-pointer",
                                                        onclick: move |_| submit_relay_jump(),
                                                        "{tr(\"feed.go\")}"
                                                    }
                                                }
                                                if let Some(ref err) = *relay_input_error.read() {
                                                    p { class: "text-[11px] text-destructive px-0.5", "{err}" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        h2 { class: "text-lg font-bold", "{tr(\"nav.home\")}" }
                    }
                }

                // Right cluster: PublishQueueIndicator (mobile), Edit Custom Feed or Content Filter, Refresh
                if is_authenticated {
                    div { class: "flex items-center gap-1 shrink-0",
                        div { class: "lg:hidden",
                            PublishQueueIndicator {}
                        }
                        if let FeedType::Custom(ref def) = active_feed {
                            if let Some(on_edit) = on_edit_custom_feed {
                                {
                                    let def_for_edit = (**def).clone();
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            class: "inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-lg border border-border hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                            title: "Edit this custom feed",
                                            aria_label: "Edit custom feed",
                                            onclick: move |_| on_edit.call(def_for_edit.clone()),
                                            EditIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                                            span { class: "hidden sm:inline", "{tr(\"common.edit\")}" }
                                        }
                                    }
                                }
                            }
                        } else {
                            div { class: "relative",
                                button {
                                    r#type: "button",
                                    class: "relative p-2 hover:bg-accent rounded-lg text-muted-foreground hover:text-foreground transition cursor-pointer flex items-center justify-center",
                                    aria_label: "Home feed content types",
                                    aria_expanded: *show_content_settings.read(),
                                    aria_haspopup: "dialog",
                                    title: "Feed content settings",
                                    onclick: move |_| {
                                        let next = !*show_content_settings.peek();
                                        show_dropdown.set(false);
                                        show_content_settings.set(next);
                                    },
                                    FilterIcon { class: "w-5 h-5".to_string() }
                                    if filter_badge_count > 0 {
                                        span { class: "absolute -top-0.5 -right-0.5 min-w-[16px] h-4 px-1 rounded-full bg-blue-600 text-white text-[10px] font-bold flex items-center justify-center",
                                            "+{filter_badge_count}"
                                        }
                                    }
                                }
                                if *show_content_settings.read() {
                                    PopoverBackdrop {
                                        z_class: "z-30".to_string(),
                                        on_close: move |_| show_content_settings.set(false),
                                    }
                                    div { class: "absolute top-full right-0 mt-2 w-72 max-h-[75vh] overflow-y-auto scrollbar-styled bg-card border border-border rounded-2xl shadow-xl p-3 z-40 space-y-3",
                                        div { class: "flex items-center justify-between",
                                            div {
                                                h3 { class: "text-sm font-semibold", "Home Feed Content" }
                                                p { class: "text-xs text-muted-foreground", "Choose which event types appear" }
                                            }
                                            if !content_types.is_default() {
                                                button {
                                                    r#type: "button",
                                                    class: "text-xs font-medium text-primary hover:underline cursor-pointer",
                                                    onclick: move |_| {
                                                        spawn(async move {
                                                            settings_store::update_home_feed_settings(|hf| {
                                                                hf.content_types = HomeContentTypes::default();
                                                            })
                                                            .await;
                                                        });
                                                    },
                                                    "Reset"
                                                }
                                            }
                                        }
                                        if supports_wot {
                                            div { class: "space-y-1.5 border-t border-border pt-2",
                                                div { class: "text-[11px] font-semibold uppercase tracking-wide text-muted-foreground flex items-center gap-1.5",
                                                    ShieldIcon { class: "w-3.5 h-3.5 text-emerald-500".to_string() }
                                                    span { "Trust Filter" }
                                                }
                                                ContentTypeToggleRow {
                                                    label: "Web of Trust only",
                                                    desc: wot_toggle_desc,
                                                    checked: wot_only,
                                                    on_toggle: move |v| {
                                                        open_feed_wot_only.set(v);
                                                    },
                                                }
                                            }
                                        }
                                        div { class: "space-y-1.5 border-t border-border pt-2",
                                            div { class: "text-[11px] font-semibold uppercase tracking-wide text-muted-foreground", "Core" }
                                            ContentTypeToggleRow {
                                                label: "Notes",
                                                desc: "Short text posts (kind 1)",
                                                checked: content_types.notes,
                                                on_toggle: move |v| {
                                                    spawn(async move {
                                                        settings_store::update_home_feed_settings(|hf| hf.content_types.notes = v).await;
                                                    });
                                                },
                                            }
                                            ContentTypeToggleRow {
                                                label: "Reposts",
                                                desc: "Boosted posts (kind 6 / 16)",
                                                checked: content_types.reposts,
                                                on_toggle: move |v| {
                                                    spawn(async move {
                                                        settings_store::update_home_feed_settings(|hf| hf.content_types.reposts = v).await;
                                                    });
                                                },
                                            }
                                            ContentTypeToggleRow {
                                                label: "Topic Posts",
                                                desc: "NIP-73 topic roots (kind 1111)",
                                                checked: content_types.topic_posts,
                                                on_toggle: move |v| {
                                                    spawn(async move {
                                                        settings_store::update_home_feed_settings(|hf| hf.content_types.topic_posts = v).await;
                                                    });
                                                },
                                            }
                                        }
                                        div { class: "space-y-1.5 border-t border-border pt-2",
                                            div { class: "text-[11px] font-semibold uppercase tracking-wide text-muted-foreground", "Media" }
                                            ContentTypeToggleRow {
                                                label: "Photos",
                                                desc: "NIP-68 picture posts",
                                                checked: content_types.photos,
                                                on_toggle: move |v| {
                                                    spawn(async move {
                                                        settings_store::update_home_feed_settings(|hf| hf.content_types.photos = v).await;
                                                    });
                                                },
                                            }
                                            ContentTypeToggleRow {
                                                label: "Videos",
                                                desc: "Landscape videos",
                                                checked: content_types.videos,
                                                on_toggle: move |v| {
                                                    spawn(async move {
                                                        settings_store::update_home_feed_settings(|hf| hf.content_types.videos = v).await;
                                                    });
                                                },
                                            }
                                            ContentTypeToggleRow {
                                                label: "Shorts",
                                                desc: "Vertical short videos",
                                                checked: content_types.shorts,
                                                on_toggle: move |v| {
                                                    spawn(async move {
                                                        settings_store::update_home_feed_settings(|hf| hf.content_types.shorts = v).await;
                                                    });
                                                },
                                            }
                                            ContentTypeToggleRow {
                                                label: "Voice Messages",
                                                desc: "Audio voice notes",
                                                checked: content_types.voice,
                                                on_toggle: move |v| {
                                                    spawn(async move {
                                                        settings_store::update_home_feed_settings(|hf| hf.content_types.voice = v).await;
                                                    });
                                                },
                                            }
                                        }
                                        div { class: "space-y-1.5 border-t border-border pt-2",
                                            div { class: "text-[11px] font-semibold uppercase tracking-wide text-muted-foreground", "Long-form & Interactive" }
                                            ContentTypeToggleRow {
                                                label: "Articles",
                                                desc: "Long-form posts (NIP-23)",
                                                checked: content_types.articles,
                                                on_toggle: move |v| {
                                                    spawn(async move {
                                                        settings_store::update_home_feed_settings(|hf| hf.content_types.articles = v).await;
                                                    });
                                                },
                                            }
                                            ContentTypeToggleRow {
                                                label: "Polls",
                                                desc: "NIP-88 & zap polls",
                                                checked: content_types.polls,
                                                on_toggle: move |v| {
                                                    spawn(async move {
                                                        settings_store::update_home_feed_settings(|hf| hf.content_types.polls = v).await;
                                                    });
                                                },
                                            }
                                            ContentTypeToggleRow {
                                                label: "Highlights",
                                                desc: "NIP-84 saved quotes",
                                                checked: content_types.highlights,
                                                on_toggle: move |v| {
                                                    spawn(async move {
                                                        settings_store::update_home_feed_settings(|hf| hf.content_types.highlights = v).await;
                                                    });
                                                },
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        button {
                            r#type: "button",
                            class: "p-2 hover:bg-accent rounded-lg text-muted-foreground hover:text-foreground transition disabled:opacity-50 cursor-pointer",
                            disabled: feed_loading,
                            onclick: move |_| on_refresh.call(()),
                            aria_label: "{refresh_label}",
                            title: "{refresh_label}",
                            RefreshIcon {
                                class: if feed_loading {
                                    "w-5 h-5 animate-spin".to_string()
                                } else {
                                    "w-5 h-5".to_string()
                                },
                            }
                        }
                    }
                }
            }

            // Row 2: Custom-feed-first Quick-Switch Tab Rail
            // Dedicated to Following · Replies · [All Pinned Custom Feeds] (+ manage)
            // Global stays inside the header switcher popover to maximize custom-feed room.
            if is_authenticated {
                div { class: "border-t border-border/50 px-3 sm:px-4 h-10 flex items-center gap-1.5 overflow-x-auto scrollbar-hide",
                    QuickRailPill {
                        label: tr("feed.following"),
                        active: active_feed == FeedType::Following,
                        onclick: move |_| feed_type.set(FeedType::Following),
                    }
                    QuickRailPill {
                        label: "Replies".to_string(),
                        active: active_feed == FeedType::FollowingWithReplies,
                        onclick: move |_| feed_type.set(FeedType::FollowingWithReplies),
                    }
                    for custom in pinned_custom_feeds.iter() {
                        {
                            let def_for_click = custom.clone();
                            let is_selected = matches!(
                                &active_feed,
                                FeedType::Custom(d) if d.id == custom.id
                            );
                            let label = if custom.icon.trim().is_empty() {
                                custom.name.clone()
                            } else {
                                format!("{} {}", custom.icon, custom.name)
                            };
                            rsx! {
                                QuickRailPill {
                                    key: "rail-cf-{custom.id}",
                                    label,
                                    active: is_selected,
                                    onclick: move |_| feed_type.set(FeedType::Custom(Box::new(def_for_click.clone()))),
                                }
                            }
                        }
                    }
                    if supports_wot {
                        crate::components::WotTogglePill {
                            active: wot_only,
                            extra_class: "ml-auto".to_string(),
                            on_toggle: move |_| {
                                let next = !*open_feed_wot_only.peek();
                                open_feed_wot_only.set(next);
                            },
                        }
                    }
                    if let Some(on_manage) = on_manage_custom_feeds {
                        button {
                            r#type: "button",
                            title: "Create or manage custom feeds",
                            aria_label: "Manage custom feeds",
                            class: if supports_wot {
                                "inline-flex items-center justify-center w-7 h-7 rounded-full border border-dashed border-border text-muted-foreground hover:text-foreground hover:bg-accent transition shrink-0 cursor-pointer"
                            } else {
                                "inline-flex items-center justify-center w-7 h-7 rounded-full border border-dashed border-border text-muted-foreground hover:text-foreground hover:bg-accent transition shrink-0 cursor-pointer ml-auto"
                            },
                            onclick: move |_| on_manage.call(()),
                            PlusIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }
                }
            }
        }
    }
}

fn render_active_feed_icon(feed_type: &FeedType) -> Element {
    match feed_type {
        FeedType::Following => rsx! { UsersIcon { class: "w-4 h-4 text-primary shrink-0".to_string() } },
        FeedType::FollowingWithReplies => rsx! { MessageCircleIcon { class: "w-4 h-4 text-primary shrink-0".to_string() } },
        FeedType::Global => rsx! { GlobeIcon { class: "w-4 h-4 text-primary shrink-0".to_string() } },
        FeedType::PeopleList(_) => rsx! { ListIcon { class: "w-4 h-4 text-primary shrink-0".to_string() } },
        FeedType::RelayFeed { .. } | FeedType::RelaySetFeed { .. } => {
            rsx! { RadioIcon { class: "w-4 h-4 text-primary shrink-0".to_string() } }
        }
        FeedType::Custom(def) if def.is_dvm_only() => {
            rsx! { CpuIcon { class: "w-4 h-4 text-primary shrink-0".to_string() } }
        }
        FeedType::Custom(_) => rsx! { SparklesIcon { class: "w-4 h-4 text-primary shrink-0".to_string() } },
    }
}

fn open_or_pin_dvm(
    mut feed_type: Signal<FeedType>,
    mut show_dropdown: Signal<bool>,
    pubkey_hex: String,
    d_tag: Option<String>,
    name: String,
    relays: Vec<String>,
    pin: bool,
) {
    let existing_feeds = SETTINGS.resolve().home_feed().peek().custom_feeds.clone();
    if let Some(existing) = existing_feeds.iter().find(|f| {
        f.is_dvm_only()
            && f.sources.iter().any(|s| {
                matches!(
                    s,
                    FeedSource::Dvm { pubkey, d_tag: dt, .. }
                    if pubkey.eq_ignore_ascii_case(&pubkey_hex) && dt == &d_tag
                )
            })
    }) {
        let mut updated = existing.clone();
        if pin && !updated.pinned_to_home {
            updated.pinned_to_home = true;
            let to_save = updated.clone();
            spawn(async move {
                settings_store::update_home_feed_settings(move |hf| {
                    upsert_custom_feed(&mut hf.custom_feeds, to_save);
                })
                .await;
            });
        }
        feed_type.set(FeedType::Custom(Box::new(updated)));
        show_dropdown.set(false);
        return;
    }
    let existing_ids: Vec<String> = existing_feeds.iter().map(|f| f.id.clone()).collect();
    let def = build_dvm_feed_definition(
        pubkey_hex,
        d_tag,
        name,
        relays,
        &existing_ids,
        crate::platform::timestamp::now_secs(),
    );
    if pin {
        let to_save = def.clone();
        spawn(async move {
            settings_store::update_home_feed_settings(move |hf| {
                upsert_custom_feed(&mut hf.custom_feeds, to_save);
            })
            .await;
        });
    }
    feed_type.set(FeedType::Custom(Box::new(def)));
    show_dropdown.set(false);
}

#[component]
fn QuickRailPill(
    label: String,
    active: bool,
    onclick: EventHandler<MouseEvent>,
) -> Element {
    rsx! {
        button {
            r#type: "button",
            class: if active {
                "px-3 py-1 rounded-full text-xs font-semibold bg-primary/15 text-primary transition shrink-0 cursor-pointer"
            } else {
                "px-3 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent/70 transition shrink-0 cursor-pointer"
            },
            onclick,
            "{label}"
        }
    }
}

#[component]
fn ContentTypeToggleRow(
    label: &'static str,
    desc: &'static str,
    checked: bool,
    on_toggle: EventHandler<bool>,
) -> Element {
    rsx! {
        label { class: "flex items-center justify-between gap-2 px-1.5 py-1 rounded-md hover:bg-accent/60 cursor-pointer",
            div { class: "min-w-0",
                div { class: "text-sm font-medium leading-tight", "{label}" }
                div { class: "text-[11px] text-muted-foreground leading-tight", "{desc}" }
            }
            input {
                r#type: "checkbox",
                class: "h-4 w-4 rounded border-border accent-primary cursor-pointer shrink-0",
                checked,
                onchange: move |evt| on_toggle.call(evt.checked()),
            }
        }
    }
}
