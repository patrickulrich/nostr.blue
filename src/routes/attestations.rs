//! `/attestations` 4-tab Trust & Proof Hub:
//! Feed, Requests, Verify & Inspect (NIP-03 OTS + 31871 + 34259 Ratings), and My Trust & Agents (NIP-OA).

use crate::components::attestations::{
    badges::format_validity_window, AttestModal, AttestationStatusBadge, AttestationTargetPreview,
    OtsProofPill,
};
use crate::components::icons::{
    CheckCircleIcon, CopyIcon, KeyIcon, LockIcon, RefreshIcon, SearchIcon, ShieldIcon,
    TrashBinIcon, ZapOutlineIcon,
};
use crate::components::{
    ClientInitializing, EntityRatingSummary, EntityRatingsList, PublishQueueIndicator, UserAvatar,
    WotAuthorCue,
};
use crate::hooks::use_profile_typeahead::{use_profile_typeahead, TypeaheadOptions};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::platform::clipboard::copy_to_clipboard;
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::stores::nostr_client::{CLIENT_INITIALIZED, HAS_SIGNER};
use crate::stores::social::agent_attestation_store::{self, HELD_AGENT_ATTESTATION};
use crate::stores::social::attestation_store::{
    self, AttestationRecord, AttestationRequestRecord, TrustedAttestorTrustReason,
};
use crate::stores::social::wot_store;
use crate::stores::{auth_store, profiles, signer};
use crate::utils::format::format_npub_short;
use crate::utils::route_for_kind::{content_label_for_kind, route_for_event};
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostr::key::PublicKey;
use nostr::nips::nip19::{FromBech32, Nip19};
use nostrblue_protocol::attestations::{AssertionRef, EffectiveValidity};
use nostrblue_protocol::nip85::{self, TrustedListDelegation};
use nostrblue_protocol::owner_attestation::{
    sign_owner_attestation, AttestationConditions, OwnerAttestation,
};
use nostrblue_protocol::ratings::RatingMark;
use std::collections::HashSet;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
enum AttestationsTab {
    Feed,
    Requests,
    Verify,
    Trust,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FeedStatusFilter {
    All,
    Valid,
    Verifying,
    Invalid,
    Revoked,
}

const COMMON_ASSERTION_KINDS: &[(u16, &str)] = &[
    (1, "Notes"),
    (30023, "Articles"),
    (30402, "Marketplace Products"),
    (30301, "App / Releases"),
    (30617, "Git Repositories"),
];

#[component]
pub fn Attestations(author: Option<String>) -> Element {
    let mut active_tab = use_signal(|| AttestationsTab::Feed);
    let mut attest_prompt_active = use_signal(|| false);

    // Consume one-shot `+ → Attest` launcher intent before any early return so
    // the intent is never stranded during initial client boot.
    use_effect(move || {
        use crate::stores::back_navigation::{CreateModalIntent, PENDING_CREATE_MODAL};
        if *PENDING_CREATE_MODAL.read() == Some(CreateModalIntent::Attestation) {
            let _ = PENDING_CREATE_MODAL.write().take();
            active_tab.set(AttestationsTab::Verify);
            attest_prompt_active.set(true);
        }
    });

    if !*CLIENT_INITIALIZED.read() {
        return rsx! { ClientInitializing {} };
    }

    let author_filter = author
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    rsx! {
        div { class: "min-h-screen pb-20",
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top",
                div { class: "max-w-4xl mx-auto",
                    div { class: "h-[52px] px-3 sm:px-5 flex items-center justify-between gap-2",
                        div { class: "flex items-center gap-2 min-w-0",
                            div { class: "lg:hidden shrink-0",
                                MobileMenuAvatarTrigger {}
                            }
                            h1 { class: "inline-flex items-center gap-2 text-base sm:text-lg font-bold tracking-tight truncate",
                                ShieldIcon { class: "w-5 h-5 text-primary shrink-0".to_string() }
                                span { "Attestations" }
                            }
                        }
                        div { class: "flex items-center gap-1.5 shrink-0",
                            PublishQueueIndicator {}
                        }
                    }
                    nav { class: "px-3 sm:px-5 flex items-center gap-1 border-t border-border/40 overflow-x-auto scrollbar-none",
                        for (tab, label) in [
                            (AttestationsTab::Feed, "Feed"),
                            (AttestationsTab::Requests, "Requests"),
                            (AttestationsTab::Verify, "Verify & Inspect"),
                            (AttestationsTab::Trust, "Trust & Agents"),
                        ] {
                            button {
                                key: "{label}",
                                r#type: "button",
                                class: if *active_tab.read() == tab {
                                    "px-3 py-2.5 text-xs sm:text-sm font-semibold text-foreground border-b-2 border-primary whitespace-nowrap cursor-pointer"
                                } else {
                                    "px-3 py-2.5 text-xs sm:text-sm font-medium text-muted-foreground hover:text-foreground border-b-2 border-transparent whitespace-nowrap cursor-pointer"
                                },
                                onclick: move |_| active_tab.set(tab),
                                "{label}"
                            }
                        }
                    }
                }
            }

            div { class: "max-w-4xl mx-auto px-3 sm:px-5 py-5",
                match *active_tab.read() {
                    AttestationsTab::Feed => rsx! { AttestationsFeedTab { author_filter } },
                    AttestationsTab::Requests => rsx! { AttestationsRequestsTab {} },
                    AttestationsTab::Verify => rsx! {
                        AttestationsVerifyTab {
                            highlight_attest_prompt: *attest_prompt_active.read(),
                            on_dismiss_prompt: move |_| attest_prompt_active.set(false),
                        }
                    },
                    AttestationsTab::Trust => rsx! {
                        div { class: "space-y-6",
                            AgentAuthPanel {}
                            AttestationsTrustTab {}
                        }
                    },
                }
            }
        }
    }
}

