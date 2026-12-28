//! Full-page viewer for Attestations (`31871`), Attestation Requests (`31872`),
//! Recommendations (`31873`), Proficiencies (`11871`), and Trusted Lists (`30392–30395`).

use crate::components::attestations::{
    badges::format_validity_window, AttestModal, AttestationStatusBadge,
};
use crate::components::icons::{LinkIcon, ShieldIcon, ZapIcon};
use crate::components::viewers::{CommentThreadSection, ViewerShell};
use crate::components::{RichContent, UserAvatar};
use crate::hooks::{use_comment_thread, use_stale_guard::use_stale_guard};
use crate::platform::clipboard::copy_to_clipboard;
use crate::routes::Route;
use crate::stores::nostr_client::{CLIENT_INITIALIZED, HAS_SIGNER};
use crate::stores::social::attestation_store::{self, TrustedAttestorTrustReason};
use crate::stores::social::wot_store;
use crate::stores::{auth_store, profiles};
use crate::utils::format::truncate_pubkey;
use crate::utils::route_for_kind::{content_label_for_kind, route_for_event};
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr::event::{Event, EventId};
use nostrblue_protocol::attestations::{
    self, AssertionRef, AttestationStatus, KIND_ATTESTATION,
    KIND_ATTESTATION_REQUEST, KIND_ATTESTOR_PROFICIENCY, KIND_ATTESTOR_RECOMMENDATION,
    KIND_TRUSTED_LIST_MAX, KIND_TRUSTED_LIST_MIN,
};
use std::time::Duration;

