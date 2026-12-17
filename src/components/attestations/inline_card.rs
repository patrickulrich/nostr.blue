//! Compact semantic embed card for Attestation-family events (`31871`, `31872`,
//! `31873`, `11871`, `30392..=30395`) inside feeds and `RichContent` mentions.

use crate::components::attestations::badges::{format_validity_window, AttestationStatusBadge};
use crate::components::UserAvatar;
use crate::routes::Route;
use crate::stores::profiles;
use crate::utils::format::truncate_pubkey;
use crate::utils::route_for_kind::{content_label_for_kind, route_for_event};
use dioxus::prelude::*;
use nostr::event::Event;
use nostrblue_protocol::attestations::{
    self, EffectiveValidity, KIND_ATTESTATION, KIND_ATTESTATION_REQUEST, KIND_ATTESTOR_PROFICIENCY,
    KIND_ATTESTOR_RECOMMENDATION, KIND_TRUSTED_LIST_MAX, KIND_TRUSTED_LIST_MIN,
};

#[component]
pub fn AttestationInlineCard(
    event: Event,
    #[props(default)] naddr: Option<String>,
) -> Element {
    let visibility = crate::stores::social::content_policy::use_event_visibility(event.clone());
    if crate::stores::social::content_policy::is_hidden(&visibility.read()) {
        return rsx! {};
    }
    let author_hex = event.pubkey.to_hex();
    let meta = profiles::get_profile_tracked(&author_hex);
    let author_name = meta
        .as_ref()
        .and_then(|m| m.display_name.clone().or_else(|| m.name.clone()))
        .unwrap_or_else(|| truncate_pubkey(&author_hex));
    let author_picture = meta.as_ref().and_then(|m| m.picture.clone());
    let dest = match naddr {
        Some(ref addr) if !addr.is_empty() => Route::AddressViewer {
            address: addr.clone(),
        },
        _ => route_for_event(&event),
    };
    let kind_u16 = event.kind.as_u16();
    let now = crate::platform::timestamp::now_secs();

    let (accent_border, header_label, badge_el, subtitle_chips, body_text) = match kind_u16 {
        KIND_ATTESTATION => {
            let parsed = attestations::parse_attestation(&event);
            let validity = parsed
                .as_ref()
                .map(|p| p.effective_validity(now, None))
                .unwrap_or(EffectiveValidity::Unknown);
            let border = match validity {
                EffectiveValidity::Valid => "border-l-emerald-500",
                EffectiveValidity::Verifying => "border-l-blue-500",
                EffectiveValidity::NotYetValid { .. } => "border-l-amber-500",
                EffectiveValidity::Invalid => "border-l-red-500",
                EffectiveValidity::Revoked => "border-l-purple-500",
                _ => "border-l-muted-foreground",
            };
            let mut chips = Vec::new();
            if let Some(ref p) = parsed {
                chips.push(format_validity_window(p.valid_from, p.valid_to));
                if let Some(ref aref) = p.assertion_ref {
                    chips.push(format!("Target: {}", truncate_pubkey(&aref.canonical_key())));
                }
            }
            (
                border,
                "Attestation",
                Some(rsx! { AttestationStatusBadge { validity, compact: true } }),
                chips,
                event.content.clone(),
            )
        }
        KIND_ATTESTATION_REQUEST => {
            let parsed = attestations::parse_attestation_request(&event);
            let mut chips = Vec::new();
            if let Some(ref p) = parsed {
                if !p.requested_attestors.is_empty() {
                    chips.push(format!("{} requested attestor(s)", p.requested_attestors.len()));
                } else {
                    chips.push("Open request".to_string());
                }
                if p.cashu_token.is_some() {
                    chips.push("Bounty attached".to_string());
                }
            }
            (
                "border-l-amber-500",
                "Attestation Request",
                Some(rsx! {
                    span { class: "px-2 py-0.5 text-[11px] rounded-full border bg-amber-500/15 text-amber-700 dark:text-amber-300 border-amber-500/30 font-medium",
                        "Request"
                    }
                }),
                chips,
                event.content.clone(),
            )
        }
        KIND_ATTESTOR_RECOMMENDATION | KIND_ATTESTOR_PROFICIENCY => {
            let parsed = attestations::parse_trusted_attestor(&event);
            let label = if kind_u16 == KIND_ATTESTOR_PROFICIENCY {
                "Attestor Proficiency"
            } else {
                "Attestor Recommendation"
            };
            let mut chips = Vec::new();
            if let Some(ref p) = parsed {
                for k in &p.kinds {
                    chips.push(format!("Kind {k} ({})", content_label_for_kind(*k)));
                }
            }
            (
                "border-l-sky-500",
                label,
                None,
                chips,
                event.content.clone(),
            )
        }
        k if (KIND_TRUSTED_LIST_MIN..=KIND_TRUSTED_LIST_MAX).contains(&k) => {
            if let Some(list) = attestations::parse_trusted_attestors(&event) {
                let mut chips: Vec<String> = list
                    .kinds
                    .iter()
                    .map(|k| format!("Kind {} ({})", k, content_label_for_kind(*k)))
                    .collect();
                chips.push(format!("{} attestor(s)", list.attestors.len()));
                (
                    "border-l-teal-500",
                    "Trusted Attestors List",
                    None,
                    chips,
                    event.content.clone(),
                )
            } else if let Some(edge) = attestations::parse_trusted_attestor(&event) {
                let label = if edge.is_self_declaration {
                    "Attestor Proficiency"
                } else {
                    "Trusted Attestor"
                };
                let chips: Vec<String> = edge
                    .kinds
                    .iter()
                    .map(|k| format!("Kind {k} ({})", content_label_for_kind(*k)))
                    .collect();
                (
                    "border-l-sky-500",
                    label,
                    None,
                    chips,
                    event.content.clone(),
                )
            } else {
                (
                    "border-l-teal-500",
                    "Trusted List",
                    None,
                    Vec::new(),
                    event.content.clone(),
                )
            }
        }
        _ => (
            "border-l-border",
            content_label_for_kind(kind_u16),
            None,
            Vec::new(),
            event.content.clone(),
        ),
    };

    rsx! {
        Link {
            to: dest,
            onclick: move |e: MouseEvent| e.stop_propagation(),
            class: "block my-2 p-3.5 rounded-lg border border-border border-l-4 {accent_border} bg-card hover:bg-accent/20 transition",
            div { class: "flex items-center justify-between gap-2 mb-2",
                div { class: "flex items-center gap-2 min-w-0",
                    UserAvatar {
                        picture: author_picture,
                        name: author_name.clone(),
                        class: "w-6 h-6 rounded-full shrink-0".to_string(),
                        disc_class: "bg-accent text-foreground text-[10px] font-bold".to_string(),
                        alt: "Avatar".to_string(),
                        author_pubkey: Some(author_hex.clone()),
                    }
                    span { class: "text-sm font-semibold truncate", "{author_name}" }
                    span { class: "text-xs text-muted-foreground", "· {header_label}" }
                }
                if let Some(badge) = badge_el {
                    {badge}
                }
            }
            if !subtitle_chips.is_empty() {
                div { class: "flex flex-wrap gap-1.5 mb-2",
                    for chip in subtitle_chips {
                        span { class: "px-2 py-0.5 text-[11px] rounded-md bg-muted text-muted-foreground",
                            "{chip}"
                        }
                    }
                }
            }
            if !body_text.trim().is_empty() {
                p { class: "text-sm text-foreground/90 line-clamp-3 whitespace-pre-wrap break-words",
                    "{body_text}"
                }
            }
        }
    }
}
