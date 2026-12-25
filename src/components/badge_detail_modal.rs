//! Badge Detail Modal Component
//!
//! Displays emblem pedestal, issuer identity, verified holder count, and
//! accept/remove actions.
use crate::components::icons::{AwardIcon, XMarkAltIcon};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
use crate::hooks::use_stale_guard;
use crate::routes::Route;
use crate::stores::profiles;
use crate::utils::nip58::{self, BadgeAward, BadgeDefinition};
use crate::utils::time::format_relative_time;
use crate::utils::truncate_pubkey;
use crate::utils::validation::is_valid_http_url;
use dioxus::dioxus_core::Task;
use dioxus::prelude::*;
use nostr_sdk::prelude::Timestamp;

#[derive(Clone, Copy, PartialEq, Default)]
enum ProcessingState {
    #[default]
    Idle,
    Accepting,
    Declining,
    Removing,
}

#[component]
pub fn BadgeDetailModal(
    badge: BadgeDefinition,
    award: Option<BadgeAward>,
    is_own_badge: bool,
    is_accepted: bool,
    on_close: EventHandler<()>,
    on_accept: EventHandler<()>,
    on_reject: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let mut processing_state = use_signal(ProcessingState::default);
    let mut timeout_task: Signal<Option<Task>> = use_signal(|| None);
    let mut holders_count = use_signal(|| None::<usize>);

    use_effect(use_reactive!(|is_accepted| {
        processing_state.set(ProcessingState::Idle);
        let _ = is_accepted;
    }));
    use_effect(move || {
        let current_state = *processing_state.read();
        if current_state != ProcessingState::Idle {
            if let Some(task) = timeout_task.write().take() {
                task.cancel();
            }
            let task = spawn(async move {
                crate::platform::timer::sleep_ms(10_000).await;
                if *processing_state.peek() != ProcessingState::Idle {
                    processing_state.set(ProcessingState::Idle);
                }
                timeout_task.set(None);
            });
            timeout_task.set(Some(task));
        }
    });

    let mut issuer_profile = use_signal(|| None::<nostr::nips::nip01::Metadata>);
    let badge_pubkey = badge.pubkey.clone();
    let badge_coord = badge.coordinate.clone();
    let mut fetch_task: Signal<Option<Task>> = use_signal(|| None);
    let mut target_pubkey: Signal<String> = use_signal(|| badge_pubkey.clone());
    let gen_counter = use_stale_guard();

    use_effect(use_reactive!(|badge_pubkey, badge_coord| {
        if let Some(existing_task) = fetch_task.write().take() {
            existing_task.cancel();
        }
        let current_gen = gen_counter.bump();
        target_pubkey.set(badge_pubkey.clone());
        issuer_profile.set(None);
        holders_count.set(None);

        let cached = profiles::get_profile(&badge_pubkey);
        if let Some(profile) = cached {
            issuer_profile.set(Some(profile));
        }

        let pubkey_str = badge_pubkey.clone();
        let coord_str = badge_coord.clone();
        let need_profile = issuer_profile.peek().is_none();
        let new_task = spawn(async move {
            let prof_fut = async {
                if need_profile {
                    profiles::fetch_profile(pubkey_str.clone()).await.ok()
                } else {
                    None
                }
            };
            let holders_fut = nip58::fetch_badge_awardees(&coord_str, 50);
            let (prof_opt, holders_res) = futures::future::join(prof_fut, holders_fut).await;
            if *target_pubkey.peek() == pubkey_str && gen_counter.current() == current_gen {
                if let Some(profile) = prof_opt {
                    issuer_profile.set(Some(profiles::profile_to_metadata(&profile)));
                }
                if let Ok(list) = holders_res {
                    holders_count.set(Some(list.len()));
                }
            }
        });
        fetch_task.set(Some(new_task));
    }));

    let issuer_name = issuer_profile
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&badge.pubkey));

    rsx! {
        Modal {
            open,
            size: ModalSize::Md,
            class: "rounded-2xl overflow-hidden".to_string(),
            on_close: Some(EventHandler::new(move |_| on_close.call(()))),
            div { class: "relative bg-gradient-to-br from-blue-500/15 via-card to-amber-500/12 p-8 flex items-center justify-center border-b border-border/60",
                button {
                    r#type: "button",
                    class: "absolute top-3 right-3 p-2 rounded-full hover:bg-accent transition cursor-pointer",
                    aria_label: "Close",
                    onclick: move |_| on_close.call(()),
                    XMarkAltIcon { class: "w-5 h-5".to_string() }
                }
                div { class: "w-32 h-32 rounded-2xl bg-card/85 border border-border/70 shadow-md flex items-center justify-center p-2.5",
                    if let Some(image) = badge.get_image().filter(|url| is_valid_http_url(url)) {
                        img {
                            src: "{image}",
                            alt: "{badge.get_display_name()}",
                            class: "w-full h-full object-contain",
                        }
                    } else {
                        AwardIcon { class: "w-14 h-14 text-blue-500".to_string() }
                    }
                }
            }
            div { class: "p-6 space-y-4",
                DialogTitle {
                    class: "text-xl font-bold text-center",
                    "{badge.get_display_name()}"
                }
                if let Some(description) = &badge.description {
                    p { class: "text-muted-foreground text-center text-sm", "{description}" }
                }
                div { class: "border-t border-border/70 pt-3 space-y-2.5 text-sm",
                    div { class: "flex items-center justify-between",
                        span { class: "text-muted-foreground", "Issued by" }
                        Link {
                            to: Route::AddressViewer {
                                address: crate::utils::nips::nip19_urls::profile_route_id(&badge.pubkey),
                            },
                            class: "text-blue-500 hover:underline font-medium",
                            onclick: move |_| on_close.call(()),
                            "@{issuer_name}"
                        }
                    }
                    if let Some(count) = *holders_count.read() {
                        div { class: "flex items-center justify-between",
                            span { class: "text-muted-foreground", "Holders" }
                            span { class: "font-medium tabular-nums", "{count}" }
                        }
                    }
                    if let Some(award) = &award {
                        div { class: "flex items-center justify-between",
                            span { class: "text-muted-foreground", "Awarded" }
                            span { class: "text-foreground",
                                "{format_relative_time(Timestamp::from(award.created_at))}"
                            }
                        }
                    }
                    div { class: "flex items-center justify-between",
                        span { class: "text-muted-foreground", "Badge ID" }
                        span { class: "text-muted-foreground font-mono text-xs", "{badge.id}" }
                    }
                }
                if is_own_badge {
                    div { class: "flex gap-2.5 pt-2",
                        {
                            let mut start_processing = move |
                                state: ProcessingState,
                                handler: EventHandler<()>|
                            {
                                processing_state.set(state);
                                handler.call(());
                            };
                            let is_processing = *processing_state.read() != ProcessingState::Idle;
                            if is_accepted {
                                rsx! {
                                    button {
                                        r#type: "button",
                                        class: "flex-1 px-4 py-2 rounded-full border border-destructive text-destructive hover:bg-destructive/10 text-xs font-semibold transition disabled:opacity-50 cursor-pointer",
                                        disabled: is_processing,
                                        onclick: move |_| start_processing(ProcessingState::Removing, on_reject),
                                        if *processing_state.read() == ProcessingState::Removing {
                                            "Removing..."
                                        } else {
                                            "Remove from Profile"
                                        }
                                    }
                                }
                            } else {
                                rsx! {
                                    button {
                                        r#type: "button",
                                        class: "flex-1 px-4 py-2 rounded-full border border-border hover:bg-accent text-xs font-semibold transition disabled:opacity-50 cursor-pointer",
                                        disabled: is_processing,
                                        onclick: move |_| start_processing(ProcessingState::Declining, on_reject),
                                        if *processing_state.read() == ProcessingState::Declining {
                                            "Declining..."
                                        } else {
                                            "Decline"
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "flex-1 px-4 py-2 rounded-full bg-blue-500 text-white hover:bg-blue-600 text-xs font-semibold transition disabled:opacity-50 cursor-pointer",
                                        disabled: is_processing,
                                        onclick: move |_| start_processing(ProcessingState::Accepting, on_accept),
                                        if *processing_state.read() == ProcessingState::Accepting {
                                            "Accepting..."
                                        } else {
                                            "Accept Badge"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                div { class: "pt-1 text-center",
                    Link {
                        to: Route::BadgeDetail {
                            naddr: badge.naddr.clone(),
                        },
                        class: "text-xs font-semibold text-blue-500 hover:underline transition",
                        onclick: move |_| on_close.call(()),
                        "View full details & holders →"
                    }
                }
            }
        }
    }
}
