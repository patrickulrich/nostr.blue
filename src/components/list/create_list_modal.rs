//! Create List Modal (Option A Hybrid)
//!
//! Creates new lists across NIP-51 named sets, `kind 30029` Shareable Mute Sets,
//! and optional NBIP-04 Stealth Encrypted Lists (`kind 30078`).
use crate::components::icons::{
    BookmarkIcon, GlobeIcon, HashIcon, LayersIcon, LockIcon, ShieldIcon, UsersIcon, XIcon,
};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
use crate::stores::social::lists_store::{
    create_list_hybrid, publish_mute_set, ListPrivacyMode,
};
use dioxus::prelude::*;
use nostrblue_protocol::list_kinds::{
    INTEREST_SET, KIND_MUTE_SET, NAMED_BOOKMARKS, NAMED_CURATIONS, NAMED_PEOPLE, NAMED_RELAYS,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CreatableListKind {
    People,
    Interests,
    Bookmarks,
    Curations,
    Relays,
    MuteSet,
}

impl CreatableListKind {
    const ALL: &'static [Self] = &[
        Self::People,
        Self::Interests,
        Self::Bookmarks,
        Self::Curations,
        Self::Relays,
        Self::MuteSet,
    ];

    const fn kind(self) -> u16 {
        match self {
            Self::People => NAMED_PEOPLE,
            Self::Interests => INTEREST_SET,
            Self::Bookmarks => NAMED_BOOKMARKS,
            Self::Curations => NAMED_CURATIONS,
            Self::Relays => NAMED_RELAYS,
            Self::MuteSet => KIND_MUTE_SET,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::People => "People List",
            Self::Interests => "Interest Set",
            Self::Bookmarks => "Bookmark Set",
            Self::Curations => "Curation Set",
            Self::Relays => "Relay Set",
            Self::MuteSet => "Mute Set (30029)",
        }
    }

    const fn description(self) -> &'static str {
        match self {
            Self::People => "Organize contacts into circles & feeds",
            Self::Interests => "Group hashtags for topic discovery",
            Self::Bookmarks => "Collect notes, articles, and links",
            Self::Curations => "Curate shareable article or recipe packs",
            Self::Relays => "Save relay bundles for custom feeds",
            Self::MuteSet => "Shareable hidden-words filter pack",
        }
    }

    const fn supports_privacy(self) -> bool {
        !matches!(self, Self::MuteSet)
    }
}

#[derive(Props, Clone, PartialEq)]
pub struct CreateListModalProps {
    pub on_close: EventHandler<()>,
    pub on_created: EventHandler<()>,
}

