//! Status badges, O(1) reactive summary pills, and attestation detail modal.

use crate::components::attestations::modals::{AttestModal, RequestAttestationModal};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::{Modal, UserAvatar};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::social::attestation_store::{
    self, AttestationRecord, TrustedAttestorTrustReason,
};
use crate::stores::social::wot_store;
use crate::stores::{auth_store, profiles};
use crate::utils::format::truncate_pubkey;
use crate::utils::route_for_kind::route_for_event;
use dioxus::prelude::*;
use nostrblue_protocol::attestations::{AssertionRef, EffectiveValidity};
use std::collections::HashMap;

/// Semantic color-coded pill representing an attestation's effective validity state.
#[component]
pub fn AttestationStatusBadge(
    validity: EffectiveValidity,
    #[props(default = false)] compact: bool,
) -> Element {
    let (classes, icon, label) = match validity {
        EffectiveValidity::Valid => (
            "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border-emerald-500/30",
            "✓",
            "Valid",
        ),
        EffectiveValidity::Verifying => (
            "bg-blue-500/15 text-blue-700 dark:text-blue-300 border-blue-500/30",
            "⏳",
            "Verifying",
        ),
        EffectiveValidity::NotYetValid { .. } => (
            "bg-amber-500/15 text-amber-700 dark:text-amber-300 border-amber-500/30",
            "🕒",
            "Scheduled",
        ),
        EffectiveValidity::Expired { .. } => (
            "bg-muted text-muted-foreground border-border",
            "⌛",
            "Expired",
        ),
        EffectiveValidity::Invalid => (
            "bg-red-500/15 text-red-700 dark:text-red-300 border-red-500/30",
            "✕",
            "Invalid",
        ),
        EffectiveValidity::Revoked => (
            "bg-purple-500/15 text-purple-700 dark:text-purple-300 border-purple-500/30",
            "⊘",
            "Revoked",
        ),
        EffectiveValidity::Unknown => (
            "bg-muted text-muted-foreground border-border",
            "?",
            "Unknown",
        ),
    };
    let size_cls = if compact {
        "px-1.5 py-0.5 text-[11px]"
    } else {
        "px-2 py-0.5 text-xs"
    };
    rsx! {
        span {
            class: "inline-flex items-center gap-1 rounded-full border font-medium {size_cls} {classes}",
            span { "{icon}" }
            span { "{label}" }
        }
    }
}

/// Format a validity window (`valid_from` / `valid_to`) cleanly for display.
pub fn format_validity_window(valid_from: Option<u64>, valid_to: Option<u64>) -> String {
    let fmt = |ts: u64| crate::utils::time::to_human_datetime(nostr::types::Timestamp::from(ts));
    match (valid_from, valid_to) {
        (Some(from), Some(to)) => format!("{} – {}", fmt(from), fmt(to)),
        (Some(from), None) => format!("From {}", fmt(from)),
        (None, Some(to)) => format!("Until {}", fmt(to)),
        (None, None) => "Perpetual".to_string(),
    }
}

