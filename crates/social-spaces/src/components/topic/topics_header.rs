//! Unified Topics `52px` Frosted Header, Responsive Board Switcher Popover, and Catalog Tile.
use crate::components::icons::{
    ChevronDownIcon, CompassIcon, GridIcon, HashIcon, ListIcon, PlusIcon, ShieldIcon,
    SparklesIcon, XIcon,
};
use crate::components::{PopoverBackdrop, PublishQueueIndicator};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::stores::topic_store::{
    get_subscribed_topic_names, snapshot_discovered_topics, TopicPost, TopicThreadSummary,
};
use crate::utils::format::format_relative_time_or;
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BoardViewMode {
    #[default]
    Board,
    Catalog,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TopicTrustFilter {
    #[default]
    All,
    WotOnly,
    WotPlusAnonPow,
}

impl TopicTrustFilter {
    pub const fn label(&self) -> &'static str {
        match self {
            Self::All => "All",
            Self::WotOnly => "WoT",
            Self::WotPlusAnonPow => "WoT + Anon (PoW)",
        }
    }

    pub fn allows(&self, pubkey_hex: &str, pow_bits: u8) -> bool {
        match self {
            Self::All => true,
            Self::WotOnly => crate::stores::social::wot_store::is_known_or_trusted(pubkey_hex),
            Self::WotPlusAnonPow => {
                crate::stores::social::wot_store::is_known_or_trusted(pubkey_hex)
                    || pow_bits >= nostrblue_protocol::topics::DEFAULT_ANON_POW_BITS
            }
        }
    }
}

