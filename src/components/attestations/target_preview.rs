//! Live Attestation Target Embed & Pure-Rust NIP-03 OpenTimestamps Proof Pill
//!
//! Replaces raw `"Target: e:<hex>"` rows on `/attestations` with resolved content previews
//! (title/snippet, kind pill, author, clickable route) and verifiable Bitcoin block anchor badges.
use crate::components::icons::{
    AlertTriangleIcon, CheckCircleIcon, ClockIcon, ExternalLinkIcon, ShieldIcon,
};
use crate::hooks::{use_author_metadata, use_stale_guard};
use crate::routes::Route;
use crate::stores::nostr_client::{self, HAS_SIGNER};
use crate::stores::settings_store;
use crate::stores::social::ots_store::{
    self, get_ots_verdict_tracked, stamp_event_with_ots, verify_ots_for_target, OtsVerdict,
};
use crate::utils::format::format_npub_short;
use crate::utils::route_for_kind::{content_label_for_kind, route_for_event};
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostr::event::{Event, EventId};
use nostr::filter::Filter;
use nostr::nips::nip01::Coordinate;
use nostrblue_protocol::attestations::AssertionRef;
use std::time::Duration;

/// Fetches and renders a clean embedded preview card for an attested `AssertionRef`.
#[component]
pub fn AttestationTargetPreview(assertion_ref: AssertionRef) -> Element {
    let mut target_event = use_signal(|| None::<Event>);
    let mut loading = use_signal(|| true);
    let guard = use_stale_guard();
    let key = assertion_ref.canonical_key();
    let aref_for_effect = assertion_ref.clone();

    use_effect(use_reactive(&key, move |_| {
        let stamp = guard.bump();
        let target = aref_for_effect.clone();
        loading.set(true);
        spawn(async move {
            let fetched = match target {
                AssertionRef::EventId(ref eid_hex) => {
                    if let Ok(eid) = EventId::from_hex(eid_hex) {
                        let filter = Filter::new().id(eid).limit(1);
                        nostr_client::fetch_events_db_merge(filter, Duration::from_secs(5))
                            .await
                            .ok()
                            .and_then(|mut v| v.pop())
                    } else {
                        None
                    }
                }
                AssertionRef::Address(ref coord_str) => {
                    if let Ok(coord) = Coordinate::parse(coord_str) {
                        nostr_client::fetch_event_by_coordinate_with_relays(
                            coord.kind.as_u16(),
                            coord.public_key.to_hex(),
                            coord.identifier,
                            vec![],
                        )
                        .await
                        .ok()
                        .flatten()
                    } else {
                        None
                    }
                }
            };
            if !guard.is_stale(stamp) {
                target_event.set(fetched);
                loading.set(false);
            }
        });
    }));

    let resolved_event = target_event.read().clone();
    let author_pk = resolved_event
        .as_ref()
        .map(|ev| ev.pubkey.to_hex())
        .unwrap_or_default();
    let author_meta = use_author_metadata(author_pk.clone());

    if *loading.read() {
        return rsx! {
            div { class: "p-3 rounded-lg bg-muted/40 border border-border/60 animate-pulse space-y-1.5",
                div { class: "h-3 w-24 bg-muted rounded" }
                div { class: "h-3.5 w-3/4 bg-muted rounded" }
            }
        };
    }

    if let Some(ev) = resolved_event {
        let kind_u16 = ev.kind.as_u16();
        let kind_label = content_label_for_kind(kind_u16);
        let author_name = author_meta
            .read()
            .as_ref()
            .and_then(crate::stores::profiles::display_name_or_name)
            .unwrap_or_else(|| format_npub_short(&author_pk));
        let title = ev
            .tags
            .iter()
            .find(|t| matches!(t.kind(), "title" | "name" | "subject"))
            .and_then(|t| t.content())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let snippet = ev
            .content
            .trim()
            .chars()
            .take(160)
            .collect::<String>();
        let dest = route_for_event(&ev);

        return rsx! {
            Link {
                to: dest,
                onclick: move |e: MouseEvent| e.stop_propagation(),
                class: "block p-3 rounded-lg bg-muted/35 hover:bg-muted/60 border border-border/70 transition space-y-1",
                div { class: "flex items-center justify-between gap-2 text-[11px] text-muted-foreground",
                    div { class: "flex items-center gap-1.5 min-w-0",
                        span { class: "px-1.5 py-0.5 rounded bg-background border border-border/60 font-medium text-foreground/85 shrink-0",
                            "{kind_label}"
                        }
                        span { class: "truncate", "by {author_name}" }
                    }
                    span { class: "text-[10px] font-mono opacity-70 shrink-0", "kind {kind_u16}" }
                }
                if let Some(ref t) = title {
                    p { class: "text-xs font-semibold text-foreground line-clamp-1", "{t}" }
                }
                if !snippet.is_empty() {
                    p { class: "text-xs text-muted-foreground line-clamp-2", "{snippet}" }
                }
            }
        };
    }

    // Fallback when target event is external or not found on relays
    let fallback_label = match &assertion_ref {
        AssertionRef::Address(addr) => {
            let parts: Vec<&str> = addr.splitn(3, ':').collect();
            if parts.len() == 3 {
                format!("Kind {} · {}", parts[0], parts[2])
            } else {
                addr.clone()
            }
        }
        AssertionRef::EventId(id) => format!("Event {}…", &id[..id.len().min(12)]),
    };

    rsx! {
        div { class: "p-2.5 rounded-lg bg-muted/30 border border-border/60 text-xs text-muted-foreground flex items-center justify-between gap-2",
            span { class: "truncate", "{fallback_label}" }
            if let AssertionRef::EventId(ref id) = assertion_ref {
                Link {
                    to: Route::Nip19Handler { identifier: id.clone() },
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    class: "text-primary hover:underline shrink-0 inline-flex items-center gap-1",
                    "Open"
                    ExternalLinkIcon { class: "w-3 h-3".to_string() }
                }
            }
        }
    }
}