/// O(1) reactive summary badge subscribing only to `assertion_ref.canonical_key()`.
///
/// Set `fetch_on_mount = true` on detail viewers (`NoteViewer`, `ArticleViewer`,
/// `ShopProductViewer`) so they lazily fetch kind-31871 attestations on mount.
/// Leave `fetch_on_mount = false` on feed cards (`NoteCard`) so feed scrolling
/// incurs zero extra relay queries and displays badges only when already cached.
#[component]
pub fn AttestationSummaryPill(
    assertion_ref: AssertionRef,
    assertion_kind: u16,
    #[props(default = false)] fetch_on_mount: bool,
    #[props(default = false)] compact: bool,
    #[props(default = false)] show_empty_action: bool,
) -> Element {
    let mut show_detail = use_signal(|| false);
    let mut show_attest = use_signal(|| false);
    let guard = use_stale_guard();

    let key_for_effect = assertion_ref.canonical_key();
    let ref_for_effect = assertion_ref.clone();
    use_effect(use_reactive((&key_for_effect, &fetch_on_mount), move |(_, should_fetch)| {
        if !should_fetch {
            return;
        }
        let stamp = guard.bump();
        let target = ref_for_effect.clone();
        spawn(async move {
            let _ = attestation_store::fetch_attestations_for_ref(&target).await;
            let _ = stamp;
        });
    }));

    let records = attestation_store::get_cached_attestations_tracked(&assertion_ref)
        .unwrap_or_default();
    let now = crate::platform::timestamp::now_secs();

    let mut valid_count = 0usize;
    let mut invalid_count = 0usize;
    let mut verifying_count = 0usize;
    let mut revoked_count = 0usize;
    for rec in &records {
        match rec.parsed.effective_validity(now, None) {
            EffectiveValidity::Valid => valid_count += 1,
            EffectiveValidity::Invalid => invalid_count += 1,
            EffectiveValidity::Verifying | EffectiveValidity::NotYetValid { .. } => {
                verifying_count += 1
            }
            EffectiveValidity::Revoked => revoked_count += 1,
            EffectiveValidity::Expired { .. } | EffectiveValidity::Unknown => {}
        }
    }

    if records.is_empty() {
        if !show_empty_action || !*HAS_SIGNER.read() {
            return rsx! {};
        }
        return rsx! {
            button {
                r#type: "button",
                class: "inline-flex items-center gap-1 px-2 py-0.5 text-xs rounded-full border border-border text-muted-foreground hover:text-foreground hover:bg-accent/50 transition",
                onclick: move |e: MouseEvent| {
                    e.stop_propagation();
                    show_attest.set(true);
                },
                title: "Publish a Nostr attestation for this item",
                "🛡 Attest"
            }
            if *show_attest.read() {
                AttestModal {
                    assertion_ref: assertion_ref.clone(),
                    on_close: move |_| show_attest.set(false),
                }
            }
        };
    }

    let (pill_cls, icon, label) = if valid_count > 0 && invalid_count == 0 {
        (
            "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border-emerald-500/30 hover:bg-emerald-500/25",
            "✓",
            if valid_count == 1 {
                "1 Attestation".to_string()
            } else {
                format!("{valid_count} Attestations")
            },
        )
    } else if invalid_count > 0 {
        (
            "bg-red-500/15 text-red-700 dark:text-red-300 border-red-500/30 hover:bg-red-500/25",
            "!",
            format!("{invalid_count} Disputed / {valid_count} Valid"),
        )
    } else if verifying_count > 0 {
        (
            "bg-blue-500/15 text-blue-700 dark:text-blue-300 border-blue-500/30 hover:bg-blue-500/25",
            "⏳",
            format!("{verifying_count} Verifying"),
        )
    } else if revoked_count > 0 {
        (
            "bg-purple-500/15 text-purple-700 dark:text-purple-300 border-purple-500/30 hover:bg-purple-500/25",
            "⊘",
            format!("{revoked_count} Revoked"),
        )
    } else {
        (
            "bg-muted text-muted-foreground border-border hover:bg-accent",
            "🛡",
            format!("{} Attestation(s)", records.len()),
        )
    };
    let size_cls = if compact {
        "px-2 py-0.5 text-[11px]"
    } else {
        "px-2.5 py-1 text-xs"
    };

    rsx! {
        button {
            r#type: "button",
            class: "inline-flex items-center gap-1 rounded-full border font-medium transition {size_cls} {pill_cls}",
            onclick: move |e: MouseEvent| {
                e.stop_propagation();
                show_detail.set(true);
            },
            title: "View attestations and trust provenance",
            span { "{icon}" }
            span { "{label}" }
        }
        if *show_detail.read() {
            AttestationDetailModal {
                assertion_ref: assertion_ref.clone(),
                assertion_kind,
                records: records.clone(),
                on_close: move |_| show_detail.set(false),
            }
        }
    }
}