/// Unified `52px` frosted header for `/topics` and `/topics/t/:topic` with responsive Board Switcher Popover.
#[component]
pub fn TopicsHeader(
    /// Currently active board slug (e.g., `Some("bitcoin")`), or `None` on `/topics` index.
    #[props(default)]
    active_topic: Option<String>,
    #[props(default)]
    view_mode: Option<Signal<BoardViewMode>>,
    #[props(default)]
    trust_filter: Option<Signal<TopicTrustFilter>>,
) -> Element {
    let nav = navigator();
    let mut switcher_open = use_signal(|| false);
    let mut jump_input = use_signal(String::new);

    let subscribed = get_subscribed_topic_names();
    let trending = snapshot_discovered_topics(12);
    let current_label = active_topic
        .as_ref()
        .map(|t| format!("#{t}"))
        .unwrap_or_else(|| "All Boards".to_string());

    rsx! {
        header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top",
            div { class: "max-w-6xl mx-auto h-[52px] px-3 sm:px-5 flex items-center justify-between gap-2",
                div { class: "flex items-center gap-2 min-w-0",
                    MobileMenuAvatarTrigger {}
                    div { class: "relative",
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-full bg-muted/80 hover:bg-accent text-sm font-bold text-foreground transition cursor-pointer max-w-48 sm:max-w-64",
                            onclick: move |_| switcher_open.toggle(),
                            title: "Switch board or jump to any #topic",
                            HashIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                            span { class: "truncate", "{current_label}" }
                            ChevronDownIcon { class: "w-3.5 h-3.5 text-muted-foreground shrink-0".to_string() }
                        }

                        if *switcher_open.read() {
                            PopoverBackdrop { on_close: move |_| switcher_open.set(false) }
                            div { class: "absolute left-0 top-full mt-2 w-72 sm:w-80 rounded-2xl border border-border bg-background shadow-xl p-3.5 z-50 space-y-3",
                                div { class: "flex items-center justify-between",
                                    span { class: "text-xs font-bold uppercase tracking-wide text-muted-foreground",
                                        "Board Switcher"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "p-1 rounded-full hover:bg-accent text-muted-foreground cursor-pointer",
                                        onclick: move |_| switcher_open.set(false),
                                        XIcon { class: "w-3.5 h-3.5".to_string() }
                                    }
                                }
                                form {
                                    class: "flex gap-1.5",
                                    onsubmit: move |e| {
                                        e.prevent_default();
                                        let raw = jump_input.read().trim().trim_start_matches('#').to_ascii_lowercase();
                                        let slug: String = raw
                                            .chars()
                                            .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' })
                                            .collect::<String>()
                                            .trim_matches('-')
                                            .to_string();
                                        if !slug.is_empty() {
                                            jump_input.set(String::new());
                                            switcher_open.set(false);
                                            nav.push(crate::route_paths::topic_feed(&(slug)));
                                        }
                                    },
                                    input {
                                        class: "flex-1 px-2.5 py-1.5 text-xs rounded-lg border border-border bg-muted/40",
                                        r#type: "text",
                                        placeholder: "Jump to #board (e.g. bitcoin, rust)…",
                                        value: "{jump_input}",
                                        oninput: move |e| jump_input.set(e.value()),
                                    }
                                    button {
                                        r#type: "submit",
                                        class: "px-3 py-1.5 rounded-lg text-xs font-semibold bg-primary text-primary-foreground cursor-pointer",
                                        "Go"
                                    }
                                }
                                div { class: "flex flex-wrap gap-1.5 border-b border-border/60 pb-2.5 text-xs",
                                    Link {
                                        to: crate::route_paths::topics_home(),
                                        onclick: move |_| switcher_open.set(false),
                                        class: "px-2.5 py-1 rounded-full bg-muted hover:bg-accent font-medium",
                                        "All Boards"
                                    }
                                    Link {
                                        to: crate::route_paths::topics_popular(),
                                        onclick: move |_| switcher_open.set(false),
                                        class: "px-2.5 py-1 rounded-full bg-muted hover:bg-accent font-medium",
                                        "Popular"
                                    }
                                    Link {
                                        to: crate::route_paths::topic_discover(),
                                        onclick: move |_| switcher_open.set(false),
                                        class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-muted hover:bg-accent font-medium",
                                        CompassIcon { class: "w-3 h-3 text-primary".to_string() }
                                        {tr("spaces.discover")}
                                    }
                                }
                                if !subscribed.is_empty() {
                                    div { class: "space-y-1.5",
                                        p { class: "text-[11px] font-semibold text-muted-foreground", "Subscribed" }
                                        div { class: "flex flex-wrap gap-1.5 max-h-28 overflow-y-auto scrollbar-styled",
                                            for name in subscribed.iter() {
                                                Link {
                                                    key: "sw-sub-{name}",
                                                    to: crate::route_paths::topic_feed(&(name.clone())),
                                                    onclick: move |_| switcher_open.set(false),
                                                    class: "px-2.5 py-1 rounded-full text-xs bg-primary/10 text-primary hover:bg-primary/20 font-medium",
                                                    "#{name}"
                                                }
                                            }
                                        }
                                    }
                                }
                                if !trending.is_empty() {
                                    div { class: "space-y-1.5",
                                        p { class: "text-[11px] font-semibold text-muted-foreground", "Active Boards" }
                                        div { class: "flex flex-wrap gap-1.5 max-h-36 overflow-y-auto scrollbar-styled",
                                            for info in trending.iter() {
                                                Link {
                                                    key: "sw-tr-{info.name}",
                                                    to: crate::route_paths::topic_feed(&(info.name.clone())),
                                                    onclick: move |_| switcher_open.set(false),
                                                    class: "px-2.5 py-1 rounded-full text-xs bg-muted hover:bg-accent text-foreground",
                                                    "#{info.name}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                div { class: "flex items-center gap-1.5 shrink-0",
                    // WoT / Anon PoW trust filter cycle pill
                    if let Some(mut tf_sig) = trust_filter {
                        {
                            let cur = *tf_sig.read();
                            let next = match cur {
                                TopicTrustFilter::All => TopicTrustFilter::WotPlusAnonPow,
                                TopicTrustFilter::WotPlusAnonPow => TopicTrustFilter::WotOnly,
                                TopicTrustFilter::WotOnly => TopicTrustFilter::All,
                            };
                            rsx! {
                                button {
                                    r#type: "button",
                                    class: if cur != TopicTrustFilter::All {
                                        "hidden sm:inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full text-xs font-semibold bg-primary/15 text-primary border border-primary/30 transition cursor-pointer"
                                    } else {
                                        "hidden sm:inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full text-xs font-medium border border-border text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                                    },
                                    title: "Cycle spam/trust filter: All → WoT + Anon (PoW) → WoT only",
                                    onclick: move |_| tf_sig.set(next),
                                    ShieldIcon { class: "w-3.5 h-3.5".to_string() }
                                    "{cur.label()}"
                                }
                            }
                        }
                    }

                    // Board | Catalog mode toggle
                    if let Some(mut vm_sig) = view_mode {
                        {
                            let mode = *vm_sig.read();
                            rsx! {
                                div { class: "inline-flex items-center rounded-full bg-muted/80 p-0.5",
                                    button {
                                        r#type: "button",
                                        class: if mode == BoardViewMode::Board {
                                            "p-1.5 rounded-full bg-background text-foreground shadow-xs cursor-pointer"
                                        } else {
                                            "p-1.5 rounded-full text-muted-foreground hover:text-foreground cursor-pointer"
                                        },
                                        title: "Board View",
                                        onclick: move |_| vm_sig.set(BoardViewMode::Board),
                                        ListIcon { class: "w-3.5 h-3.5".to_string() }
                                    }
                                    button {
                                        r#type: "button",
                                        class: if mode == BoardViewMode::Catalog {
                                            "p-1.5 rounded-full bg-background text-foreground shadow-xs cursor-pointer"
                                        } else {
                                            "p-1.5 rounded-full text-muted-foreground hover:text-foreground cursor-pointer"
                                        },
                                        title: "Catalog View",
                                        onclick: move |_| vm_sig.set(BoardViewMode::Catalog),
                                        GridIcon { class: "w-3.5 h-3.5".to_string() }
                                    }
                                }
                            }
                        }
                    }

                    Link {
                        to: crate::route_paths::topic_new_post(),
                        class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition",
                        PlusIcon { class: "w-3.5 h-3.5".to_string() }
                        span { class: "hidden sm:inline", "New Thread" }
                    }
                    PublishQueueIndicator {}
                }
            }
        }
    }
}

/// Compact imageboard-style Catalog grid card for scanning active threads at a glance.
#[component]
pub fn TopicCatalogCard(
    post: TopicPost,
    #[props(default)] summary: Option<TopicThreadSummary>,
    #[props(default = false)] show_topic_badge: bool,
) -> Element {
    let visibility =
        crate::stores::social::content_policy::use_event_visibility(post.event.clone());
    if crate::stores::social::content_policy::is_hidden(&visibility.read()) {
        return rsx! {};
    }
    let sum = summary.unwrap_or_default();
    let img = sum
        .preview_image
        .clone()
        .filter(|u| crate::utils::validation::is_valid_http_url(u))
        .or_else(|| nostrblue_protocol::topics::extract_first_image_url(&post.event));
    let short_id = nostrblue_protocol::topics::short_post_id(&post.id);
    let bump_ts = sum.last_bump_at.max(post.created_at);
    let post_nevent = crate::utils::nips::nip19_urls::note_route_id(&post.id, Some(&post.pubkey));

    let snippet: String = post
        .content
        .split_whitespace()
        .filter(|w| !w.starts_with("http://") && !w.starts_with("https://"))
        .collect::<Vec<_>>()
        .join(" ");

    rsx! {
        Link {
            to: crate::route_paths::topic_post_detail(&(post.topic.clone()), &(post_nevent)),
            class: "group rounded-2xl border border-border/80 bg-card overflow-hidden hover:border-primary/50 hover:shadow-md transition flex flex-col",
            div { class: "relative h-32 w-full bg-muted overflow-hidden",
                if let Some(ref src) = img {
                    img {
                        src: "{src}",
                        alt: "",
                        loading: "lazy",
                        class: "w-full h-full object-cover group-hover:scale-105 transition-transform duration-300",
                    }
                } else {
                    div { class: "w-full h-full bg-gradient-to-br from-primary/10 via-muted to-accent/25 flex flex-col items-center justify-center p-3 text-center",
                        span { class: "font-mono text-xs font-bold text-primary/70", ">>{short_id}" }
                        span { class: "text-[11px] text-muted-foreground mt-0.5", "#{post.topic}" }
                    }
                }
                if post.pow_bits >= nostrblue_protocol::topics::DEFAULT_ANON_POW_BITS {
                    span { class: "absolute top-2 right-2 inline-flex items-center gap-0.5 px-1.5 py-0.5 rounded-full bg-black/65 backdrop-blur-xs text-[10px] font-mono font-semibold text-amber-300",
                        SparklesIcon { class: "w-2.5 h-2.5".to_string() }
                        "{post.pow_bits}b"
                    }
                }
            }
            div { class: "p-3 flex-1 flex flex-col gap-1.5",
                div { class: "flex items-center justify-between gap-1 text-[10px] font-mono text-muted-foreground",
                    span {
                        "R: {sum.reply_count} / I: {sum.image_count}"
                    }
                    span { "{format_relative_time_or(bump_ts, \"now\")}" }
                }
                if let Some(ref subj) = post.subject {
                    h3 { class: "text-xs font-bold text-foreground line-clamp-1 group-hover:text-primary transition-colors",
                        "{subj}"
                    }
                }
                p { class: "text-xs text-muted-foreground line-clamp-3 leading-snug",
                    "{snippet}"
                }
                if show_topic_badge {
                    div { class: "pt-1 mt-auto flex items-center justify-between text-[10px]",
                        span { class: "px-2 py-0.5 rounded-full bg-primary/10 text-primary font-semibold",
                            "#{post.topic}"
                        }
                        if post.wire_kind == nostrblue_protocol::topics::KIND_NIP7D_THREAD {
                            span { class: "text-muted-foreground font-mono", "NIP-7D" }
                        }
                    }
                }
            }
        }
    }
}
