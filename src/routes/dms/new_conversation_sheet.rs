//! Multi-protocol "New Conversation" chooser modal launched from `/dms`.
//!
//! Offers one clean entry point into every messaging protocol:
//! - NIP-17 Direct / Group DM (in-place composer inside `/dms`)
//! - Marmot MLS Encrypted Chat / Group (`/marmot/new`)
//! - NIP-29 Relay Group (`/groups/new`)
//! - NIP-28 Public Channel (`/chats/new`)

use crate::components::icons::{GlobeIcon, LockIcon, MailIcon, UsersIcon};
use crate::components::modal::ModalSize;
use crate::components::Modal;
use crate::routes::Route;
use dioxus::prelude::*;

#[component]
pub(super) fn NewConversationSheet(
    on_start_nip17: EventHandler<()>,
    on_close: EventHandler<()>,
) -> Element {
    let nav = use_navigator();
    let open = use_signal(|| true);

    rsx! {
        Modal {
            open,
            title: Some("New Conversation".to_string()),
            size: Some(ModalSize::Md),
            on_close: move |_| on_close.call(()),
            div { class: "p-4 space-y-2.5",
                p { class: "text-xs text-muted-foreground pb-1",
                    "Choose the messaging protocol that fits your conversation."
                }

                // 1. NIP-17 Private DM / Small Group DM
                button {
                    r#type: "button",
                    class: "w-full text-left p-3.5 rounded-2xl border border-border bg-card hover:bg-accent/60 transition flex items-start gap-3.5 cursor-pointer",
                    onclick: move |_| {
                        on_close.call(());
                        on_start_nip17.call(());
                    },
                    div { class: "w-10 h-10 rounded-xl bg-blue-500/12 text-blue-500 flex items-center justify-center shrink-0",
                        MailIcon { class: "w-5 h-5".to_string() }
                    }
                    div { class: "min-w-0 flex-1",
                        div { class: "flex items-center gap-2",
                            span { class: "text-sm font-semibold text-foreground",
                                "Direct Message (NIP-17)"
                            }
                            span { class: "px-1.5 py-0.5 rounded-full bg-blue-500/12 text-blue-600 dark:text-blue-400 text-[10px] font-semibold",
                                "Gift-wrapped"
                            }
                        }
                        p { class: "text-xs text-muted-foreground mt-0.5",
                            "Private 1:1 or small-group chat compatible with standard Nostr DM clients."
                        }
                    }
                }

                // 2. Marmot MLS Encrypted Chat / Group
                button {
                    r#type: "button",
                    class: "w-full text-left p-3.5 rounded-2xl border border-emerald-500/30 bg-emerald-500/5 hover:bg-emerald-500/10 transition flex items-start gap-3.5 cursor-pointer",
                    onclick: move |_| {
                        on_close.call(());
                        nav.push(Route::MarmotNew {});
                    },
                    div { class: "w-10 h-10 rounded-xl bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 flex items-center justify-center shrink-0",
                        LockIcon { class: "w-5 h-5".to_string() }
                    }
                    div { class: "min-w-0 flex-1",
                        div { class: "flex items-center gap-2",
                            span { class: "text-sm font-semibold text-foreground",
                                "Marmot Encrypted Chat / Group"
                            }
                            span { class: "px-1.5 py-0.5 rounded-full bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 text-[10px] font-semibold",
                                if *nostrblue_core::lifecycle::MARMOT_OPTED_IN.read() {
                                    "MLS · PQ"
                                } else {
                                    "Opt-in · MLS"
                                }
                            }
                        }
                        p { class: "text-xs text-muted-foreground mt-0.5",
                            "Forward-secret, post-quantum-capable group & 1:1 chats with disappearing timers and encrypted media."
                        }
                    }
                }

                // 3. NIP-29 Relay-Hosted Group
                button {
                    r#type: "button",
                    class: "w-full text-left p-3.5 rounded-2xl border border-border bg-card hover:bg-accent/60 transition flex items-start gap-3.5 cursor-pointer",
                    onclick: move |_| {
                        on_close.call(());
                        nav.push(Route::GroupNew {
                            relay: None,
                            parent: None,
                        });
                    },
                    div { class: "w-10 h-10 rounded-xl bg-sky-500/12 text-sky-500 flex items-center justify-center shrink-0",
                        UsersIcon { class: "w-5 h-5".to_string() }
                    }
                    div { class: "min-w-0 flex-1",
                        div { class: "flex items-center gap-2",
                            span { class: "text-sm font-semibold text-foreground",
                                "Relay Group (NIP-29)"
                            }
                        }
                        p { class: "text-xs text-muted-foreground mt-0.5",
                            "Create a moderated, relay-hosted community group with roles and channels."
                        }
                    }
                }

                // 4. NIP-28 Public Channel
                button {
                    r#type: "button",
                    class: "w-full text-left p-3.5 rounded-2xl border border-border bg-card hover:bg-accent/60 transition flex items-start gap-3.5 cursor-pointer",
                    onclick: move |_| {
                        on_close.call(());
                        nav.push(Route::ChatNew {});
                    },
                    div { class: "w-10 h-10 rounded-xl bg-indigo-500/12 text-indigo-500 flex items-center justify-center shrink-0",
                        GlobeIcon { class: "w-5 h-5".to_string() }
                    }
                    div { class: "min-w-0 flex-1",
                        div { class: "flex items-center gap-2",
                            span { class: "text-sm font-semibold text-foreground",
                                "Public Channel (NIP-28)"
                            }
                        }
                        p { class: "text-xs text-muted-foreground mt-0.5",
                            "Start an open public chat channel discoverable across Nostr relays."
                        }
                    }
                }
            }
        }
    }
}
