//! `/attestations` workspace: Feed, Requests, and Trust & Proficiency management.

use crate::components::attestations::{
    badges::format_validity_window, AttestModal, AttestationStatusBadge,
};
use crate::components::{ClientInitializing, UserAvatar};
use crate::hooks::use_profile_typeahead::{use_profile_typeahead, TypeaheadOptions};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::stores::nostr_client::{CLIENT_INITIALIZED, HAS_SIGNER};
use crate::stores::social::attestation_store::{
    self, AttestationRecord, AttestationRequestRecord, TrustedAttestorTrustReason,
};
use crate::stores::social::wot_store;
use crate::stores::{auth_store, profiles};
use crate::utils::format::truncate_pubkey;
use crate::utils::route_for_kind::{content_label_for_kind, route_for_event};
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostr::key::PublicKey;
use nostrblue_protocol::attestations::{AssertionRef, EffectiveValidity};
use nostrblue_protocol::nip85::{self, TrustedListDelegation};
use std::collections::HashSet;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
enum AttestationsTab {
    Feed,
    Requests,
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

    if !*CLIENT_INITIALIZED.read() {
        return rsx! { ClientInitializing {} };
    }

    let author_filter = author
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    rsx! {
        div { class: "min-h-screen max-w-4xl mx-auto pb-20",
            div { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-sm border-b border-border px-4 py-3",
                div { class: "flex items-center justify-between gap-3",
                    div {
                        h1 { class: "text-xl font-bold flex items-center gap-2",
                            span { "🛡" }
                            "Attestations"
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Web-of-Trust verifications, requests, and Trusted Lists"
                        }
                    }
                }
                div { class: "flex gap-1 mt-3",
                    for (tab, label) in [
                        (AttestationsTab::Feed, "Feed"),
                        (AttestationsTab::Requests, "Requests"),
                        (AttestationsTab::Trust, "Trust & Proficiency"),
                    ] {
                        button {
                            r#type: "button",
                            class: if *active_tab.read() == tab {
                                "px-3 py-1.5 text-sm font-medium rounded-lg bg-primary text-primary-foreground transition"
                            } else {
                                "px-3 py-1.5 text-sm font-medium rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition"
                            },
                            onclick: move |_| active_tab.set(tab),
                            "{label}"
                        }
                    }
                }
            }

            div { class: "p-4",
                match *active_tab.read() {
                    AttestationsTab::Feed => rsx! { AttestationsFeedTab { author_filter } },
                    AttestationsTab::Requests => rsx! { AttestationsRequestsTab {} },
                    AttestationsTab::Trust => rsx! { AttestationsTrustTab {} },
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
                tset.contains(&rec.parsed.attestor_pubkey)
                    || wot_store::is_known_or_trusted(&rec.parsed.attestor_pubkey)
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
                    span { "Showing attestations issued by {truncate_pubkey(pk)}" }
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
                        class: "px-2.5 py-1 text-xs rounded-lg border border-border hover:bg-accent",
                        onclick: move |_| load_feed.call(()),
                        "↻ Refresh"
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
                                .unwrap_or_else(|| truncate_pubkey(&attestor));
                            let validity = rec.parsed.effective_validity(now, None);
                            let dest = route_for_event(&rec.event);
                            rsx! {
                                Link {
                                    key: "{rec.parsed.event_id}",
                                    to: dest,
                                    class: "block p-4 rounded-xl border border-border bg-card hover:bg-accent/20 transition space-y-2",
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
                                                div { class: "text-sm font-semibold truncate", "{name}" }
                                                div { class: "text-[11px] text-muted-foreground",
                                                    "{crate::utils::format::format_relative_time_or(rec.parsed.created_at, \"just now\")} · {format_validity_window(rec.parsed.valid_from, rec.parsed.valid_to)}"
                                                }
                                            }
                                        }
                                        AttestationStatusBadge { validity }
                                    }
                                    if let Some(ref aref) = rec.parsed.assertion_ref {
                                        div { class: "text-xs font-mono text-muted-foreground truncate",
                                            "Target: {aref.canonical_key()}"
                                        }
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
                    class: "px-2.5 py-1 text-xs rounded-lg border border-border hover:bg-accent",
                    onclick: move |_| load_requests.call(*for_me_only.read()),
                    "↻ Refresh"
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
                                .unwrap_or_else(|| truncate_pubkey(&requester));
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
                                            if req.parsed.cashu_token.is_some() {
                                                span { class: "px-2 py-0.5 text-[11px] rounded-full bg-amber-500/15 text-amber-700 dark:text-amber-300 border border-amber-500/30 font-medium",
                                                    "⚡ Bounty attached"
                                                }
                                            }
                                            if *HAS_SIGNER.read() {
                                                button {
                                                    r#type: "button",
                                                    class: "px-2.5 py-1 text-xs font-medium rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 transition",
                                                    onclick: move |_| {
                                                        active_attest_target.set(Some((target_ref.clone(), req_ref.clone())));
                                                    },
                                                    "Attest"
                                                }
                                            }
                                        }
                                    }
                                    div { class: "text-xs font-mono text-muted-foreground truncate",
                                        "Target: {req.parsed.assertion_ref.canonical_key()}"
                                    }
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

    // Load current policy, proficiencies, and kind-10040 delegations.
    use_effect(move || {
        let kind = *policy_kind.read();
        let Some(me) = auth_store::get_pubkey() else {
            return;
        };
        spawn(async move {
            if let Ok(trusted) = attestation_store::resolve_trusted_attestors(&me, kind).await {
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
                my_proficiencies.set(profs);
            }
            if let Ok(Some(ev10040)) = attestation_store::fetch_user_kind_10040(&me).await {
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
                            div { class: "max-h-44 overflow-y-auto rounded-lg border border-border bg-background divide-y divide-border",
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
                                                    "{truncate_pubkey(&pk_hex)}"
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
                                        .unwrap_or_else(|| truncate_pubkey(&pk));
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
                                    "{truncate_pubkey(&r.attestor_pubkey)} ({r.provider_pubkeys.len()} provider)"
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
                                                "{truncate_pubkey(&del.provider_pubkey)}"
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