/// Interactive pure-Rust NIP-03 OpenTimestamps verification & stamping pill.
#[component]
pub fn OtsProofPill(
    event_id_hex: String,
    #[props(default)] target_kind: Option<u16>,
    #[props(default = false)] auto_verify: bool,
    #[props(default = false)] allow_stamp: bool,
) -> Element {
    let mut checking = use_signal(|| false);
    let mut stamping = use_signal(|| false);
    let toast = consume_toast();
    let verdict = get_ots_verdict_tracked(&event_id_hex);

    let eid_for_auto = event_id_hex.clone();
    use_effect(use_reactive((&eid_for_auto, &auto_verify), move |(eid, auto)| {
        if auto && ots_store::get_ots_verdict_tracked(&eid).is_none() {
            checking.set(true);
            spawn(async move {
                let _ = verify_ots_for_target(&eid, false).await;
                checking.set(false);
            });
        }
    }));

    let mempool_base = settings_store::get_mempool_endpoint()
        .trim_end_matches("/api")
        .trim_end_matches('/')
        .to_string();
    let safe_mempool_base = nostrblue_protocol::validation::is_valid_http_url(&mempool_base)
        .then_some(mempool_base);

    let eid_verify = event_id_hex.clone();
    let eid_stamp = event_id_hex.clone();

    rsx! {
        div {
            class: "inline-flex items-center gap-1.5 flex-wrap",
            onclick: move |e: MouseEvent| e.stop_propagation(),
            if *checking.read() {
                span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] bg-muted text-muted-foreground border border-border",
                    span { class: "w-2.5 h-2.5 border border-current border-t-transparent rounded-full animate-spin" }
                    "Verifying OTS..."
                }
            } else if let Some(ref v) = verdict {
                match v {
                    OtsVerdict::Verified { block_height, block_hash, .. } => {
                        let valid_hash = block_hash.len() == 64
                            && block_hash.bytes().all(|b| b.is_ascii_hexdigit());
                        if let (Some(base), true) = (safe_mempool_base.as_deref(), valid_hash) {
                            rsx! {
                                a {
                                    href: "{base}/block/{block_hash}",
                                    target: "_blank",
                                    rel: "noopener noreferrer",
                                    class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-semibold bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border border-emerald-500/30 hover:bg-emerald-500/20 transition",
                                    title: "Verified OpenTimestamps Bitcoin block commitment",
                                    CheckCircleIcon { class: "w-3 h-3".to_string() }
                                    "BTC #{block_height}"
                                    ExternalLinkIcon { class: "w-2.5 h-2.5 opacity-70".to_string() }
                                }
                            }
                        } else {
                            rsx! {
                                span {
                                    class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-semibold bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border border-emerald-500/30",
                                    title: "Verified OpenTimestamps Bitcoin block commitment",
                                    CheckCircleIcon { class: "w-3 h-3".to_string() }
                                    "BTC #{block_height}"
                                }
                            }
                        }
                    }
                    OtsVerdict::Pending { .. } => rsx! {
                        span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-medium bg-amber-500/15 text-amber-700 dark:text-amber-300 border border-amber-500/30",
                            ClockIcon { class: "w-3 h-3".to_string() }
                            "OTS Pending"
                        }
                    },
                    OtsVerdict::Invalid(reason) => rsx! {
                        span {
                            class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-medium bg-destructive/10 text-destructive border border-destructive/20",
                            title: "{reason}",
                            AlertTriangleIcon { class: "w-3 h-3".to_string() }
                            "OTS Invalid"
                        }
                    },
                    OtsVerdict::NetworkError { message, .. } => rsx! {
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] bg-muted text-muted-foreground hover:text-foreground border border-border cursor-pointer",
                            title: "{message}",
                            onclick: move |_| {
                                let eid = eid_verify.clone();
                                checking.set(true);
                                spawn(async move {
                                    let _ = verify_ots_for_target(&eid, true).await;
                                    checking.set(false);
                                });
                            },
                            ClockIcon { class: "w-3 h-3".to_string() }
                            "Retry OTS"
                        }
                    },
                    OtsVerdict::NotStamped => rsx! {
                        if allow_stamp && *HAS_SIGNER.read() {
                            button {
                                r#type: "button",
                                disabled: *stamping.read(),
                                class: "inline-flex items-center gap-1 px-2.5 py-0.5 rounded-full text-[11px] font-medium bg-primary/10 text-primary hover:bg-primary/20 border border-primary/20 cursor-pointer disabled:opacity-50",
                                onclick: move |_| {
                                    let eid = eid_stamp.clone();
                                    let t = toast;
                                    stamping.set(true);
                                    spawn(async move {
                                        match stamp_event_with_ots(&eid, target_kind).await {
                                            Ok(_) => t.success(
                                                "Timestamp submitted".to_string(),
                                                ToastOptions::new()
                                                    .description("NIP-03 OpenTimestamps proof published")
                                                    .duration(Duration::from_secs(3))
                                                    .permanent(false),
                                            ),
                                            Err(e) => t.error(
                                                "OTS stamp failed".to_string(),
                                                ToastOptions::new()
                                                    .description(e)
                                                    .duration(Duration::from_secs(3))
                                                    .permanent(false),
                                            ),
                                        }
                                        stamping.set(false);
                                    });
                                },
                                ShieldIcon { class: "w-3 h-3".to_string() }
                                if *stamping.read() { "Stamping..." } else { "Timestamp with OTS" }
                            }
                        } else {
                            span { class: "text-[11px] text-muted-foreground", "Not OTS stamped" }
                        }
                    },
                }
            } else {
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-medium bg-muted/70 text-muted-foreground hover:text-foreground border border-border cursor-pointer",
                    onclick: move |_| {
                        let eid = eid_verify.clone();
                        checking.set(true);
                        spawn(async move {
                            let _ = verify_ots_for_target(&eid, true).await;
                            checking.set(false);
                        });
                    },
                    ClockIcon { class: "w-3 h-3".to_string() }
                    "Verify OTS"
                }
            }
        }
    }
}