/// Modal displaying all resolved attestations for a target, along with per-attestor
/// trust provenance (Direct Trust / Delegated Provider / Web of Trust).
#[component]
pub fn AttestationDetailModal(
    assertion_ref: AssertionRef,
    assertion_kind: u16,
    records: Vec<AttestationRecord>,
    on_close: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let mut trusted_map = use_signal(HashMap::<String, TrustedAttestorTrustReason>::new);
    let mut show_attest_modal = use_signal(|| false);
    let mut show_request_modal = use_signal(|| false);

    use_effect(move || {
        let Some(me) = auth_store::get_pubkey() else {
            return;
        };
        spawn(async move {
            if let Ok(reasons) =
                attestation_store::resolve_trusted_attestors(&me, assertion_kind).await
            {
                let map: HashMap<String, TrustedAttestorTrustReason> = reasons
                    .into_iter()
                    .map(|r| (r.attestor_pubkey.clone(), r))
                    .collect();
                trusted_map.set(map);
            }
        });
    });

    let now = crate::platform::timestamp::now_secs();
    let trust_lookup = trusted_map.read();

    rsx! {
        Modal {
            open,
            size: ModalSize::Lg,
            class: "bg-background p-6 mx-4 max-h-[85vh] overflow-y-auto".to_string(),
            on_close: Some(EventHandler::new(move |_| on_close.call(()))),
            div { class: "flex items-center justify-between mb-4",
                div {
                    DialogTitle { class: "text-lg font-bold", "Attestations ({records.len()})" }
                    p { class: "text-xs text-muted-foreground font-mono truncate max-w-md",
                        "{assertion_ref.canonical_key()}"
                    }
                }
                button {
                    r#type: "button",
                    class: "text-muted-foreground hover:text-foreground px-2 py-1",
                    onclick: move |_| on_close.call(()),
                    "✕"
                }
            }

            if *HAS_SIGNER.read() {
                div { class: "flex flex-wrap gap-2 mb-4 pb-4 border-b border-border",
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 text-xs font-medium rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 transition",
                        onclick: move |_| show_attest_modal.set(true),
                        "🛡 Publish Attestation"
                    }
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 text-xs font-medium rounded-lg border border-border hover:bg-accent transition",
                        onclick: move |_| show_request_modal.set(true),
                        "Request Attestation"
                    }
                }
            }

            if records.is_empty() {
                div { class: "py-8 text-center text-sm text-muted-foreground",
                    "No attestations recorded for this item yet."
                }
            } else {
                div { class: "space-y-3",
                    for rec in records.iter() {
                        {
                            let attestor = rec.parsed.attestor_pubkey.clone();
                            let meta = profiles::get_profile_tracked(&attestor);
                            let name = meta
                                .as_ref()
                                .and_then(|m| m.display_name.clone().or_else(|| m.name.clone()))
                                .unwrap_or_else(|| truncate_pubkey(&attestor));
                            let picture = meta.as_ref().and_then(|m| m.picture.clone());
                            let validity = rec.parsed.effective_validity(now, None);
                            let window_str = format_validity_window(
                                rec.parsed.valid_from,
                                rec.parsed.valid_to,
                            );
                            let trust_reason = trust_lookup.get(&attestor);
                            let provenance = if let Some(tr) = trust_reason {
                                if tr.via_direct_list && !tr.provider_pubkeys.is_empty() {
                                    Some((
                                        "Direct + Provider Trusted",
                                        "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border-emerald-500/30",
                                    ))
                                } else if tr.via_direct_list {
                                    Some((
                                        "Direct Trusted Attestor",
                                        "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border-emerald-500/30",
                                    ))
                                } else {
                                    Some((
                                        "Delegated Provider Trusted",
                                        "bg-teal-500/15 text-teal-700 dark:text-teal-300 border-teal-500/30",
                                    ))
                                }
                            } else if wot_store::is_known_or_trusted(&attestor) {
                                Some((
                                    "Web of Trust",
                                    "bg-sky-500/15 text-sky-700 dark:text-sky-300 border-sky-500/30",
                                ))
                            } else {
                                None
                            };
                            let detail_route = route_for_event(&rec.event);
                            let profile_route = Route::AddressViewer {
                                address: crate::utils::nips::nip19_urls::profile_route_id(&attestor),
                            };
                            rsx! {
                                div {
                                    key: "{rec.parsed.event_id}",
                                    class: "p-3 rounded-lg border border-border bg-card space-y-2",
                                    div { class: "flex items-start justify-between gap-2",
                                        Link {
                                            to: profile_route,
                                            class: "flex items-center gap-2 min-w-0 hover:underline",
                                            UserAvatar {
                                                picture,
                                                name: name.clone(),
                                                class: "w-7 h-7 rounded-full shrink-0".to_string(),
                                                disc_class: "bg-accent text-foreground text-xs font-bold".to_string(),
                                                alt: "Attestor avatar".to_string(),
                                                author_pubkey: Some(attestor.clone()),
                                            }
                                            div { class: "min-w-0",
                                                div { class: "text-sm font-medium truncate", "{name}" }
                                                div { class: "text-[11px] text-muted-foreground",
                                                    "{window_str}"
                                                }
                                            }
                                        }
                                        div { class: "flex items-center gap-1.5 shrink-0 flex-wrap justify-end",
                                            if let Some((prov_label, prov_cls)) = provenance {
                                                span {
                                                    class: "px-2 py-0.5 text-[11px] rounded-full border font-medium {prov_cls}",
                                                    "{prov_label}"
                                                }
                                            }
                                            AttestationStatusBadge { validity, compact: true }
                                        }
                                    }
                                    if !rec.parsed.content.trim().is_empty() {
                                        p { class: "text-sm text-foreground/90 whitespace-pre-wrap break-words",
                                            "{rec.parsed.content}"
                                        }
                                    }
                                    div { class: "flex items-center justify-between text-xs text-muted-foreground pt-1",
                                        span {
                                            "{crate::utils::format::format_relative_time_or(rec.parsed.created_at, \"just now\")}"
                                        }
                                        Link {
                                            to: detail_route,
                                            class: "text-primary hover:underline",
                                            onclick: move |_| on_close.call(()),
                                            "Open details →"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if *show_attest_modal.read() {
            AttestModal {
                assertion_ref: assertion_ref.clone(),
                on_close: move |_| show_attest_modal.set(false),
            }
        }
        if *show_request_modal.read() {
            RequestAttestationModal {
                assertion_ref: assertion_ref.clone(),
                on_close: move |_| show_request_modal.set(false),
            }
        }
    }
}
