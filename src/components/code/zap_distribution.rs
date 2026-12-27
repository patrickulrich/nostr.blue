//! Zap Distribution Component
//!
//! Modal for splitting zap payments across repository contributors based on
//! configured NIP-57 `zap` split weights. Uses reactive `PROFILE_REGISTRY`,
//! redistributes shares across recipients with Lightning addresses, includes
//! the repository `a` coordinate + relay hints on Kind `9734` zap requests,
//! and supports both NWC payment and copyable BOLT11 invoice fallback.
use nostrblue_protocol::CompactSortExt;
use crate::components::code::NostrUserPicker;
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::{Modal, UserAvatar};
use crate::services::payments::lnurl;
use crate::services::payments::rails::lightning_dispatch::{self, InstantLightningOutcome};
use crate::stores::nostr_client;
use crate::stores::profiles::{get_cached_profile_tracked, queue_profile_request};
use crate::utils::format::format_npub_short;
use crate::utils::relay::configured_write_relay_urls;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use futures::future::{select, Either};
use nostr_sdk::prelude::{Coordinate, EventId, PublicKey, RelayUrl, Tag};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug)]
struct ZapRecipient {
    pubkey: String,
    weight: u64,
    amount: u64,
    has_lightning: bool,
    status: PaymentStatus,
    manual_invoice: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
enum PaymentStatus {
    Pending,
    Sending,
    InvoiceReady,
    Success,
    Failed(String),
    Timeout(String),
}

fn clean_lightning(value: Option<String>) -> Option<String> {
    value.and_then(|v| {
        let t = v.trim();
        (!t.is_empty()).then(|| t.to_string())
    })
}

/// Reactive Lightning address lookup (tracks `PROFILE_REGISTRY`).
fn recipient_lightning_tracked(pubkey: &str) -> (Option<String>, Option<String>) {
    let profile = get_cached_profile_tracked(pubkey);
    let lud16 = clean_lightning(profile.as_ref().and_then(|p| p.lud16.clone()));
    let lud06 = clean_lightning(profile.as_ref().and_then(|p| p.lud06.clone()));
    (lud16, lud06)
}

async fn create_repo_zap_invoice(
    recipient_pubkey: &str,
    lud16: Option<&str>,
    lud06: Option<&str>,
    amount_sats: u64,
    repo_event_id: &str,
    repo_coordinate: Option<&str>,
    repo_relays: &[String],
) -> Result<(String, String), String> {
    let recipient_pk = PublicKey::parse(recipient_pubkey)
        .map_err(|e| format!("Invalid recipient pubkey: {e}"))?;
    let event_id =
        EventId::parse(repo_event_id).map_err(|e| format!("Invalid repository event ID: {e}"))?;

    let (pay_info, amount_msats) = lnurl::prepare_zap(lud16, lud06, amount_sats)
        .await
        .map_err(|e| format!("Failed to prepare zap: {e}"))?;

    let _client = nostr_client::get_client().ok_or("Nostr client not available".to_string())?;
    let mut relays = configured_write_relay_urls();
    for r in repo_relays {
        if let Some(norm) = crate::services::git_hosting::relay_routing::normalize_relay_url(r)
            && let Ok(parsed) = RelayUrl::parse(&norm)
            && !relays.iter().any(|existing| existing == &parsed)
        {
            relays.push(parsed);
        }
    }
    if relays.is_empty() {
        return Err("No relays available".to_string());
    }

    let mut builder = lnurl::create_zap_request_unsigned(
        recipient_pk,
        relays,
        amount_msats,
        None,
        Some(event_id),
        None,
        &[],
    );
    if let Some(coord_str) = repo_coordinate
        && let Ok(coord) = Coordinate::parse(coord_str)
    {
        builder = builder.tag(Tag::coordinate(coord, None));
    }

    let zap_request = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign zap request: {e}"))?;

    let lnurl_param = if lud16.is_some() { None } else { lud06 };
    let invoice =
        lnurl::request_zap_invoice(&pay_info.callback, amount_msats, &zap_request, lnurl_param)
            .await
            .map_err(|e| format!("Failed to get zap invoice: {e}"))?;

    Ok((invoice.pr, zap_request.as_json()))
}

/// Allocate `amount` across ONLY the eligible pubkeys (those with Lightning
/// addresses) using largest-remainder rounding so zero sats are lost to
/// ineligible recipients.
fn compute_allocations(
    weight_map: &HashMap<String, u64>,
    pubkeys: &[String],
    eligible_set: &HashSet<String>,
    amount: u64,
) -> Vec<(String, u64, u64, bool)> {
    let eligible_indices: Vec<usize> = pubkeys
        .iter()
        .enumerate()
        .filter(|(_, pk)| eligible_set.contains(*pk))
        .map(|(i, _)| i)
        .collect();
    let weights: Vec<u64> = pubkeys
        .iter()
        .map(|pk| weight_map.get(pk).copied().unwrap_or(1).max(1))
        .collect();
    let eligible_weight: u64 = eligible_indices.iter().map(|&i| weights[i]).sum();

    let mut amounts = vec![0u64; pubkeys.len()];
    if eligible_weight > 0 && !eligible_indices.is_empty() {
        let mut allocated = 0u64;
        let mut remainders: Vec<(usize, u128)> = Vec::with_capacity(eligible_indices.len());
        for &i in &eligible_indices {
            let num = (amount as u128) * (weights[i] as u128);
            let floor = (num / (eligible_weight as u128)) as u64;
            amounts[i] = floor;
            allocated += floor;
            remainders.push((i, num % (eligible_weight as u128)));
        }
        let remainder = amount.saturating_sub(allocated) as usize;
        remainders.sort_compact_by_key(|b| std::cmp::Reverse(b.1));
        for &(i, _) in remainders.iter().take(remainder) {
            amounts[i] += 1;
        }
    }

    pubkeys
        .iter()
        .enumerate()
        .map(|(i, pk)| (pk.clone(), weights[i], amounts[i], eligible_set.contains(pk)))
        .collect()
}

/// Zap distribution modal for splitting payments across contributors
#[component]
pub fn ZapDistribution(
    /// Repository zap_splits: (pubkey_hex, relay, weight)
    zap_splits: Vec<(String, String, u32)>,
    /// Repository event ID for NIP-57 zap receipt tags
    repo_event_id: String,
    /// Optional repository NIP-34 coordinate (`30617:<pk>:<d>`) for `a` tag
    #[props(default)]
    repo_coordinate: Option<String>,
    /// Optional repository relays for NIP-57 receipt routing
    #[props(default)]
    repo_relays: Vec<String>,
    /// Close callback
    on_close: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let toast = consume_toast();
    let mut total_amount = use_signal(|| 1000u64);
    let mut custom_amount = use_signal(String::new);
    let mut is_sending = use_signal(|| false);
    let mut recipients = use_signal(Vec::<ZapRecipient>::new);
    let mut send_progress = use_signal(|| 0usize);
    let mut send_total = use_signal(|| 0usize);
    let mut timed_out_pubkeys = use_signal(HashSet::<String>::new);

    // Deduplicate zap_splits by pubkey, summing weights for duplicates
    let deduped_splits = use_memo(use_reactive((&zap_splits,), |(splits,)| {
        let mut deduped = Vec::<(String, u64)>::new();
        let mut indices = HashMap::<String, usize>::new();
        for (pk, _, w) in splits {
            if let Some(idx) = indices.get(&pk).copied() {
                deduped[idx].1 = deduped[idx].1.saturating_add(w as u64);
            } else {
                indices.insert(pk.clone(), deduped.len());
                deduped.push((pk.clone(), w as u64));
            }
        }
        deduped
    }));

    let initial_defaults: Vec<String> = deduped_splits
        .read()
        .iter()
        .map(|(pk, _)| pk.clone())
        .collect();
    let selected_pubkeys = use_signal(|| initial_defaults);

    // Queue reactive profile fetches for all selected recipients
    use_effect(move || {
        for pk in selected_pubkeys.read().iter() {
            queue_profile_request(pk.clone());
        }
    });

    // Reactively recalculate allocations when amount, selection, OR loaded profiles change
    use_effect(move || {
        if *is_sending.read() {
            return;
        }
        let amount = *total_amount.read();
        let pubkeys = selected_pubkeys.read().clone();
        let split_signature = deduped_splits.read().clone();
        let weight_map: HashMap<String, u64> = split_signature.into_iter().collect();

        let mut eligible_set = HashSet::new();
        for pk in &pubkeys {
            let (lud16, lud06) = recipient_lightning_tracked(pk);
            if lud16.is_some() || lud06.is_some() {
                eligible_set.insert(pk.clone());
            }
        }

        let allocations = compute_allocations(&weight_map, &pubkeys, &eligible_set, amount);
        let current = recipients.peek().clone();
        recipients.set(
            allocations
                .into_iter()
                .map(|(pk, weight, amt, has_lightning)| {
                    let (status, manual_invoice) = if let Some(existing) =
                        current.iter().find(|r| r.pubkey == pk)
                    {
                        let keep_timeout = timed_out_pubkeys.peek().contains(&pk)
                            && matches!(existing.status, PaymentStatus::Timeout(_));
                        if keep_timeout
                            || (existing.status != PaymentStatus::Pending && existing.amount == amt)
                        {
                            (existing.status.clone(), existing.manual_invoice.clone())
                        } else {
                            (PaymentStatus::Pending, None)
                        }
                    } else {
                        (PaymentStatus::Pending, None)
                    };
                    ZapRecipient {
                        pubkey: pk,
                        weight,
                        amount: amt,
                        has_lightning,
                        status,
                        manual_invoice,
                    }
                })
                .collect(),
        );
    });

    let preset_amounts = [100u64, 500, 1000, 5000, 10000, 50000];
    let has_instant_wallet = lightning_dispatch::has_any_ready_instant_rail(true);

    let repo_coord_for_send = repo_coordinate.clone();
    let repo_relays_for_send = repo_relays.clone();
    let handle_send = move |_| {
        if *is_sending.peek() {
            return;
        }
        let recips = recipients.read().clone();
        let timed_out = timed_out_pubkeys.peek().clone();
        let sendable: Vec<(ZapRecipient, Option<String>, Option<String>)> = recips
            .into_iter()
            .filter(|r| {
                r.has_lightning
                    && r.amount > 0
                    && r.status != PaymentStatus::Success
                    && !matches!(r.status, PaymentStatus::Timeout(_))
                    && !timed_out.contains(&r.pubkey)
            })
            .filter_map(|r| {
                let (lud16, lud06) = recipient_lightning_tracked(&r.pubkey);
                if lud16.is_none() && lud06.is_none() {
                    None
                } else {
                    Some((r, lud16, lud06))
                }
            })
            .collect();

        if sendable.is_empty() {
            toast.warning(
                "No recipients with Lightning addresses are eligible".to_string(),
                ToastOptions::new(),
            );
            return;
        }

        is_sending.set(true);
        send_progress.set(0);
        send_total.set(sendable.len());
        let repo_event_id = repo_event_id.clone();
        let repo_coord = repo_coord_for_send.clone();
        let repo_relays = repo_relays_for_send.clone();
        let use_instant = lightning_dispatch::has_any_ready_instant_rail(true);

        spawn(async move {
            let mut success_count = 0usize;
            let mut fail_count = 0usize;
            for (i, (recip, lud16, lud06)) in sendable.iter().enumerate() {
                send_progress.set(i + 1);
                {
                    let mut list = recipients.write();
                    if let Some(r) = list.iter_mut().find(|r| r.pubkey == recip.pubkey) {
                        r.status = PaymentStatus::Sending;
                    }
                }
                let invoice_result = match select(
                    Box::pin(create_repo_zap_invoice(
                        &recip.pubkey,
                        lud16.as_deref(),
                        lud06.as_deref(),
                        recip.amount,
                        &repo_event_id,
                        repo_coord.as_deref(),
                        &repo_relays,
                    )),
                    Box::pin(crate::platform::timer::sleep_ms(30_000)),
                )
                .await
                {
                    Either::Left((Ok(inv), _)) => Ok(inv),
                    Either::Left((Err(e), _)) => Err(PaymentStatus::Failed(e)),
                    Either::Right(_) => {
                        timed_out_pubkeys.write().insert(recip.pubkey.clone());
                        Err(PaymentStatus::Timeout(
                            "Invoice request timed out after 30s".to_string(),
                        ))
                    }
                };
                match invoice_result {
                    Ok((invoice, zap_request_json)) => {
                        let check = recip
                            .amount
                            .checked_mul(1000)
                            .ok_or_else(|| "Split amount is too large".to_string())
                            .and_then(|amount_msats| {
                                crate::utils::bolt11::validate_invoice(
                                    &invoice,
                                    crate::utils::bolt11::InvoiceExpectation::for_zap(
                                        amount_msats,
                                        &zap_request_json,
                                    ),
                                )
                                .map(|_| ())
                            });
                        if let Err(e) = check {
                            fail_count += 1;
                            let mut list = recipients.write();
                            if let Some(r) = list.iter_mut().find(|r| r.pubkey == recip.pubkey) {
                                r.status = PaymentStatus::Failed(format!("Refusing to pay: {e}"));
                            }
                            continue;
                        }
                        if !use_instant {
                            // Manual invoice fallback when no instant Lightning rail is ready
                            success_count += 1;
                            let mut list = recipients.write();
                            if let Some(r) = list.iter_mut().find(|r| r.pubkey == recip.pubkey) {
                                r.manual_invoice = Some(invoice);
                                r.status = PaymentStatus::InvoiceReady;
                            }
                            continue;
                        }
                        match lightning_dispatch::pay_bolt11_by_priority(&invoice, recip.amount, true)
                            .await
                        {
                            InstantLightningOutcome::Paid { .. } => {
                                success_count += 1;
                                let mut list = recipients.write();
                                if let Some(r) = list.iter_mut().find(|r| r.pubkey == recip.pubkey)
                                {
                                    r.status = PaymentStatus::Success;
                                }
                            }
                            InstantLightningOutcome::Ambiguous { reason, .. } => {
                                fail_count += 1;
                                let mut list = recipients.write();
                                if let Some(r) = list.iter_mut().find(|r| r.pubkey == recip.pubkey)
                                {
                                    r.status = PaymentStatus::Timeout(reason);
                                }
                                timed_out_pubkeys.write().insert(recip.pubkey.clone());
                            }
                            InstantLightningOutcome::NoReadyRail => {
                                success_count += 1;
                                let mut list = recipients.write();
                                if let Some(r) = list.iter_mut().find(|r| r.pubkey == recip.pubkey)
                                {
                                    r.manual_invoice = Some(invoice);
                                    r.status = PaymentStatus::InvoiceReady;
                                }
                            }
                            InstantLightningOutcome::AllFailed(errs) => {
                                fail_count += 1;
                                let detail = errs
                                    .into_iter()
                                    .map(|(r, e)| format!("{r}: {e}"))
                                    .collect::<Vec<_>>()
                                    .join("; ");
                                let mut list = recipients.write();
                                if let Some(r) = list.iter_mut().find(|r| r.pubkey == recip.pubkey)
                                {
                                    r.status = PaymentStatus::Failed(detail);
                                }
                            }
                        }
                    }
                    Err(status) => {
                        fail_count += 1;
                        let mut list = recipients.write();
                        if let Some(r) = list.iter_mut().find(|r| r.pubkey == recip.pubkey) {
                            r.status = status;
                        }
                    }
                }
            }
            is_sending.set(false);
            if !use_instant {
                if success_count > 0 {
                    toast.success(
                        format!("Generated {success_count} Lightning invoice(s) — copy to pay"),
                        ToastOptions::new(),
                    );
                }
            } else if fail_count == 0 {
                toast.success(
                    format!("Zapped {success_count} recipients!"),
                    ToastOptions::new(),
                );
            } else {
                toast.warning(
                    format!("{success_count} sent, {fail_count} failed"),
                    ToastOptions::new(),
                );
            }
        });
    };

    let any_eligible = recipients.read().iter().any(|r| r.has_lightning);

    rsx! {
        Modal {
            open: open,
            size: ModalSize::Lg,
            class: "max-h-[80vh] overflow-y-auto scrollbar-styled".to_string(),
            on_close: Some(EventHandler::new(move |_| {
                if !*is_sending.peek() {
                    timed_out_pubkeys.set(HashSet::new());
                    on_close.call(());
                }
            })),
            div { class: "p-4 border-b border-border flex items-center justify-between",
                DialogTitle { class: "text-lg font-semibold", "Distribute Zaps" }
                button {
                    class: if *is_sending.read() { "p-1 rounded-lg text-muted-foreground opacity-50" } else { "p-1 hover:bg-accent rounded-lg transition text-muted-foreground" },
                    aria_label: "Close",
                    r#type: "button",
                    disabled: *is_sending.read(),
                    onclick: move |_| {
                        if !*is_sending.peek() {
                            timed_out_pubkeys.set(HashSet::new());
                            on_close.call(());
                        }
                    },
                    crate::components::icons::CloseIcon { class: "w-5 h-5".to_string() }
                }
            }

            div { class: "p-4 space-y-4",
                if !has_instant_wallet {
                    div { class: "p-3 rounded-lg bg-amber-500/10 border border-amber-500/20 text-sm text-amber-700 dark:text-amber-400",
                        "No instant Lightning wallet active — generating BOLT11 invoices you can copy and pay with any Lightning wallet."
                    }
                }

                // Amount selection
                div { class: "space-y-2",
                    label { class: "text-sm font-medium text-foreground", "Total Amount (sats)" }
                    div { class: "flex flex-wrap gap-2",
                        for amt in preset_amounts.iter() {
                            {
                                let amt_val = *amt;
                                let is_selected = *total_amount.read() == amt_val;
                                rsx! {
                                    button {
                                        key: "{amt_val}",
                                        r#type: "button",
                                        class: if is_selected {
                                            "px-3 py-1.5 text-sm rounded-lg bg-primary text-primary-foreground font-medium"
                                        } else {
                                            "px-3 py-1.5 text-sm rounded-lg bg-muted hover:bg-accent transition"
                                        },
                                        disabled: *is_sending.read(),
                                        onclick: move |_| {
                                            total_amount.set(amt_val);
                                            custom_amount.set(String::new());
                                        },
                                        "{amt_val}"
                                    }
                                }
                            }
                        }
                    }
                    input {
                        class: "w-full px-3 py-2 bg-muted rounded-lg text-sm focus:outline-hidden focus:ring-2 focus:ring-primary",
                        r#type: "number",
                        placeholder: "Custom amount...",
                        value: "{custom_amount}",
                        disabled: *is_sending.read(),
                        oninput: move |e| {
                            let val = e.value();
                            custom_amount.set(val.clone());
                            if let Ok(n) = val.parse::<u64>()
                                && n > 0
                            {
                                total_amount.set(n);
                            }
                        },
                    }
                }

                // Recipients
                div { class: "space-y-2",
                    label { class: "text-sm font-medium text-foreground", "Recipients" }
                    div { class: "space-y-2",
                        for recip in recipients.read().iter() {
                            {
                                let profile = get_cached_profile_tracked(&recip.pubkey);
                                let display_name = profile
                                    .as_ref()
                                    .and_then(|p| p.resolved_name())
                                    .unwrap_or_else(|| format_npub_short(&recip.pubkey));
                                let pic = profile.as_ref().and_then(|p| p.picture.clone());
                                let invoice_opt = recip.manual_invoice.clone();
                                rsx! {
                                    div {
                                        key: "{recip.pubkey}",
                                        class: "p-2.5 bg-muted rounded-lg space-y-2",
                                        div { class: "flex items-center gap-3",
                                            UserAvatar {
                                                picture: pic,
                                                name: display_name.clone(),
                                                class: "w-8 h-8 rounded-full shrink-0".to_string(),
                                                author_pubkey: Some(recip.pubkey.clone()),
                                            }
                                            div { class: "flex-1 min-w-0",
                                                div { class: "text-sm font-medium truncate", "{display_name}" }
                                                div { class: "text-xs text-muted-foreground",
                                                    if recip.has_lightning {
                                                        "Weight: {recip.weight} · {recip.amount} sats"
                                                    } else {
                                                        "No Lightning address (share redistributed)"
                                                    }
                                                }
                                            }
                                            match &recip.status {
                                                PaymentStatus::Pending => rsx! {
                                                    span { class: "text-xs text-muted-foreground font-mono", "{recip.amount} sats" }
                                                },
                                                PaymentStatus::Sending => rsx! {
                                                    span { class: "text-xs text-amber-600 dark:text-amber-400 animate-pulse", "Working..." }
                                                },
                                                PaymentStatus::InvoiceReady => rsx! {
                                                    span { class: "text-xs text-primary font-medium", "Invoice ready" }
                                                },
                                                PaymentStatus::Success => rsx! {
                                                    crate::components::icons::CheckIcon { class: "w-5 h-5 text-emerald-500".to_string() }
                                                },
                                                PaymentStatus::Failed(msg) => rsx! {
                                                    span { class: "text-xs text-destructive", title: "{msg}", "Failed" }
                                                },
                                                PaymentStatus::Timeout(msg) => rsx! {
                                                    span { class: "text-xs text-amber-600 dark:text-amber-400", title: "{msg}", "Timed out" }
                                                },
                                            }
                                        }
                                        if let Some(inv) = invoice_opt {
                                            div { class: "flex items-center gap-2 bg-background rounded p-2 border border-border",
                                                code { class: "text-xs font-mono truncate flex-1", "{inv}" }
                                                button {
                                                    r#type: "button",
                                                    class: "px-2 py-1 text-xs bg-primary text-primary-foreground rounded hover:opacity-90 shrink-0",
                                                    onclick: {
                                                        let inv_copy = inv.clone();
                                                        move |_| {
                                                            let t = toast;
                                                            let s = inv_copy.clone();
                                                            spawn(async move {
                                                                if crate::platform::clipboard::copy_to_clipboard(&s).await.is_ok() {
                                                                    t.success("Invoice copied".to_string(), ToastOptions::new());
                                                                }
                                                            });
                                                        }
                                                    },
                                                    "Copy"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Add recipient
                div { class: "space-y-1",
                    label { class: "text-xs text-muted-foreground", "Add recipients" }
                    NostrUserPicker {
                        selected: selected_pubkeys,
                        placeholder: "Search or paste npub...".to_string(),
                        max_selections: 0,
                        disabled: *is_sending.read(),
                        on_change: move |_new: Vec<String>| {},
                    }
                }

                // Send button
                div { class: "pt-2",
                    button {
                        class: "w-full py-2.5 text-sm font-medium bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition disabled:opacity-50",
                        r#type: "button",
                        disabled: !any_eligible || *is_sending.read() || recipients.read().is_empty(),
                        onclick: handle_send,
                        if *is_sending.read() {
                            if has_instant_wallet {
                                "Sending {send_progress}/{send_total}..."
                            } else {
                                "Preparing {send_progress}/{send_total}..."
                            }
                        } else if has_instant_wallet {
                            "Zap {total_amount} sats"
                        } else {
                            "Generate Invoices ({total_amount} sats)"
                        }
                    }
                }
                if !selected_pubkeys.read().is_empty() && !any_eligible {
                    p { class: "text-xs text-muted-foreground",
                        "No selected recipients have Lightning addresses yet."
                    }
                }
            }
        }
    }
}