#[component]
pub fn CreateListModal(props: CreateListModalProps) -> Element {
    let open = use_signal(|| true);
    let mut list_kind = use_signal(|| CreatableListKind::People);
    let mut name = use_signal(String::new);
    let mut description = use_signal(String::new);
    let mut initial_words = use_signal(String::new);
    let mut privacy = use_signal(|| ListPrivacyMode::Public);
    let mut loading = use_signal(|| false);
    let mut error_msg = use_signal(|| None::<String>);

    let on_created = props.on_created;

    let handle_create = move |_| {
        if *loading.peek() {
            return;
        }
        let kind_choice = *list_kind.read();
        let name_val = name.read().trim().to_string();
        let desc_val = description.read().trim().to_string();
        let words_val = initial_words.read().clone();
        let privacy_mode = if kind_choice.supports_privacy() {
            *privacy.read()
        } else {
            ListPrivacyMode::Public
        };
        if name_val.is_empty() {
            error_msg.set(Some("Please enter a list name.".to_string()));
            return;
        }
        loading.set(true);
        error_msg.set(None);
        spawn(async move {
            let res = if kind_choice == CreatableListKind::MuteSet {
                let words: Vec<String> = words_val
                    .split([',', '\n'])
                    .map(|w| w.trim().to_string())
                    .filter(|w| !w.is_empty())
                    .collect();
                publish_mute_set(
                    None,
                    name_val,
                    if desc_val.is_empty() { None } else { Some(desc_val) },
                    words,
                    vec![],
                )
                .await
                .map(|_| ())
            } else {
                create_list_hybrid(
                    kind_choice.kind(),
                    name_val,
                    desc_val,
                    privacy_mode,
                    vec![],
                )
                .await
                .map(|_| ())
            };
            match res {
                Ok(_) => {
                    loading.set(false);
                    on_created.call(());
                }
                Err(e) => {
                    error_msg.set(Some(e));
                    loading.set(false);
                }
            }
        });
    };

    let selected_kind = *list_kind.read();
    let selected_privacy = *privacy.read();

    rsx! {
        Modal {
            open,
            size: ModalSize::Lg,
            class: "bg-background p-5 sm:p-6 mx-4 max-h-[90vh] overflow-y-auto scrollbar-styled".to_string(),
            on_close: Some(EventHandler::new(move |_| {
                if !*loading.peek() {
                    props.on_close.call(());
                }
            })),
            div { class: "flex justify-between items-center mb-5",
                DialogTitle { class: "text-lg font-bold", "Create New List" }
                button {
                    r#type: "button",
                    class: "p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent disabled:opacity-50 cursor-pointer",
                    disabled: *loading.read(),
                    onclick: move |_| {
                        if !*loading.peek() {
                            props.on_close.call(());
                        }
                    },
                    XIcon { class: "w-4 h-4".to_string() }
                }
            }

            div { class: "space-y-5",
                // List type grid
                div {
                    label { class: "block text-xs font-semibold uppercase tracking-wide text-muted-foreground mb-2",
                        "List Type"
                    }
                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2.5",
                        for lt in CreatableListKind::ALL.iter().copied() {
                            {
                                let active = selected_kind == lt;
                                rsx! {
                                    button {
                                        key: "{lt.label()}",
                                        r#type: "button",
                                        class: if active {
                                            "p-3 border-2 border-primary rounded-xl text-left bg-primary/5 transition cursor-pointer"
                                        } else {
                                            "p-3 border border-border rounded-xl text-left hover:bg-accent/60 transition cursor-pointer"
                                        },
                                        onclick: move |_| {
                                            list_kind.set(lt);
                                            if !lt.supports_privacy() {
                                                privacy.set(ListPrivacyMode::Public);
                                            }
                                        },
                                        div { class: "flex items-center gap-2 mb-0.5",
                                            match lt {
                                                CreatableListKind::People => rsx! { UsersIcon { class: "w-4 h-4 text-primary shrink-0".to_string() } },
                                                CreatableListKind::Interests => rsx! { HashIcon { class: "w-4 h-4 text-primary shrink-0".to_string() } },
                                                CreatableListKind::Bookmarks => rsx! { BookmarkIcon { class: "w-4 h-4 text-primary shrink-0".to_string() } },
                                                CreatableListKind::Curations => rsx! { LayersIcon { class: "w-4 h-4 text-primary shrink-0".to_string() } },
                                                CreatableListKind::Relays => rsx! { GlobeIcon { class: "w-4 h-4 text-primary shrink-0".to_string() } },
                                                CreatableListKind::MuteSet => rsx! { ShieldIcon { class: "w-4 h-4 text-primary shrink-0".to_string() } },
                                            }
                                            span { class: "font-semibold text-sm", "{lt.label()}" }
                                        }
                                        div { class: "text-xs text-muted-foreground", "{lt.description()}" }
                                    }
                                }
                            }
                        }
                    }
                }

                // Name & Description
                div { class: "space-y-3",
                    div {
                        label { class: "block text-xs font-semibold uppercase tracking-wide text-muted-foreground mb-1.5",
                            "Name"
                        }
                        input {
                            class: "w-full px-3 py-2 text-sm bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                            r#type: "text",
                            placeholder: "e.g., Close Research Circle",
                            maxlength: "100",
                            value: "{name}",
                            oninput: move |e| name.set(e.value()),
                        }
                    }
                    div {
                        label { class: "block text-xs font-semibold uppercase tracking-wide text-muted-foreground mb-1.5",
                            "Description (optional)"
                        }
                        textarea {
                            class: "w-full px-3 py-2 text-sm bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary/50 resize-none",
                            rows: "2",
                            placeholder: "What belongs in this list?",
                            value: "{description}",
                            oninput: move |e| description.set(e.value()),
                        }
                    }
                }

                // Initial muted words when creating a 30029 Mute Set
                if selected_kind == CreatableListKind::MuteSet {
                    div {
                        label { class: "block text-xs font-semibold uppercase tracking-wide text-muted-foreground mb-1.5",
                            "Hidden Words or Phrases (comma or newline separated, min 3 chars)"
                        }
                        textarea {
                            class: "w-full px-3 py-2 text-sm bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary/50 resize-none font-mono",
                            rows: "3",
                            placeholder: "claim-airdrop.xyz, double your sats",
                            value: "{initial_words}",
                            oninput: move |e| initial_words.set(e.value()),
                        }
                    }
                }

                // Option A Hybrid Privacy Selector
                if selected_kind.supports_privacy() {
                    div { class: "space-y-2",
                        label { class: "block text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                            "Privacy Mode"
                        }
                        div { class: "grid grid-cols-1 sm:grid-cols-3 gap-2",
                            for (mode, title, sub) in [
                                (
                                    ListPrivacyMode::Public,
                                    "Public",
                                    "Shareable; visible to everyone on Nostr"
                                ),
                                (
                                    ListPrivacyMode::InteroperablePrivate,
                                    "Private Items",
                                    "NIP-51 interoperable; items NIP-44 encrypted, title public"
                                ),
                                (
                                    ListPrivacyMode::StealthEncrypted,
                                    "Stealth (Hide Name)",
                                    "NBIP-04 kind 30078; hides list name & items on Private Outbox"
                                ),
                            ] {
                                {
                                    let active = selected_privacy == mode;
                                    rsx! {
                                        button {
                                            key: "{title}",
                                            r#type: "button",
                                            class: if active {
                                                "p-3 rounded-xl border-2 border-primary bg-primary/5 text-left transition cursor-pointer"
                                            } else {
                                                "p-3 rounded-xl border border-border hover:bg-accent/50 text-left transition cursor-pointer"
                                            },
                                            onclick: move |_| privacy.set(mode),
                                            div { class: "flex items-center gap-1.5 font-semibold text-xs text-foreground mb-1",
                                                if mode == ListPrivacyMode::Public {
                                                    GlobeIcon { class: "w-3.5 h-3.5 text-primary shrink-0".to_string() }
                                                } else {
                                                    LockIcon { class: "w-3.5 h-3.5 text-primary shrink-0".to_string() }
                                                }
                                                span { "{title}" }
                                            }
                                            p { class: "text-[11px] text-muted-foreground leading-snug", "{sub}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if let Some(ref err) = *error_msg.read() {
                    div { class: "p-3 rounded-lg bg-destructive/10 border border-destructive/20 text-destructive text-xs font-medium",
                        "{err}"
                    }
                }

                div { class: "flex justify-end gap-2 pt-2 border-t border-border/60",
                    button {
                        r#type: "button",
                        class: "px-4 py-2 text-sm text-muted-foreground hover:text-foreground cursor-pointer",
                        disabled: *loading.read(),
                        onclick: move |_| props.on_close.call(()),
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        class: "px-4 py-2 text-sm font-semibold rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                        disabled: *loading.read() || name.read().trim().is_empty(),
                        onclick: handle_create,
                        if *loading.read() { "Creating..." } else { "Create List" }
                    }
                }
            }
        }
    }
}