#[component]
fn AttestationsFeedTab(author_filter: Option<String>) -> Element {
    let mut records = use_signal(Vec::<AttestationRecord>::new);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut status_filter = use_signal(|| FeedStatusFilter::All);
    let mut trusted_only = use_signal(|| false);
    let mut trusted_set = use_signal(HashSet::<String>::new);
    let guard = use_stale_guard();

    let author_for_load = author_filter.clone();
    let load_feed = use_callback(move |_: ()| {
        let stamp = guard.bump();
        let author_opt = author_for_load.clone();
        loading.set(true);
        error.set(None);
        spawn(async move {
            let res = match author_opt {
                Some(ref pk) => attestation_store::fetch_attestations_by_author(pk, 100).await,
                None => attestation_store::fetch_recent_attestations(100).await,
            };
            match res {
                Ok(list) => {
                    if guard.current() != stamp {
                        return;
                    }
                    for rec in &list {
                        profiles::queue_profile_request(rec.parsed.attestor_pubkey.clone());
                    }
                    records.set(list);
                    loading.set(false);
                }
                Err(e) => {
                    if guard.current() == stamp {
                        error.set(Some(e));
                        loading.set(false);
                    }
                }
            }
        });
    });

    use_effect(use_reactive(&author_filter, move |_| {
        load_feed.call(());
    }));

    // When "Trusted Attestors Only" is toggled on, resolve the user's trusted attestors across common kinds.
    use_effect(move || {
        if !*trusted_only.read() {
            return;
        }
        let Some(me) = auth_store::get_pubkey() else {
            return;
        };
        spawn(async move {
            let mut set = HashSet::new();
            for (k, _) in COMMON_ASSERTION_KINDS {
                if let Ok(reasons) = attestation_store::resolve_trusted_attestors(&me, *k).await {
                    for r in reasons {
                        set.insert(r.attestor_pubkey);
                    }
                }
            }
            trusted_set.set(set);
        });
    });

    let now = crate::platform::timestamp::now_secs();
    let filter_status = *status_filter.read();
    let only_trusted = *trusted_only.read();
    let tset = trusted_set.read();

    let filtered: Vec<AttestationRecord> = records
        .read()
        .iter()
        .filter(|rec| {
            let validity = rec.parsed.effective_validity(now, None);
            let status_ok = match filter_status {
                FeedStatusFilter::All => true,
                FeedStatusFilter::Valid => matches!(validity, EffectiveValidity::Valid),
                FeedStatusFilter::Verifying => {
                    matches!(
                        validity,
                        EffectiveValidity::Verifying | EffectiveValidity::NotYetValid { .. }
                    )
                }
                FeedStatusFilter::Invalid => matches!(validity, EffectiveValidity::Invalid),
                FeedStatusFilter::Revoked => matches!(validity, EffectiveValidity::Revoked),
            };
            if !status_ok {
                return false;
            }
            if only_trusted {
                if !tset.is_empty() {
                    tset.contains(&rec.parsed.attestor_pubkey)
                } else {
                    wot_store::is_known_or_trusted(&rec.parsed.attestor_pubkey)
                }
            } else {
                true
            }
        })
        .cloned()
        .collect();

    rsx! {
        div { class: "space-y-4",
            if let Some(ref pk) = author_filter {
                div { class: "flex items-center justify-between gap-2 px-3 py-2 rounded-lg bg-muted/50 border border-border text-xs",
                    span { "Showing attestations issued by {format_npub_short(pk)}" }
                    Link {
                        to: crate::routes::Route::Attestations { author: None },
                        class: "text-primary hover:underline",
                        "Show all"
                    }
                }
            }
            div { class: "flex flex-wrap items-center justify-between gap-2",
                div { class: "flex flex-wrap gap-1.5",
                    for (st, label) in [
                        (FeedStatusFilter::All, "All"),
                        (FeedStatusFilter::Valid, "Valid"),
                        (FeedStatusFilter::Verifying, "Verifying"),
                        (FeedStatusFilter::Invalid, "Invalid"),
                        (FeedStatusFilter::Revoked, "Revoked"),
                    ] {
                        button {
                            r#type: "button",
                            class: if filter_status == st {
                                "px-2.5 py-1 text-xs font-medium rounded-full bg-primary text-primary-foreground"
                            } else {
                                "px-2.5 py-1 text-xs font-medium rounded-full border border-border hover:bg-accent"
                            },
                            onclick: move |_| status_filter.set(st),
                            "{label}"
                        }
                    }
                }
                div { class: "flex items-center gap-2",
                    if auth_store::is_authenticated() {
                        label { class: "flex items-center gap-1.5 text-xs cursor-pointer select-none",
                            input {
                                r#type: "checkbox",
                                checked: only_trusted,
                                onchange: move |e| trusted_only.set(e.checked()),
                            }
                            "Trusted Attestors Only"
                        }
                    }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 px-2.5 py-1 text-xs rounded-lg border border-border hover:bg-accent cursor-pointer",
                        onclick: move |_| load_feed.call(()),
                        RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                        "Refresh"
                    }
                }
            }

            if *loading.read() {
                div { class: "py-12 text-center text-sm text-muted-foreground",
                    "Loading attestations..."
                }
            } else if let Some(err) = error.read().as_ref() {
                div { class: "p-4 rounded-lg bg-red-500/10 border border-red-500/20 text-sm text-red-500",
                    "{err}"
                }
            } else if filtered.is_empty() {
                div { class: "py-12 text-center text-sm text-muted-foreground border border-dashed border-border rounded-xl",
                    "No attestations match the current filters."
                }
            } else {
                div { class: "space-y-3",
                    for rec in filtered {
                        {
                            let attestor = rec.parsed.attestor_pubkey.clone();
                            let meta = profiles::get_profile_tracked(&attestor);
                            let name = meta
                                .as_ref()
                                .and_then(|m| m.display_name.clone().or_else(|| m.name.clone()))
                                .unwrap_or_else(|| format_npub_short(&attestor));
                            let validity = rec.parsed.effective_validity(now, None);
                            let dest = route_for_event(&rec.event);
                            rsx! {
                                Link {
                                    key: "{rec.parsed.event_id}",
                                    to: dest,
                                    class: "block p-4 rounded-xl border border-border bg-card hover:border-primary/40 transition space-y-2.5",
                                    div { class: "flex items-center justify-between gap-2",
                                        div { class: "flex items-center gap-2 min-w-0",
                                            UserAvatar {
                                                picture: meta.as_ref().and_then(|m| m.picture.clone()),
                                                name: name.clone(),
                                                class: "w-7 h-7 rounded-full shrink-0".to_string(),
                                                disc_class: "bg-accent text-foreground text-xs font-bold".to_string(),
                                                alt: "Attestor avatar".to_string(),
                                                author_pubkey: Some(attestor.clone()),
                                            }
                                            div { class: "min-w-0",
                                                div { class: "flex items-center gap-1.5 min-w-0",
                                                    span { class: "text-sm font-semibold truncate", "{name}" }
                                                    WotAuthorCue { author_pubkey: attestor.clone() }
                                                }
                                                div { class: "text-[11px] text-muted-foreground",
                                                    "{crate::utils::format::format_relative_time_or(rec.parsed.created_at, \"just now\")} · {format_validity_window(rec.parsed.valid_from, rec.parsed.valid_to)}"
                                                }
                                            }
                                        }
                                        div { class: "flex items-center gap-1.5 shrink-0",
                                            OtsProofPill { event_id_hex: rec.parsed.event_id.clone() }
                                            AttestationStatusBadge { validity }
                                        }
                                    }
                                    if let Some(ref aref) = rec.parsed.assertion_ref {
                                        AttestationTargetPreview { assertion_ref: aref.clone() }
                                    }
                                    if !rec.parsed.content.trim().is_empty() {
                                        p { class: "text-sm text-foreground/90 line-clamp-3 whitespace-pre-wrap break-words",
                                            "{rec.parsed.content}"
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

#[component]
fn AttestationsRequestsTab() -> Element {
    let mut requests = use_signal(Vec::<AttestationRequestRecord>::new);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut for_me_only = use_signal(|| false);
    let mut active_attest_target = use_signal(|| None::<(AssertionRef, String)>);
    let guard = use_stale_guard();

    let load_requests = use_callback(move |only_for_me: bool| {
        let stamp = guard.bump();
        loading.set(true);
        error.set(None);
        let target_pk = if only_for_me {
            auth_store::get_pubkey()
        } else {
            None
        };
        spawn(async move {
            match attestation_store::fetch_attestation_requests(target_pk.as_deref(), 80).await {
                Ok(list) => {
                    if guard.current() != stamp {
                        return;
                    }
                    for req in &list {
                        profiles::queue_profile_request(req.parsed.requester_pubkey.clone());
                    }
                    requests.set(list);
                    loading.set(false);
                }
                Err(e) => {
                    if guard.current() == stamp {
                        error.set(Some(e));
                        loading.set(false);
                    }
                }
            }
        });
    });

    use_effect(move || {
        let mine = *for_me_only.read();
        load_requests.call(mine);
    });

    rsx! {
        div { class: "space-y-4",
            div { class: "flex items-center justify-between gap-2 flex-wrap",
                div { class: "flex gap-1.5",
                    button {
                        r#type: "button",
                        class: if !*for_me_only.read() {
                            "px-3 py-1 text-xs font-medium rounded-full bg-primary text-primary-foreground"
                        } else {
                            "px-3 py-1 text-xs font-medium rounded-full border border-border hover:bg-accent"
                        },
                        onclick: move |_| for_me_only.set(false),
                        "All Open Requests"
                    }
                    if auth_store::is_authenticated() {
                        button {
                            r#type: "button",
                            class: if *for_me_only.read() {
                                "px-3 py-1 text-xs font-medium rounded-full bg-primary text-primary-foreground"
                            } else {
                                "px-3 py-1 text-xs font-medium rounded-full border border-border hover:bg-accent"
                            },
                            onclick: move |_| for_me_only.set(true),
                            "Requested From Me"
                        }
                    }
                }
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1 px-2.5 py-1 text-xs rounded-lg border border-border hover:bg-accent cursor-pointer",
                    onclick: move |_| load_requests.call(*for_me_only.read()),
                    RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                    "Refresh"
                }
            }

            if *loading.read() {
                div { class: "py-12 text-center text-sm text-muted-foreground",
                    "Loading attestation requests..."
                }
            } else if let Some(err) = error.read().as_ref() {
                div { class: "p-4 rounded-lg bg-red-500/10 border border-red-500/20 text-sm text-red-500",
                    "{err}"
                }
            } else if requests.read().is_empty() {
                div { class: "py-12 text-center text-sm text-muted-foreground border border-dashed border-border rounded-xl",
                    "No open attestation requests found."
                }
            } else {
                div { class: "space-y-3",
                    for req in requests.read().clone() {
                        {
                            let requester = req.parsed.requester_pubkey.clone();
                            let meta = profiles::get_profile_tracked(&requester);
                            let name = meta
                                .as_ref()
                                .and_then(|m| m.display_name.clone().or_else(|| m.name.clone()))
                                .unwrap_or_else(|| format_npub_short(&requester));
                            let detail_route = route_for_event(&req.event);
                            let target_ref = req.parsed.assertion_ref.clone();
                            let req_ref = nostrblue_protocol::attestations::assertion_ref_for_event(&req.event)
                                .value()
                                .to_string();
                            rsx! {
                                div {
                                    key: "{req.parsed.event_id}",
                                    class: "p-4 rounded-xl border border-border bg-card space-y-2.5",
                                    div { class: "flex items-start justify-between gap-2",
                                        div { class: "flex items-center gap-2 min-w-0",
                                            UserAvatar {
                                                picture: meta.as_ref().and_then(|m| m.picture.clone()),
                                                name: name.clone(),
                                                class: "w-7 h-7 rounded-full shrink-0".to_string(),
                                                disc_class: "bg-accent text-foreground text-xs font-bold".to_string(),
                                                alt: "Requester avatar".to_string(),
                                                author_pubkey: Some(requester.clone()),
                                            }
                                            div { class: "min-w-0",
                                                div { class: "text-sm font-semibold truncate", "{name}" }
                                                div { class: "text-[11px] text-muted-foreground",
                                                    "{crate::utils::format::format_relative_time_or(req.parsed.created_at, \"just now\")}"
                                                }
                                            }
                                        }
                                        div { class: "flex items-center gap-1.5 shrink-0",
                                            if cfg!(feature = "cashu") && req.parsed.cashu_token.is_some() {
                                                span { class: "inline-flex items-center gap-1 px-2 py-0.5 text-[11px] rounded-full bg-amber-500/15 text-amber-700 dark:text-amber-300 border border-amber-500/30 font-medium",
                                                    ZapOutlineIcon { class: "w-3 h-3".to_string() }
                                                    "Bounty attached"
                                                }
                                            }
                                            if *HAS_SIGNER.read() {
                                                button {
                                                    r#type: "button",
                                                    class: "px-2.5 py-1 text-xs font-medium rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                                    onclick: move |_| {
                                                        active_attest_target.set(Some((target_ref.clone(), req_ref.clone())));
                                                    },
                                                    "Attest"
                                                }
                                            }
                                        }
                                    }
                                    AttestationTargetPreview { assertion_ref: req.parsed.assertion_ref.clone() }
                                    if !req.parsed.content.trim().is_empty() {
                                        p { class: "text-sm text-foreground/90 whitespace-pre-wrap break-words",
                                            "{req.parsed.content}"
                                        }
                                    }
                                    div { class: "flex justify-end",
                                        Link {
                                            to: detail_route,
                                            class: "text-xs text-primary hover:underline",
                                            "Open request details →"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if let Some((target_ref, req_ref)) = active_attest_target.read().clone() {
                AttestModal {
                    assertion_ref: target_ref,
                    request_ref: Some(req_ref),
                    on_close: move |_| active_attest_target.set(None),
                }
            }
        }
    }
}

#[component]
fn AttestationsTrustTab() -> Element {
    let toast = consume_toast();
    let my_pubkey = auth_store::get_pubkey();
    let has_signer = *HAS_SIGNER.read();

    let mut policy_kind = use_signal(|| 1u16);
    let mut resolved_trusted = use_signal(Vec::<TrustedAttestorTrustReason>::new);
    let mut direct_attestors = use_signal(Vec::<String>::new);
    let mut attestor_query = use_signal(String::new);
    let enabled = use_signal(|| true);
    let participants = use_signal(Vec::<PublicKey>::new);
    let typeahead =
        use_profile_typeahead(attestor_query, enabled, participants, TypeaheadOptions::default());
    let mut saving_list = use_signal(|| false);

    // Proficiency state
    let mut my_proficiencies = use_signal(Vec::<u16>::new);
    let mut proficiency_statement = use_signal(String::new);
    let mut saving_proficiency = use_signal(|| false);

    // Kind-10040 Trusted Lists provider delegations
    let mut delegations = use_signal(Vec::<TrustedListDelegation>::new);
    let mut new_provider_input = use_signal(String::new);
    let mut new_provider_kind = use_signal(|| "all".to_string());
    let mut new_provider_relay = use_signal(String::new);
    let mut saving_delegation = use_signal(|| false);

    let trust_guard = use_stale_guard();

    // Load current policy, proficiencies, and kind-10040 delegations.
    use_effect(move || {
        let kind = *policy_kind.read();
        let Some(me) = auth_store::get_pubkey() else {
            return;
        };
        let stamp = trust_guard.bump();
        spawn(async move {
            if let Ok(trusted) = attestation_store::resolve_trusted_attestors(&me, kind).await {
                if trust_guard.is_stale(stamp) {
                    return;
                }
                let directs: Vec<String> = trusted
                    .iter()
                    .filter(|r| r.via_direct_list)
                    .map(|r| r.attestor_pubkey.clone())
                    .collect();
                for r in &trusted {
                    profiles::queue_profile_request(r.attestor_pubkey.clone());
                }
                direct_attestors.set(directs);
                resolved_trusted.set(trusted);
            }
            if let Ok(profs) = attestation_store::fetch_proficiencies_for_pubkey(&me).await {
                if trust_guard.is_stale(stamp) {
                    return;
                }
                my_proficiencies.set(profs);
            }
            if let Ok(Some(ev10040)) = attestation_store::fetch_user_kind_10040(&me).await {
                if trust_guard.is_stale(stamp) {
                    return;
                }
                delegations.set(nip85::parse_trusted_list_delegations(ev10040.tags.as_slice()));
            }
        });
    });

    if my_pubkey.is_none() {
        return rsx! {
            div { class: "p-8 text-center border border-dashed border-border rounded-xl text-sm text-muted-foreground",
                "Sign in to manage your Trusted Attestors, verification proficiency, and kind-10040 Trusted Lists providers."
            }
        };
    }

    let search_hits = typeahead.results();
    let show_hits = !attestor_query.read().trim().is_empty() && !search_hits.is_empty();

    rsx! {
        div { class: "space-y-6",
            // Section 1: Trusted Attestors per Assertion Kind (kind 30392)
            section { class: "p-5 rounded-xl border border-border bg-card space-y-4",
                div {
                    h2 { class: "text-base font-bold", "Trusted Attestors (Kind 30392)" }
                    p { class: "text-xs text-muted-foreground",
                        "Choose which attestors you directly trust for each Nostr event kind."
                    }
                }
                div { class: "flex flex-wrap gap-1.5",
                    for (k, label) in COMMON_ASSERTION_KINDS {
                        button {
                            r#type: "button",
                            class: if *policy_kind.read() == *k {
                                "px-2.5 py-1 text-xs font-medium rounded-full bg-primary text-primary-foreground"
                            } else {
                                "px-2.5 py-1 text-xs font-medium rounded-full border border-border hover:bg-accent"
                            },
                            onclick: move |_| policy_kind.set(*k),
                            "Kind {k} · {label}"
                        }
                    }
                }
                if has_signer {
                    div { class: "space-y-2",
                        input {
                            r#type: "text",
                            class: "w-full px-3 py-2 text-sm bg-background border border-border rounded-lg",
                            placeholder: "Add trusted attestor by name, NIP-05, or npub...",
                            value: "{attestor_query}",
                            oninput: move |e| attestor_query.set(e.value()),
                        }
                        if show_hits {
                            div { class: "max-h-44 overflow-y-auto scrollbar-styled rounded-lg border border-border bg-background divide-y divide-border",
                                for hit in search_hits.into_iter().take(6) {
                                    {
                                        let pk_hex = hit.pubkey.to_hex();
                                        let display = hit.get_display_name();
                                        let pk_add = pk_hex.clone();
                                        rsx! {
                                            button {
                                                key: "{pk_hex}",
                                                r#type: "button",
                                                class: "w-full px-3 py-2 flex items-center gap-2 text-left hover:bg-accent",
                                                onclick: move |_| {
                                                    let mut list = direct_attestors.write();
                                                    if !list.contains(&pk_add) {
                                                        list.push(pk_add.clone());
                                                    }
                                                    drop(list);
                                                    attestor_query.set(String::new());
                                                },
                                                span { class: "text-xs font-medium truncate", "{display}" }
                                                span { class: "text-[11px] font-mono text-muted-foreground ml-auto",
                                                    "{format_npub_short(&pk_hex)}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                div { class: "space-y-2",
                    div { class: "text-xs font-medium text-muted-foreground",
                        "Direct Trusted Attestors ({direct_attestors.read().len()})"
                    }
                    if direct_attestors.read().is_empty() {
                        p { class: "text-xs text-muted-foreground", "None configured for this kind yet." }
                    } else {
                        div { class: "flex flex-wrap gap-1.5",
                            for pk in direct_attestors.read().clone() {
                                {
                                    let pk_rm = pk.clone();
                                    let meta = profiles::get_profile_tracked(&pk);
                                    let name = meta
                                        .as_ref()
                                        .and_then(|m| m.display_name.clone().or_else(|| m.name.clone()))
                                        .unwrap_or_else(|| format_npub_short(&pk));
                                    rsx! {
                                        span {
                                            key: "{pk}",
                                            class: "inline-flex items-center gap-1.5 px-2.5 py-1 text-xs rounded-full bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border border-emerald-500/30",
                                            "{name}"
                                            if has_signer {
                                                button {
                                                    r#type: "button",
                                                    class: "hover:text-destructive",
                                                    onclick: move |_| {
                                                        direct_attestors.write().retain(|p| p != &pk_rm);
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
                if resolved_trusted.read().iter().any(|r| !r.provider_pubkeys.is_empty()) {
                    div { class: "pt-2 border-t border-border space-y-1.5",
                        div { class: "text-xs font-medium text-muted-foreground",
                            "Also trusted via kind-10040 Providers"
                        }
                        div { class: "flex flex-wrap gap-1.5",
                            for r in resolved_trusted.read().iter().filter(|r| !r.provider_pubkeys.is_empty()) {
                                span {
                                    key: "prov-{r.attestor_pubkey}",
                                    class: "px-2 py-0.5 text-xs rounded-full bg-teal-500/15 text-teal-700 dark:text-teal-300 border border-teal-500/30",
                                    "{format_npub_short(&r.attestor_pubkey)} ({r.provider_pubkeys.len()} provider)"
                                }
                            }
                        }
                    }
                }
                if has_signer {
                    div { class: "flex justify-end",
                        button {
                            r#type: "button",
                            class: "px-4 py-1.5 text-xs font-medium rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50",
                            disabled: *saving_list.read(),
                            onclick: move |_| {
                                let k = *policy_kind.read();
                                let list = direct_attestors.read().clone();
                                saving_list.set(true);
                                spawn(async move {
                                    match attestation_store::publish_trusted_attestors_list(k, &list).await {
                                        Ok(_) => {
                                            toast.success(
                                                format!("Saved Trusted Attestors list for kind {k}"),
                                                ToastOptions::new().duration(Duration::from_secs(3)).permanent(false),
                                            );
                                        }
                                        Err(e) => {
                                            toast.error(
                                                format!("Failed to save list: {e}"),
                                                ToastOptions::new().duration(Duration::from_secs(4)).permanent(false),
                                            );
                                        }
                                    }
                                    saving_list.set(false);
                                });
                            },
                            if *saving_list.read() { "Publishing..." } else { "Save Trusted Attestors List" }
                        }
                    }
                }
            }

            // Section 2: Own Attestor Proficiency (dual-write 30392 + 11871)
            section { class: "p-5 rounded-xl border border-border bg-card space-y-4",
                div {
                    h2 { class: "text-base font-bold", "My Attestor Proficiency (Kind 30392 + 11871)" }
                    p { class: "text-xs text-muted-foreground",
                        "Advertise which Nostr event kinds you are willing and qualified to attest."
                    }
                }
                div { class: "flex flex-wrap gap-2",
                    for (k, label) in COMMON_ASSERTION_KINDS {
                        {
                            let selected = my_proficiencies.read().contains(k);
                            let k_val = *k;
                            rsx! {
                                button {
                                    key: "prof-{k_val}",
                                    r#type: "button",
                                    class: if selected {
                                        "px-3 py-1.5 text-xs font-medium rounded-lg bg-sky-500/20 text-sky-700 dark:text-sky-300 border border-sky-500/40"
                                    } else {
                                        "px-3 py-1.5 text-xs font-medium rounded-lg border border-border hover:bg-accent"
                                    },
                                    disabled: !has_signer,
                                    onclick: move |_| {
                                        let mut cur = my_proficiencies.write();
                                        if let Some(pos) = cur.iter().position(|x| *x == k_val) {
                                            cur.remove(pos);
                                        } else {
                                            cur.push(k_val);
                                        }
                                    },
                                    if selected { "✓ Kind {k_val} · {label}" } else { "+ Kind {k_val} · {label}" }
                                }
                            }
                        }
                    }
                }
                if has_signer {
                    textarea {
                        class: "w-full px-3 py-2 text-sm bg-background border border-border rounded-lg resize-none",
                        rows: 2,
                        placeholder: "Optional verification statement or criteria...",
                        value: "{proficiency_statement}",
                        oninput: move |e| proficiency_statement.set(e.value()),
                    }
                    div { class: "flex justify-end",
                        button {
                            r#type: "button",
                            class: "px-4 py-1.5 text-xs font-medium rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50",
                            disabled: *saving_proficiency.read() || my_proficiencies.read().is_empty(),
                            onclick: move |_| {
                                let kinds = my_proficiencies.read().clone();
                                let stmt = proficiency_statement.read().trim().to_string();
                                saving_proficiency.set(true);
                                spawn(async move {
                                    match attestation_store::publish_proficiency_declaration(&kinds, &stmt).await {
                                        Ok(_) => {
                                            toast.success(
                                                "Published attestor proficiency declaration".to_string(),
                                                ToastOptions::new().duration(Duration::from_secs(3)).permanent(false),
                                            );
                                        }
                                        Err(e) => {
                                            toast.error(
                                                format!("Failed to publish proficiency: {e}"),
                                                ToastOptions::new().duration(Duration::from_secs(4)).permanent(false),
                                            );
                                        }
                                    }
                                    saving_proficiency.set(false);
                                });
                            },
                            if *saving_proficiency.read() { "Publishing..." } else { "Publish Proficiency" }
                        }
                    }
                }
            }

            // Section 3: Kind-10040 Trusted Lists Provider Delegations (lossless merge)
            section { class: "p-5 rounded-xl border border-border bg-card space-y-4",
                div {
                    h2 { class: "text-base font-bold", "Trusted Lists Service Providers (NIP-85 Kind 10040)" }
                    p { class: "text-xs text-muted-foreground",
                        "Delegate trusted-attestor list curation to NIP-85 / Trusted Lists providers (30392–30395). Unrelated NIP-85 rows (such as 30382 rank providers) are always preserved."
                    }
                }
                if delegations.read().is_empty() {
                    p { class: "text-xs text-muted-foreground", "No Trusted Lists provider delegations configured." }
                } else {
                    div { class: "space-y-2",
                        for del in delegations.read().clone() {
                            {
                                let d_rm = del.clone();
                                let scope_label = match del.assertion_kind {
                                    Some(k) => format!("Kind {} ({})", k, content_label_for_kind(k)),
                                    None => "All kinds".to_string(),
                                };
                                rsx! {
                                    div {
                                        key: "{del.list_kind}-{del.assertion_kind:?}-{del.provider_pubkey}",
                                        class: "flex items-center justify-between gap-2 p-2.5 rounded-lg bg-muted/40 border border-border text-xs",
                                        div { class: "min-w-0",
                                            div { class: "font-mono font-medium truncate",
                                                "{format_npub_short(&del.provider_pubkey)}"
                                            }
                                            div { class: "text-muted-foreground",
                                                "List kind {del.list_kind} · {scope_label}"
                                                if let Some(ref relay) = del.relay_hint {
                                                    " · {relay}"
                                                }
                                            }
                                        }
                                        if has_signer {
                                            button {
                                                r#type: "button",
                                                class: "px-2 py-1 text-red-500 hover:bg-red-500/10 rounded",
                                                disabled: *saving_delegation.read(),
                                                onclick: move |_| {
                                                    let rm = d_rm.clone();
                                                    saving_delegation.set(true);
                                                    spawn(async move {
                                                        match attestation_store::update_trusted_list_provider_delegation(
                                                            rm.list_kind,
                                                            rm.assertion_kind,
                                                            &rm.provider_pubkey,
                                                            rm.relay_hint.as_deref(),
                                                            false,
                                                        )
                                                        .await
                                                        {
                                                            Ok(ev) => {
                                                                delegations.set(nip85::parse_trusted_list_delegations(ev.tags.as_slice()));
                                                                toast.success(
                                                                    "Removed provider delegation".to_string(),
                                                                    ToastOptions::new().duration(Duration::from_secs(3)).permanent(false),
                                                                );
                                                            }
                                                            Err(e) => {
                                                                toast.error(
                                                                    format!("Failed to update kind 10040: {e}"),
                                                                    ToastOptions::new().duration(Duration::from_secs(4)).permanent(false),
                                                                );
                                                            }
                                                        }
                                                        saving_delegation.set(false);
                                                    });
                                                },
                                                "Remove"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if has_signer {
                    div { class: "grid grid-cols-1 sm:grid-cols-3 gap-2 pt-2 border-t border-border",
                        input {
                            r#type: "text",
                            class: "px-3 py-2 text-xs font-mono bg-background border border-border rounded-lg",
                            placeholder: "Provider npub or 64-hex pubkey",
                            value: "{new_provider_input}",
                            oninput: move |e| new_provider_input.set(e.value()),
                        }
                        select {
                            class: "px-3 py-2 text-xs bg-background border border-border rounded-lg",
                            value: "{new_provider_kind}",
                            onchange: move |e| new_provider_kind.set(e.value()),
                            option { value: "all", "Scope: All kinds (bare 30392)" }
                            for (k, label) in COMMON_ASSERTION_KINDS {
                                option { value: "{k}", "Kind {k} — {label}" }
                            }
                        }
                        input {
                            r#type: "text",
                            class: "px-3 py-2 text-xs bg-background border border-border rounded-lg",
                            placeholder: "Optional relay hint (wss://...)",
                            value: "{new_provider_relay}",
                            oninput: move |e| new_provider_relay.set(e.value()),
                        }
                    }
                    div { class: "flex justify-end",
                        button {
                            r#type: "button",
                            class: "px-4 py-1.5 text-xs font-medium rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50",
                            disabled: *saving_delegation.read() || new_provider_input.read().trim().is_empty(),
                            onclick: move |_| {
                                let raw_pk = new_provider_input.read().trim().to_string();
                                let Ok(parsed_pk) = PublicKey::parse(&raw_pk) else {
                                    toast.error(
                                        "Invalid provider pubkey (enter npub or 64-hex)".to_string(),
                                        ToastOptions::new().duration(Duration::from_secs(3)).permanent(false),
                                    );
                                    return;
                                };
                                let scope_str = new_provider_kind.read().clone();
                                let scope_kind = if scope_str == "all" {
                                    None
                                } else {
                                    scope_str.parse::<u16>().ok()
                                };
                                let hint_str = new_provider_relay.read().trim().to_string();
                                let hint_opt = if hint_str.is_empty() { None } else { Some(hint_str) };
                                saving_delegation.set(true);
                                spawn(async move {
                                    match attestation_store::update_trusted_list_provider_delegation(
                                        30392,
                                        scope_kind,
                                        &parsed_pk.to_hex(),
                                        hint_opt.as_deref(),
                                        true,
                                    )
                                    .await
                                    {
                                        Ok(ev) => {
                                            delegations.set(nip85::parse_trusted_list_delegations(ev.tags.as_slice()));
                                            new_provider_input.set(String::new());
                                            new_provider_relay.set(String::new());
                                            toast.success(
                                                "Added Trusted Lists provider delegation".to_string(),
                                                ToastOptions::new().duration(Duration::from_secs(3)).permanent(false),
                                            );
                                        }
                                        Err(e) => {
                                            toast.error(
                                                format!("Failed to update kind 10040: {e}"),
                                                ToastOptions::new().duration(Duration::from_secs(4)).permanent(false),
                                            );
                                        }
                                    }
                                    saving_delegation.set(false);
                                });
                            },
                            if *saving_delegation.read() { "Saving..." } else { "Add Provider Delegation" }
                        }
                    }
                }
            }
        }
    }
}

/// Private "Inspect / Verify Anything" workbench:
/// Paste any `nevent1...`, `note1...`, `naddr1...`, `npub1...`, or hex ID to inspect
/// live target metadata, NIP-03 Bitcoin OTS proofs, `kind 31871` attestations, and `kind 34259` star ratings.
#[component]
fn AttestationsVerifyTab(
    #[props(default = false)] highlight_attest_prompt: bool,
    #[props(default)] on_dismiss_prompt: Option<EventHandler<()>>,
) -> Element {
    let mut query = use_signal(String::new);
    let mut active_ref = use_signal(|| None::<AssertionRef>);
    let mut active_event_id_for_ots = use_signal(|| None::<String>);
    let mut active_rating_target = use_signal(|| None::<(RatingMark, String)>);
    let mut attestations = use_signal(Vec::<AttestationRecord>::new);
    let mut loading = use_signal(|| false);
    let mut parse_err = use_signal(|| None::<String>);
    let mut show_attest_modal = use_signal(|| false);
    let guard = use_stale_guard();

    let run_inspect = move |_| {
        let raw = query.read().trim().trim_start_matches("nostr:").to_string();
        if raw.is_empty() {
            return;
        }
        parse_err.set(None);
        let parsed: Option<(AssertionRef, Option<String>, (RatingMark, String))> =
            if let Ok(nip19) = Nip19::from_bech32(&raw) {
                match nip19 {
                    Nip19::EventId(id) => {
                        let hex = id.to_hex();
                        Some((
                            AssertionRef::EventId(hex.clone()),
                            Some(hex.clone()),
                            (RatingMark::Event, hex),
                        ))
                    }
                    Nip19::Event(ev) => {
                        let hex = ev.event_id.to_hex();
                        Some((
                            AssertionRef::EventId(hex.clone()),
                            Some(hex.clone()),
                            (RatingMark::Event, hex),
                        ))
                    }
                    Nip19::Coordinate(c) => {
                        let coord = format!(
                            "{}:{}:{}",
                            c.coordinate.kind.as_u16(),
                            c.coordinate.public_key.to_hex(),
                            c.coordinate.identifier
                        );
                        let mark = match c.coordinate.kind.as_u16() {
                            30023 => RatingMark::Recipes,
                            37515 => RatingMark::Places,
                            30402 => RatingMark::Products,
                            30040 => RatingMark::Books,
                            _ => RatingMark::Event,
                        };
                        Some((AssertionRef::Address(coord.clone()), None, (mark, coord)))
                    }
                    Nip19::Pubkey(pk) => {
                        let hex = pk.to_hex();
                        Some((
                            AssertionRef::Address(format!("0:{hex}:")),
                            None,
                            (RatingMark::Profile, hex),
                        ))
                    }
                    Nip19::Profile(p) => {
                        let hex = p.public_key.to_hex();
                        Some((
                            AssertionRef::Address(format!("0:{hex}:")),
                            None,
                            (RatingMark::Profile, hex),
                        ))
                    }
                    _ => None,
                }
            } else if raw.len() == 64 && raw.chars().all(|c| c.is_ascii_hexdigit()) {
                let hex = raw.to_ascii_lowercase();
                Some((
                    AssertionRef::EventId(hex.clone()),
                    Some(hex.clone()),
                    (RatingMark::Event, hex),
                ))
            } else if raw.contains(':') && raw.split(':').count() >= 3 {
                Some((
                    AssertionRef::Address(raw.clone()),
                    None,
                    (RatingMark::Event, raw.clone()),
                ))
            } else {
                None
            };

        let Some((aref, ots_eid, rating_pair)) = parsed else {
            parse_err.set(Some(
                "Paste a valid nevent1..., note1..., naddr1..., npub1..., or 64-char event hex ID."
                    .to_string(),
            ));
            return;
        };

        let stamp = guard.bump();
        active_ref.set(Some(aref.clone()));
        active_event_id_for_ots.set(ots_eid);
        active_rating_target.set(Some(rating_pair));
        loading.set(true);
        spawn(async move {
            if let Ok(recs) = attestation_store::fetch_attestations_for_ref(&aref).await
                && !guard.is_stale(stamp)
            {
                for r in &recs {
                    profiles::queue_profile_request(r.parsed.attestor_pubkey.clone());
                }
                attestations.set(recs);
            }
            if !guard.is_stale(stamp) {
                loading.set(false);
            }
        });
    };

    let now = crate::platform::timestamp::now_secs();

    rsx! {
        div { class: "space-y-5",
            if highlight_attest_prompt {
                div { class: "p-3.5 rounded-2xl border border-primary/40 bg-primary/8 flex items-center justify-between gap-3",
                    div { class: "flex items-center gap-2.5 min-w-0",
                        div { class: "w-8 h-8 rounded-full nb-orb-surface text-primary flex items-center justify-center shrink-0",
                            ShieldIcon { class: "w-4 h-4".to_string() }
                        }
                        div { class: "min-w-0",
                            p { class: "text-xs font-semibold text-foreground",
                                "Create an Attestation"
                            }
                            p { class: "text-xs text-muted-foreground",
                                "Paste any Nostr address or event ID below, click Inspect Proofs, then choose Attest Target."
                            }
                        }
                    }
                    if let Some(dismiss) = on_dismiss_prompt {
                        button {
                            r#type: "button",
                            class: "px-2.5 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer shrink-0",
                            onclick: move |_| dismiss.call(()),
                            "Got it"
                        }
                    }
                }
            }
            div { class: "p-4 sm:p-5 rounded-2xl border border-border bg-card space-y-3",
                div {
                    h2 { class: "text-sm font-bold text-foreground flex items-center gap-2",
                        SearchIcon { class: "w-4 h-4 text-primary".to_string() }
                        "Inspect & Verify Anything Privately"
                    }
                    p { class: "text-xs text-muted-foreground mt-0.5",
                        "Paste any Nostr event, article, place, recipe, product, or profile ID to check Web-of-Trust attestations, Bitcoin OpenTimestamps proofs, and community star ratings."
                    }
                }
                div { class: "flex flex-col sm:flex-row gap-2",
                    input {
                        class: "flex-1 px-3 py-2 text-xs sm:text-sm rounded-lg border border-border bg-background font-mono focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                        r#type: "text",
                        placeholder: "nevent1..., note1..., naddr1..., npub1..., or 64-hex event ID",
                        value: "{query}",
                        oninput: move |e| query.set(e.value()),
                    }
                    button {
                        r#type: "button",
                        class: "px-4 py-2 rounded-lg text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 cursor-pointer shrink-0",
                        onclick: run_inspect,
                        "Inspect Proofs"
                    }
                }
                if let Some(ref err) = *parse_err.read() {
                    p { class: "text-xs text-destructive font-medium", "{err}" }
                }
            }

            if let Some(ref aref) = *active_ref.read() {
                div { class: "space-y-4",
                    // Live Target Embed + OTS Anchor
                    div { class: "p-4 rounded-2xl border border-border bg-card space-y-3",
                        div { class: "flex flex-wrap items-center justify-between gap-2",
                            h3 { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                                "Target & Bitcoin Timestamp Proof"
                            }
                            div { class: "flex items-center gap-2 flex-wrap",
                                if let Some(ref eid) = *active_event_id_for_ots.read() {
                                    OtsProofPill {
                                        event_id_hex: eid.clone(),
                                        auto_verify: true,
                                        allow_stamp: true,
                                    }
                                }
                                if *HAS_SIGNER.read() {
                                    button {
                                        r#type: "button",
                                        class: "px-3 py-1 rounded-full text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 cursor-pointer",
                                        onclick: move |_| show_attest_modal.set(true),
                                        "Attest Target"
                                    }
                                }
                            }
                        }
                        AttestationTargetPreview { assertion_ref: aref.clone() }
                    }

                    // Kind 31871 Attestations
                    div { class: "p-4 rounded-2xl border border-border bg-card space-y-3",
                        h3 { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                            "Attestations ({attestations.read().len()})"
                        }
                        if *loading.read() {
                            p { class: "text-xs text-muted-foreground", "Checking relays for attestations..." }
                        } else if attestations.read().is_empty() {
                            p { class: "text-xs text-muted-foreground", "No kind 31871 attestations found for this target yet." }
                        } else {
                            div { class: "space-y-2.5",
                                for rec in attestations.read().iter() {
                                    {
                                        let validity = rec.parsed.effective_validity(now, None);
                                        let pk = rec.parsed.attestor_pubkey.clone();
                                        let meta = profiles::get_profile_tracked(&pk);
                                        let name = meta
                                            .as_ref()
                                            .and_then(|m| m.display_name.clone().or_else(|| m.name.clone()))
                                            .unwrap_or_else(|| format_npub_short(&pk));
                                        rsx! {
                                            div {
                                                key: "{rec.parsed.event_id}",
                                                class: "p-3 rounded-xl border border-border/70 bg-background space-y-1.5",
                                                div { class: "flex items-center justify-between gap-2",
                                                    div { class: "flex items-center gap-1.5 min-w-0",
                                                        span { class: "text-xs font-semibold truncate", "{name}" }
                                                        WotAuthorCue { author_pubkey: pk }
                                                    }
                                                    AttestationStatusBadge { validity, compact: true }
                                                }
                                                if !rec.parsed.content.trim().is_empty() {
                                                    p { class: "text-xs text-foreground/90 whitespace-pre-wrap",
                                                        "{rec.parsed.content}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Kind 34259 Mainstream Star Ratings
                    if let Some((ref mark, ref target_key)) = *active_rating_target.read() {
                        div { class: "p-4 rounded-2xl border border-border bg-card space-y-3",
                            div { class: "flex items-center justify-between gap-2 flex-wrap",
                                h3 { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                                    "Community Star Ratings (Kind 34259)"
                                }
                                EntityRatingSummary {
                                    mark: mark.clone(),
                                    target: target_key.clone(),
                                    target_event_id: active_event_id_for_ots.read().clone(),
                                }
                            }
                            EntityRatingsList {
                                mark: mark.clone(),
                                target: target_key.clone(),
                            }
                        }
                    }
                }

                if *show_attest_modal.read() {
                    AttestModal {
                        assertion_ref: aref.clone(),
                        on_close: move |_| show_attest_modal.set(false),
                    }
                }
            }
        }
    }
}

/// NIP-OA Owner-to-Agent Relay Auth Attestation Manager (inside `Trust & Agents`).
#[component]
fn AgentAuthPanel() -> Element {
    let toast = consume_toast();
    let current_pk = auth_store::get_pubkey();
    let mut paste_input = use_signal(String::new);
    let mut agent_npub_input = use_signal(String::new);
    let mut expiry_days = use_signal(|| 30u64);
    let mut generated_json = use_signal(|| None::<String>);

    use_effect(move || {
        agent_attestation_store::ensure_restored_for_current_account();
    });

    let held = HELD_AGENT_ATTESTATION.read().clone();
    let now = crate::platform::timestamp::now_secs();

    rsx! {
        div { class: "p-4 sm:p-5 rounded-2xl border border-border bg-card space-y-4",
            div { class: "flex items-start justify-between gap-2",
                div {
                    h2 { class: "text-sm font-bold text-foreground flex items-center gap-2",
                        KeyIcon { class: "w-4 h-4 text-primary".to_string() }
                        "NIP-OA Owner-to-Agent Relay Auth"
                    }
                    p { class: "text-xs text-muted-foreground mt-0.5",
                        "Hold a BIP-340 credential from an owner key to attach [\"auth\", ...] automatically on NIP-42 relay authentication, or sign a credential for one of your agents."
                    }
                }
            }

            // Section 1: Held credential for THIS active account
            if let Some(ref my_pk) = current_pk {
                div { class: "p-3.5 rounded-xl border border-border/80 bg-background space-y-2.5",
                    div { class: "flex items-center justify-between gap-2",
                        span { class: "text-xs font-semibold text-foreground flex items-center gap-1.5",
                            LockIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                            "Held Credential for Active Account"
                        }
                        if let Some(ref att) = held {
                            {
                                let valid_now = att.is_valid_at(now, Some(22242));
                                rsx! {
                                    span {
                                        class: if valid_now {
                                            "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[10px] font-semibold bg-emerald-500/15 text-emerald-600 dark:text-emerald-400"
                                        } else {
                                            "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[10px] font-semibold bg-amber-500/15 text-amber-600 dark:text-amber-400"
                                        },
                                        if valid_now {
                                            CheckCircleIcon { class: "w-3 h-3".to_string() }
                                            "Active on NIP-42 AUTH"
                                        } else {
                                            "Expired / Not Yet Valid"
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if let Some(ref att) = held {
                        div { class: "flex items-center justify-between gap-2 text-xs text-muted-foreground",
                            div { class: "min-w-0 space-y-0.5",
                                p { class: "truncate",
                                    "Owner: "
                                    span { class: "font-mono text-foreground", "{format_npub_short(&att.owner_pubkey_hex)}" }
                                }
                                p { class: "font-mono text-[11px] truncate",
                                    if att.conditions.is_empty() { "Conditions: unrestricted" } else { "Conditions: {att.conditions}" }
                                }
                            }
                            button {
                                r#type: "button",
                                class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 cursor-pointer shrink-0",
                                title: "Remove held credential",
                                onclick: {
                                    let pk = my_pk.clone();
                                    move |_| agent_attestation_store::remove_held_attestation(&pk)
                                },
                                TrashBinIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                    } else {
                        div { class: "flex flex-col sm:flex-row gap-2",
                            input {
                                class: "flex-1 px-3 py-1.5 text-xs font-mono rounded-lg border border-border bg-background",
                                r#type: "text",
                                placeholder: "Paste NIP-OA JSON or [\"auth\", owner_hex, conditions, sig_hex]",
                                value: "{paste_input}",
                                oninput: move |e| paste_input.set(e.value()),
                            }
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 rounded-lg text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 cursor-pointer shrink-0",
                                onclick: {
                                    let pk = my_pk.clone();
                                    let t = toast;
                                    move |_| {
                                        let raw = paste_input.read().clone();
                                        match OwnerAttestation::parse_user_input(&raw)
                                            .and_then(|att| agent_attestation_store::store_held_attestation(&pk, att))
                                        {
                                            Ok(_) => {
                                                paste_input.set(String::new());
                                                t.success(
                                                    "Credential verified & stored".to_string(),
                                                    ToastOptions::new()
                                                        .description("BIP-340 Schnorr proof valid; active for NIP-42 AUTH")
                                                        .duration(Duration::from_secs(3))
                                                        .permanent(false),
                                                );
                                            }
                                            Err(err) => {
                                                t.error(
                                                    "Verification failed".to_string(),
                                                    ToastOptions::new()
                                                        .description(err)
                                                        .duration(Duration::from_secs(3))
                                                        .permanent(false),
                                                );
                                            }
                                        }
                                    }
                                },
                                "Verify & Activate"
                            }
                        }
                    }
                }

                // Section 2: Sign a new credential for an Agent key (requires local Keys signer)
                if signer::is_active_signer_local() {
                    div { class: "p-3.5 rounded-xl border border-border/80 bg-background space-y-2.5",
                        span { class: "text-xs font-semibold text-foreground block",
                            "Authorize an Agent Key (Owner Signer)"
                        }
                        div { class: "flex flex-col sm:flex-row gap-2",
                            input {
                                class: "flex-1 px-3 py-1.5 text-xs font-mono rounded-lg border border-border bg-background",
                                r#type: "text",
                                placeholder: "Agent npub1... or 64-hex pubkey",
                                value: "{agent_npub_input}",
                                oninput: move |e| agent_npub_input.set(e.value()),
                            }
                            select {
                                class: "px-2.5 py-1.5 text-xs rounded-lg border border-border bg-background",
                                value: "{expiry_days}",
                                onchange: move |e| {
                                    if let Ok(d) = e.value().parse::<u64>() {
                                        expiry_days.set(d);
                                    }
                                },
                                option { value: "7", "7 days (kind=22242)" }
                                option { value: "30", "30 days (kind=22242)" }
                                option { value: "365", "1 year (kind=22242)" }
                            }
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 rounded-lg text-xs font-semibold border border-border hover:bg-accent cursor-pointer shrink-0",
                                onclick: move |_| {
                                    let Some(signer::SignerType::Keys(keys)) = signer::get_signer() else {
                                        return;
                                    };
                                    let agent_raw = agent_npub_input.read().trim().to_string();
                                    let days = *expiry_days.read();
                                    let now_ts = crate::platform::timestamp::now_secs();
                                    let conds = AttestationConditions::format_canonical(
                                        Some(22242),
                                        Some(now_ts.saturating_sub(60)),
                                        Some(now_ts + days * 86_400),
                                    );
                                    match sign_owner_attestation(&keys, &agent_raw, &conds) {
                                        Ok(att) => {
                                            let tag_arr = att.to_auth_tag().as_slice().to_vec();
                                            if let Ok(json) = serde_json::to_string(&tag_arr) {
                                                generated_json.set(Some(json));
                                            }
                                        }
                                        Err(err) => {
                                            toast.error(
                                                "Signing failed".to_string(),
                                                ToastOptions::new()
                                                    .description(err)
                                                    .duration(Duration::from_secs(3))
                                                    .permanent(false),
                                            );
                                        }
                                    }
                                },
                                "Generate Tag"
                            }
                        }
                        if let Some(ref json) = *generated_json.read() {
                            div { class: "p-2.5 rounded-lg bg-muted/50 flex items-center justify-between gap-2",
                                code { class: "text-[11px] font-mono break-all text-foreground", "{json}" }
                                button {
                                    r#type: "button",
                                    class: "p-1.5 rounded hover:bg-accent text-muted-foreground hover:text-foreground shrink-0 cursor-pointer",
                                    title: "Copy NIP-OA auth tag",
                                    onclick: {
                                        let txt = json.clone();
                                        let t = toast;
                                        move |_| {
                                            let txt = txt.clone();
                                            spawn(async move {
                                                if copy_to_clipboard(&txt).await.is_ok() {
                                                    t.success("Copied".to_string(), ToastOptions::new().description("NIP-OA auth tag copied").duration(Duration::from_secs(2)).permanent(false));
                                                }
                                            });
                                        }
                                    },
                                    CopyIcon { class: "w-4 h-4".to_string() }
                                }
                            }
                        }
                    }
                }
            } else {
                p { class: "text-xs text-muted-foreground", "Sign in to manage NIP-OA agent credentials." }
            }
        }
    }
}