#[component]
pub fn AttestationViewer(naddr: String) -> Element {
    let mut event_sig = use_signal(|| None::<Event>);
    let mut target_event_sig = use_signal(|| None::<Event>);
    let mut ots_anchors = use_signal(Vec::<Event>::new);
    let mut trust_reason = use_signal(|| None::<TrustedAttestorTrustReason>);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut show_update_modal = use_signal(|| false);
    let mut show_attest_req_modal = use_signal(|| false);
    let mut show_bounty_token = use_signal(|| false);
    let mut revoking = use_signal(|| false);
    let guard = use_stale_guard();
    let toast = consume_toast();

    let root_id: Memo<Option<EventId>> = use_memo(move || event_sig.read().as_ref().map(|e| e.id));
    let thread = use_comment_thread(root_id);

    use_effect(use_reactive(
        (&naddr, &*CLIENT_INITIALIZED.read()),
        move |(addr, initialized)| {
            if !initialized {
                return;
            }
            let stamp = guard.bump();
            loading.set(true);
            error.set(None);
            event_sig.set(None);
            target_event_sig.set(None);
            ots_anchors.set(Vec::new());
            trust_reason.set(None);
            spawn(async move {
                match attestation_store::fetch_attestation_event_by_naddr(&addr).await {
                    Ok(Some(ev)) => {
                        if guard.current() != stamp {
                            return;
                        }
                        event_sig.set(Some(ev.clone()));
                        loading.set(false);

                        // Warm author profile.
                        profiles::queue_profile_request(ev.pubkey.to_hex());

                        // Fetch target assertion event & OTS anchors when applicable.
                        let target_ref: Option<AssertionRef> = match ev.kind.as_u16() {
                            KIND_ATTESTATION => attestations::parse_attestation(&ev)
                                .and_then(|p| p.assertion_ref),
                            KIND_ATTESTATION_REQUEST => {
                                attestations::parse_attestation_request(&ev)
                                    .map(|p| p.assertion_ref)
                            }
                            _ => None,
                        };
                        if let Some(aref) = target_ref
                            && let Ok(Some(target_ev)) =
                                attestation_store::fetch_target_assertion_event(&aref).await
                            && guard.current() == stamp
                        {
                            let target_kind = target_ev.kind.as_u16();
                            target_event_sig.set(Some(target_ev));
                            if ev.kind.as_u16() == KIND_ATTESTATION
                                && let Some(me) = auth_store::get_pubkey()
                                && let Ok(trusted) =
                                    attestation_store::resolve_trusted_attestors(
                                        &me,
                                        target_kind,
                                    )
                                    .await
                                && guard.current() == stamp
                            {
                                let att_hex = ev.pubkey.to_hex();
                                trust_reason.set(
                                    trusted
                                        .into_iter()
                                        .find(|r| r.attestor_pubkey == att_hex),
                                );
                            }
                        }
                        if ev.kind.as_u16() == KIND_ATTESTATION
                            && let Ok(anchors) =
                                attestation_store::fetch_ots_anchors(&ev.id.to_hex()).await
                            && guard.current() == stamp
                        {
                            ots_anchors.set(anchors);
                        }
                    }
                    Ok(None) => {
                        if guard.current() == stamp {
                            loading.set(false);
                        }
                    }
                    Err(e) => {
                        if guard.current() == stamp {
                            error.set(Some(e));
                            loading.set(false);
                        }
                    }
                }
            });
        },
    ));

    let current_event = event_sig.read().clone();
    let title = current_event
        .as_ref()
        .map(|ev| content_label_for_kind(ev.kind.as_u16()).to_string())
        .unwrap_or_else(|| "Attestation".to_string());

    let content = current_event.map(|ev| {
        let kind_u16 = ev.kind.as_u16();
        let author_hex = ev.pubkey.to_hex();
        let meta = profiles::get_profile_tracked(&author_hex);
        let author_name = meta
            .as_ref()
            .and_then(|m| m.display_name.clone().or_else(|| m.name.clone()))
            .unwrap_or_else(|| truncate_pubkey(&author_hex));
        let author_picture = meta.as_ref().and_then(|m| m.picture.clone());
        let is_own = auth_store::get_pubkey()
            .as_deref()
            .is_some_and(|me| me.eq_ignore_ascii_case(&author_hex));
        let now = crate::platform::timestamp::now_secs();
        let target_ev = target_event_sig.read().clone();
        let anchors = ots_anchors.read().clone();
        let tr = trust_reason.read().clone();
        let in_wot = wot_store::is_known_or_trusted(&author_hex);

        let parsed_att = if kind_u16 == KIND_ATTESTATION {
            attestations::parse_attestation(&ev)
        } else {
            None
        };
        let parsed_req = if kind_u16 == KIND_ATTESTATION_REQUEST {
            attestations::parse_attestation_request(&ev)
        } else {
            None
        };
        let parsed_list = if (KIND_TRUSTED_LIST_MIN..=KIND_TRUSTED_LIST_MAX).contains(&kind_u16) {
            attestations::parse_trusted_attestors(&ev)
        } else {
            None
        };
        let parsed_edge = if matches!(
            kind_u16,
            KIND_ATTESTOR_RECOMMENDATION | KIND_ATTESTOR_PROFICIENCY
        ) || (parsed_list.is_none()
            && (KIND_TRUSTED_LIST_MIN..=KIND_TRUSTED_LIST_MAX).contains(&kind_u16))
        {
            attestations::parse_trusted_attestor(&ev)
        } else {
            None
        };

        let target_ref_opt = parsed_att
            .as_ref()
            .and_then(|p| p.assertion_ref.clone())
            .or_else(|| parsed_req.as_ref().map(|r| r.assertion_ref.clone()));

        let req_assertion_ref = parsed_req.as_ref().map(|r| r.assertion_ref.clone());
        let req_self_ref = if parsed_req.is_some() {
            Some(attestations::assertion_ref_for_event(&ev).value().to_string())
        } else {
            None
        };

        rsx! {
            div { class: "p-4 space-y-6",
                // Main card
                div { class: "rounded-xl border border-border bg-card p-5 space-y-4",
                    // Author & status header
                    div { class: "flex items-start justify-between gap-3 flex-wrap",
                        Link {
                            to: Route::AddressViewer {
                                address: crate::utils::nips::nip19_urls::profile_route_id(&author_hex),
                            },
                            class: "flex items-center gap-3 hover:underline min-w-0",
                            UserAvatar {
                                picture: author_picture,
                                name: author_name.clone(),
                                class: "w-10 h-10 rounded-full shrink-0".to_string(),
                                disc_class: "bg-accent text-foreground text-sm font-bold".to_string(),
                                alt: "Author avatar".to_string(),
                                author_pubkey: Some(author_hex.clone()),
                            }
                            div { class: "min-w-0",
                                div { class: "font-semibold truncate", "{author_name}" }
                                div { class: "text-xs text-muted-foreground",
                                    "{crate::utils::time::to_human_datetime(ev.created_at)} · Kind {kind_u16}"
                                }
                            }
                        }
                        div { class: "flex items-center gap-2 flex-wrap",
                            if let Some(ref att) = parsed_att {
                                AttestationStatusBadge {
                                    validity: att.effective_validity(
                                        now,
                                        target_ev.as_ref().map(|t| t.created_at.as_secs()),
                                    ),
                                }
                            }
                            if let Some(ref reason) = tr {
                                span { class: "px-2 py-0.5 text-xs rounded-full border bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border-emerald-500/30 font-medium",
                                    if reason.via_direct_list {
                                        "Direct Trusted Attestor"
                                    } else {
                                        "Delegated Provider Trusted"
                                    }
                                }
                            } else if in_wot && kind_u16 == KIND_ATTESTATION {
                                span { class: "px-2 py-0.5 text-xs rounded-full border bg-sky-500/15 text-sky-700 dark:text-sky-300 border-sky-500/30 font-medium",
                                    "Web of Trust"
                                }
                            }
                            if !anchors.is_empty() {
                                span {
                                    class: "inline-flex items-center gap-1 px-2 py-0.5 text-xs rounded-full border bg-amber-500/15 text-amber-700 dark:text-amber-300 border-amber-500/30 font-medium",
                                    title: "OpenTimestamps proof attached (not yet verified against Bitcoin block headers)",
                                    LinkIcon { class: "w-3 h-3 shrink-0".to_string() }
                                    "OTS Proof ({anchors.len()})"
                                }
                            }
                        }
                    }

                    // Kind-31871 validity metadata
                    if let Some(ref att) = parsed_att {
                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3 p-3 rounded-lg bg-muted/40 border border-border text-xs",
                            div {
                                span { class: "text-muted-foreground block", "Validity Window" }
                                span { class: "font-medium",
                                    "{format_validity_window(att.valid_from, att.valid_to)}"
                                }
                            }
                            div {
                                span { class: "text-muted-foreground block", "Identifier (d-tag)" }
                                span { class: "font-mono break-all", "{att.d_tag}" }
                            }
                            if let Some(exp) = att.expiration {
                                div {
                                    span { class: "text-muted-foreground block", "NIP-40 Expiration" }
                                    span { class: "font-medium",
                                        "{crate::utils::time::to_human_datetime(nostr::types::Timestamp::from(exp))}"
                                    }
                                }
                            }
                        }
                    }

                    // Kind-31872 request metadata (requested attestors + passive Cashu bounty)
                    if let Some(ref req) = parsed_req {
                        div { class: "space-y-3 p-3 rounded-lg bg-muted/40 border border-border text-xs",
                            div {
                                span { class: "text-muted-foreground block mb-1", "Requested Attestors" }
                                if req.requested_attestors.is_empty() {
                                    span { class: "font-medium", "Open to any qualified attestor" }
                                } else {
                                    div { class: "flex flex-wrap gap-1.5",
                                        for pk in &req.requested_attestors {
                                            {
                                                let pk_meta = profiles::get_profile_tracked(pk);
                                                let pk_name = pk_meta
                                                    .as_ref()
                                                    .and_then(|m| m.display_name.clone().or_else(|| m.name.clone()))
                                                    .unwrap_or_else(|| truncate_pubkey(pk));
                                                rsx! {
                                                    Link {
                                                        key: "{pk}",
                                                        to: Route::AddressViewer {
                                                            address: crate::utils::nips::nip19_urls::profile_route_id(pk),
                                                        },
                                                        class: "px-2 py-0.5 rounded-full bg-background border border-border hover:bg-accent font-medium",
                                                        "@{pk_name}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            // Passive Cashu bounty indicator: NEVER auto-parsed or auto-claimed.
                            if let Some(ref token_str) = req.cashu_token {
                                div { class: "pt-2 border-t border-border space-y-2",
                                    div { class: "flex items-center justify-between gap-2 flex-wrap",
                                        span { class: "inline-flex items-center gap-1.5 font-medium text-amber-700 dark:text-amber-300",
                                            ZapIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                            "Cashu bounty token attached"
                                        }
                                        div { class: "flex items-center gap-2",
                                            button {
                                                r#type: "button",
                                                class: "px-2.5 py-1 rounded-md border border-border hover:bg-accent transition",
                                                onclick: move |_| {
                                                    let cur = *show_bounty_token.read();
                                                    show_bounty_token.set(!cur);
                                                },
                                                if *show_bounty_token.read() {
                                                    "Hide token"
                                                } else {
                                                    "Inspect token"
                                                }
                                            }
                                            {
                                                #[cfg(feature = "cashu")]
                                                {
                                                    rsx! {
                                                        Link {
                                                            to: Route::WalletHub {
                                                                asset: Some("btc".to_string()),
                                                                wallet: Some("cashu".to_string()),
                                                                tab: None,
                                                                uri: None,
                                                            },
                                                            class: "px-2.5 py-1 rounded-md bg-primary text-primary-foreground hover:bg-primary/90 transition",
                                                            "Open Cashu Wallet"
                                                        }
                                                    }
                                                }
                                                #[cfg(not(feature = "cashu"))]
                                                {
                                                    rsx! {}
                                                }
                                            }
                                        }
                                    }
                                    if *show_bounty_token.read() {
                                        {
                                            let token_copy = token_str.clone();
                                            rsx! {
                                                div { class: "p-2 rounded bg-background border border-border space-y-1.5",
                                                    p { class: "font-mono text-[11px] break-all select-all",
                                                        "{token_str}"
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "px-2 py-1 text-[11px] rounded border border-border hover:bg-accent",
                                                        onclick: move |_| {
                                                            let t = token_copy.clone();
                                                            spawn(async move {
                                                                let _ = copy_to_clipboard(&t).await;
                                                            });
                                                            toast.success(
                                                                "Copied Cashu token to clipboard".to_string(),
                                                                ToastOptions::new()
                                                                    .duration(Duration::from_secs(2))
                                                                    .permanent(false),
                                                            );
                                                        },
                                                        "Copy Token"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Trusted Attestors List (`30392..=30395`) details
                    if let Some(ref list) = parsed_list {
                        div { class: "space-y-3 p-3 rounded-lg bg-muted/40 border border-border",
                            div { class: "flex items-center gap-2 flex-wrap text-xs",
                                for k in &list.kinds {
                                    span {
                                        key: "lk-{k}",
                                        class: "px-2 py-0.5 rounded-md bg-background border border-border font-medium",
                                        "Assertion Kind {k} ({content_label_for_kind(*k)})"
                                    }
                                }
                                if let Some(ref subj) = list.subject_pubkey {
                                    span { class: "px-2 py-0.5 rounded-md bg-sky-500/15 text-sky-700 dark:text-sky-300 border border-sky-500/30",
                                        "Subject-scoped: {truncate_pubkey(subj)}"
                                    }
                                }
                                span { class: "text-muted-foreground",
                                    "{list.attestors.len()} trusted attestor(s)"
                                }
                            }
                            if !list.attestors.is_empty() {
                                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2",
                                    for pk in &list.attestors {
                                        {
                                            let pk_meta = profiles::get_profile_tracked(pk);
                                            let pk_name = pk_meta
                                                .as_ref()
                                                .and_then(|m| m.display_name.clone().or_else(|| m.name.clone()))
                                                .unwrap_or_else(|| truncate_pubkey(pk));
                                            rsx! {
                                                Link {
                                                    key: "{pk}",
                                                    to: Route::AddressViewer {
                                                        address: crate::utils::nips::nip19_urls::profile_route_id(pk),
                                                    },
                                                    class: "flex items-center gap-2 p-2 rounded-lg bg-background border border-border hover:bg-accent/50 transition",
                                                    UserAvatar {
                                                        picture: pk_meta.as_ref().and_then(|m| m.picture.clone()),
                                                        name: pk_name.clone(),
                                                        class: "w-6 h-6 rounded-full shrink-0".to_string(),
                                                        disc_class: "bg-accent text-foreground text-[10px] font-bold".to_string(),
                                                        alt: "Avatar".to_string(),
                                                        author_pubkey: Some(pk.clone()),
                                                    }
                                                    span { class: "text-xs font-medium truncate", "{pk_name}" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Attestor Recommendation / Proficiency edge details
                    if let Some(ref edge) = parsed_edge {
                        div { class: "space-y-2 p-3 rounded-lg bg-muted/40 border border-border text-xs",
                            div { class: "font-medium",
                                if edge.is_self_declaration {
                                    "Declared Attestor Proficiency"
                                } else {
                                    "Recommended Attestor"
                                }
                            }
                            if !edge.is_self_declaration {
                                Link {
                                    to: Route::AddressViewer {
                                        address: crate::utils::nips::nip19_urls::profile_route_id(&edge.target_pubkey),
                                    },
                                    class: "text-primary hover:underline font-mono",
                                    "{truncate_pubkey(&edge.target_pubkey)}"
                                }
                            }
                            div { class: "flex flex-wrap gap-1.5 pt-1",
                                for k in &edge.kinds {
                                    span {
                                        key: "{k}",
                                        class: "px-2 py-0.5 rounded-md bg-background border border-border",
                                        "Kind {k} ({content_label_for_kind(*k)})"
                                    }
                                }
                            }
                        }
                    }

                    // Reasoning / content body
                    if !ev.content.trim().is_empty() {
                        div { class: "pt-2",
                            RichContent {
                                content: ev.content.clone(),
                                tags: ev.tags.iter().cloned().collect(),
                                collapsible: false,
                                interactive_media: true,
                                author_pubkey: Some(author_hex.clone()),
                            }
                        }
                    }

                    // Target Assertion preview card (uses describe_assertion_event for arbitrary JSON kinds)
                    if let Some(ref aref) = target_ref_opt {
                        div { class: "rounded-lg border border-border bg-muted/30 p-3.5 space-y-2",
                            div { class: "flex items-center justify-between gap-2",
                                span { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                                    "Attested Assertion"
                                }
                                if let Some(ref tev) = target_ev {
                                    Link {
                                        to: route_for_event(tev),
                                        class: "text-xs text-primary hover:underline font-medium",
                                        "View target {content_label_for_kind(tev.kind.as_u16())} →"
                                    }
                                }
                            }
                            if let Some(ref tev) = target_ev {
                                {
                                    let summary = attestations::describe_assertion_event(tev);
                                    rsx! {
                                        div { class: "space-y-1.5",
                                            div { class: "text-sm font-semibold", "{summary.title}" }
                                            if let Some(ref body) = summary.subtitle {
                                                p { class: "text-xs text-foreground/85 whitespace-pre-wrap break-words",
                                                    "{body}"
                                                }
                                            }
                                            if !summary.fields.is_empty() {
                                                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-1.5 pt-1",
                                                    for (k, v) in summary.fields {
                                                        div {
                                                            key: "{k}",
                                                            class: "text-xs bg-background rounded px-2 py-1 border border-border",
                                                            span { class: "text-muted-foreground", "{k}: " }
                                                            span { class: "font-medium break-all", "{v}" }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            } else {
                                p { class: "text-xs font-mono text-muted-foreground break-all",
                                    "{aref.canonical_key()}"
                                }
                            }
                        }
                    }

                    // Action bar
                    if *HAS_SIGNER.read() {
                        div { class: "flex flex-wrap gap-2 pt-2 border-t border-border",
                            if let Some(ref att) = parsed_att
                                && is_own
                                && att.assertion_ref.is_some()
                            {
                                button {
                                    r#type: "button",
                                    class: "px-3 py-1.5 text-xs font-medium rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 transition",
                                    onclick: move |_| show_update_modal.set(true),
                                    "Update Status"
                                }
                                if att.status != Some(AttestationStatus::Revoked) {
                                    {
                                        let att_revoke = att.clone();
                                        rsx! {
                                            button {
                                                r#type: "button",
                                                class: "px-3 py-1.5 text-xs font-medium rounded-lg border border-purple-500/40 text-purple-600 dark:text-purple-300 hover:bg-purple-500/10 transition disabled:opacity-50",
                                                disabled: *revoking.read(),
                                                onclick: move |_| {
                                                    let to_revoke = att_revoke.clone();
                                                    revoking.set(true);
                                                    spawn(async move {
                                                        match attestation_store::revoke_attestation(
                                                            &to_revoke,
                                                            "Revoked by attestor",
                                                        )
                                                        .await
                                                        {
                                                            Ok(new_ev) => {
                                                                event_sig.set(Some(new_ev));
                                                                toast.success(
                                                                    "Attestation revoked".to_string(),
                                                                    ToastOptions::new()
                                                                        .duration(Duration::from_secs(3))
                                                                        .permanent(false),
                                                                );
                                                            }
                                                            Err(e) => {
                                                                toast.error(
                                                                    format!("Revoke failed: {e}"),
                                                                    ToastOptions::new()
                                                                        .duration(Duration::from_secs(4))
                                                                        .permanent(false),
                                                                );
                                                            }
                                                        }
                                                        revoking.set(false);
                                                    });
                                                },
                                                if *revoking.read() { "Revoking..." } else { "Revoke" }
                                            }
                                        }
                                    }
                                }
                            }
                            if req_assertion_ref.is_some() {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 transition",
                                    onclick: move |_| show_attest_req_modal.set(true),
                                    ShieldIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Attest This Request"
                                }
                            }
                        }
                    }
                }

                // NIP-22 Comments thread
                CommentThreadSection {
                    thread,
                    root: ev.clone(),
                    reply_root: Some(ev.clone()),
                }

                // Update own attestation modal
                if *show_update_modal.read()
                    && let Some(ref att) = parsed_att
                    && let Some(ref aref) = att.assertion_ref
                {
                    AttestModal {
                        assertion_ref: aref.clone(),
                        existing_d_tag: Some(att.d_tag.clone()),
                        initial_status: att.status,
                        request_ref: att.request_ref.clone(),
                        on_close: move |_| show_update_modal.set(false),
                        on_published: Some(EventHandler::new(move |new_ev: Event| {
                            event_sig.set(Some(new_ev));
                        })),
                    }
                }

                // Fulfill request modal
                if *show_attest_req_modal.read()
                    && let Some(ref aref) = req_assertion_ref
                {
                    AttestModal {
                        assertion_ref: aref.clone(),
                        request_ref: req_self_ref.clone(),
                        on_close: move |_| show_attest_req_modal.set(false),
                    }
                }
            }
        }
    });

    rsx! {
        ViewerShell {
            back_to: Route::Attestations { author: None },
            back_label: "Attestations".to_string(),
            title,
            max_width: "max-w-3xl",
            what: "attestation".to_string(),
            not_found_picture: String::new(),
            loading: loading,
            error: error,
            content,
        }
    }
}
