use crate::services::lnurl;
use crate::stores::nostr_client::get_client;
#[cfg(feature = "cashu")]
use crate::stores::cashu;
#[cfg(feature = "scruple")]
use crate::stores::scruple;
use crate::components::LightningInvoicePanel;
use crate::platform::lightning;
use crate::stores::publish_queue::signing::sign_event_builder_with_signer;
use crate::stores::{nwc_store, settings_store, signer};
use crate::utils::nips::dip03::{self, ZapVisibility};
use dioxus::hooks::use_reactive;
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions, Toasts};
use nostr::prelude::{EventId, PublicKey, RelayUrl, Tag};
use std::time::Duration;
#[cfg(any(feature = "cashu", feature = "scruple"))]
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::components::modal::{DialogDescription, DialogTitle};
use crate::components::{ZapVisibilitySelector, Modal};
use crate::components::modal::ModalSize;
const PRESET_AMOUNTS: [u64; 6] = [21, 100, 500, 1000, 5000, 10000];

const MAX_RELAYS: usize = 10;

async fn collect_zap_relays(relay_hints: Option<&Vec<String>>) -> Vec<RelayUrl> {
    let mut relays = Vec::new();
    for relay in relay_hints
        .into_iter()
        .flat_map(|relay_hints| relay_hints.iter())
        .filter_map(|relay| RelayUrl::parse(relay).ok())
    {
        if relays.iter().all(|existing| existing != &relay) {
            relays.push(relay);
        }
    }

    if relays.is_empty()
        && let Some(client) = get_client() {
            for relay in client.relays().await.into_keys() {
                if relays.iter().all(|existing| existing != &relay) {
                    relays.push(relay);
                }
            }
        }

    relays.truncate(MAX_RELAYS);
    relays
}

/// Re-check the zap invoice against what the user approved right before any
/// money moves: mainnet, unexpired, exactly `amount_msats`, and bound by its
/// description hash to the zap request the signer produced. The LNURL
/// service validates the `pr` it returns, but the modal also hands the
/// invoice to a WebLN extension and a QR code, and an NWC attempt can follow
/// a prompt that took minutes — so the check is repeated at each pay site.
fn check_zap_invoice(pr: &str, amount_msats: u64, zap_request_json: &str) -> Result<(), String> {
    crate::utils::bolt11::validate_invoice(
        pr,
        crate::utils::bolt11::InvoiceExpectation::for_zap(amount_msats, zap_request_json),
    )
    .map(|_| ())
}

/// The toast for a zap that went through `via`.
fn zap_sent(toast: &Toasts, via: &str) {
    toast.success(
        "Zap sent!".to_string(),
        ToastOptions::new()
            .description(format!("Zap successfully sent via {via}"))
            .duration(Duration::from_secs(2))
            .permanent(false),
    );
}

/// Pay with the connected Nostr wallet, after checking the invoice once more
/// at the pay site. `Ok(true)`: sent. `Ok(false)`: the wallet failed, so the
/// caller goes on to the next way to pay. `Err`: the invoice was refused,
/// which ends every attempt.
async fn zap_with_nwc(
    invoice: &str,
    amount_msats: u64,
    zap_request_json: &str,
    toast: Toasts,
    mut loading: Signal<bool>,
) -> Result<bool, String> {
    check_zap_invoice(invoice, amount_msats, zap_request_json)?;
    match nwc_store::pay_invoice_verified(invoice.to_string()).await {
        nwc_store::NwcPayOutcome::Paid { .. } => {
            log::info!("NWC payment successful");
            loading.set(false);
            zap_sent(&toast, "Nostr Wallet Connect");
            Ok(true)
        }
        nwc_store::NwcPayOutcome::Ambiguous(msg) => {
            loading.set(false);
            Err(msg)
        }
        nwc_store::NwcPayOutcome::Failed(e) => {
            log::warn!("NWC payment failed (safe to fall back): {}", e);
            Ok(false)
        }
    }
}

/// Clamp a requested satoshi zap amount into optional `[min, max]` bounds,
/// ensuring at least 1 sat when `min` is unset or 0.
pub(crate) fn clamp_zap_amount(requested: u64, min: Option<u64>, max: Option<u64>) -> u64 {
    let floor = min.unwrap_or(1).max(1);
    let mut amt = requested.max(floor);
    if let Some(ceiling) = max
        && ceiling >= floor {
            amt = amt.min(ceiling);
        }
    amt
}

/// Validate a zap amount in satoshis against optional `[min, max]` bounds.
pub(crate) fn validate_zap_amount(
    amount: u64,
    min: Option<u64>,
    max: Option<u64>,
) -> Result<(), String> {
    if amount == 0 {
        return Err("Zap amount must be at least 1 sat".to_string());
    }
    if let Some(floor) = min
        && amount < floor {
            return Err(format!("Amount must be at least {floor} sats"));
        }
    if let Some(ceiling) = max
        && amount > ceiling {
            return Err(format!("Amount must be at most {ceiling} sats"));
        }
    Ok(())
}

#[derive(Props, Clone, PartialEq)]
pub struct ZapModalProps {
    pub recipient_pubkey: String,
    pub recipient_name: String,
    pub lud16: Option<String>,
    pub lud06: Option<String>,
    pub event_id: Option<String>,
    #[props(default)]
    pub initial_amount: Option<u64>,
    #[props(default)]
    pub relay_hints: Option<Vec<String>>,
    /// Extra tags attached to the outer kind-9734 zap request across all
    /// visibilities (e.g. `["poll_option", "0"]` for kind-6969 zap polls).
    #[props(default)]
    pub extra_tags: Vec<Tag>,
    /// Optional inclusive minimum satoshi amount enforced by the modal.
    #[props(default)]
    pub min_amount: Option<u64>,
    /// Optional inclusive maximum satoshi amount enforced by the modal.
    #[props(default)]
    pub max_amount: Option<u64>,
    /// When `true`, forces NIP-57 Lightning zaps only — suppresses Cashu
    /// nutzaps and generic NIP-A3 chips so verifiable kind-9735 receipts are
    /// always produced.
    #[props(default = false)]
    pub lightning_only: bool,
    /// Optional subtitle shown beneath the modal title (e.g. chosen poll option).
    #[props(default)]
    pub subtitle: Option<String>,
    /// Optional NIP-57 zap splits parsed from the target event's `zap` tags.
    #[props(default)]
    pub zap_splits: Vec<nostrblue_protocol::zap_splits::ZapSplit>,
    /// Optional ZapRaiser goal in satoshis parsed from the target event's `zapraiser` tag.
    #[props(default)]
    pub zapraiser_target_sats: Option<u64>,
    /// Current satoshis raised toward the ZapRaiser goal.
    #[props(default = 0)]
    pub zapraiser_raised_sats: u64,
    /// Optional callback invoked after payment completes (before closing).
    #[props(default)]
    pub on_success: Option<EventHandler<()>>,
    pub on_close: EventHandler<()>,
}
#[component]
pub fn ZapModal(props: ZapModalProps) -> Element {
    let open = use_signal(|| true);
    let initial_amount = clamp_zap_amount(
        props.initial_amount.unwrap_or(21),
        props.min_amount,
        props.max_amount,
    );
    let initial_custom_amount = if PRESET_AMOUNTS.contains(&initial_amount) {
        String::new()
    } else {
        initial_amount.to_string()
    };
    let mut zap_amount = use_signal(|| initial_amount);
    let mut custom_amount = use_signal(|| initial_custom_amount.clone());
    // NIP-A3 payment targets: generic methods render a QR/copy panel in
    // place of the zap form when selected.
    let payto_targets = crate::hooks::use_payto_targets(&props.recipient_pubkey);
    let mut selected_payto = use_signal(|| None::<crate::utils::nips::nipa3::PayToTarget>);
    let mut zap_message = use_signal(String::new);
    let zap_visibility = use_signal(|| ZapVisibility::Public);
    let mut loading = use_signal(|| false);
    let mut error_msg = use_signal(|| None::<String>);
    let mut invoice = use_signal(|| None::<String>);
    let mut split_invoices = use_signal(Vec::<(String, u64, String)>::new);
    // Optional per-zap wallet override (`None` = use user's enabled rails in priority order).
    let mut selected_wallet_override = use_signal(|| None::<String>);
    let webln_available = lightning::webln_available();
    let toast = consume_toast();
    #[cfg(feature = "cashu")]
    let mut nutzap_mint = use_signal(|| None::<cashu::NutzapMint>);
    #[cfg(feature = "cashu")]
    let mut checking_nutzap = use_signal(|| false);
    #[cfg(feature = "cashu")]
    let nutzap_request_version = use_stale_guard();
    #[cfg(feature = "scruple")]
    let mut scruple_tip_config =
        use_signal(|| None::<nostrblue_protocol::scruple_tips::ScrupleTipConfig>);
    #[cfg(feature = "scruple")]
    let scruple_config_guard = use_stale_guard();
    #[cfg(feature = "scruple")]
    let mut scruple_mode = use_signal(|| false);
    #[cfg(feature = "scruple")]
    let mut scruple_amount_grains = use_signal(|| 100_000u64);
    #[cfg(feature = "scruple")]
    let mut scruple_custom_input = use_signal(String::new);
    #[cfg(feature = "scruple")]
    let mut scruple_in_xsl = use_signal(|| false);
    #[cfg(feature = "scruple")]
    let mut scruple_anonymous = use_signal(|| false);
    #[cfg(feature = "scruple")]
    let mut scruple_sending = use_signal(|| false);
    #[cfg(feature = "scruple")]
    let mut scruple_error = use_signal(|| None::<String>);
    {
        let initial_amount_prop = props.initial_amount;
        let min_amount_prop = props.min_amount;
        let max_amount_prop = props.max_amount;
        use_effect(use_reactive!(|initial_amount_prop, min_amount_prop, max_amount_prop| {
            let initial_amount = clamp_zap_amount(
                initial_amount_prop.unwrap_or(21),
                min_amount_prop,
                max_amount_prop,
            );
            let initial_custom_amount = if PRESET_AMOUNTS.contains(&initial_amount) {
                String::new()
            } else {
                initial_amount.to_string()
            };
            zap_amount.set(initial_amount);
            custom_amount.set(initial_custom_amount);
        }));
    }
    #[cfg(feature = "cashu")]
    {
        let recipient_pubkey = props.recipient_pubkey.clone();
        let lightning_only = props.lightning_only;
        use_effect(use_reactive!(|recipient_pubkey, lightning_only| {
            let current_version = nutzap_request_version.bump();
            if lightning_only {
                nutzap_mint.set(None);
                checking_nutzap.set(false);
                return;
            }
            let pubkey_snapshot = recipient_pubkey.clone();
            checking_nutzap.set(true);
            nutzap_mint.set(None);
            spawn(async move {
                let result = cashu::validate_nutzap_recipient(&pubkey_snapshot).await;
                if nutzap_request_version.current() != current_version {
                    log::debug!("Discarding stale nutzap eligibility result");
                    return;
                }
                match result {
                    Ok(mint) => nutzap_mint.set(Some(mint)),
                    Err(_) => nutzap_mint.set(None),
                }
                checking_nutzap.set(false);
            });
        }));
    }
    #[cfg(feature = "scruple")]
    {
        let recipient_pubkey = props.recipient_pubkey.clone();
        let lightning_only = props.lightning_only;
        use_effect(use_reactive!(|recipient_pubkey, lightning_only| {
            let ver = scruple_config_guard.bump();
            if lightning_only {
                scruple_tip_config.set(None);
                scruple_mode.set(false);
                return;
            }
            let pk = recipient_pubkey.clone();
            scruple_tip_config.set(scruple::peek_tip_config(&pk));
            spawn(async move {
                let res = scruple::fetch_tip_config(&pk, false).await;
                if scruple_config_guard.current() != ver {
                    return;
                }
                if let Ok(cfg) = res {
                    scruple_tip_config.set(cfg);
                }
            });
        }));
    }
    let notify_success = move || {
        if let Some(cb) = props.on_success {
            cb.call(());
        }
        props.on_close.call(());
    };
    let zap_splits_for_view = props.zap_splits.clone();
    #[cfg(feature = "scruple")]
    let recipient_pubkey_for_scruple = props.recipient_pubkey.clone();
    #[cfg(feature = "scruple")]
    let event_id_for_scruple = props.event_id.clone();
    let handle_zap = move |_| {
        let recipient_pubkey_str = props.recipient_pubkey.clone();
        let mut lud16 = props.lud16.clone();
        let lud06 = props.lud06.clone();
        let extra_tags = props.extra_tags.clone();
        let min_amount = props.min_amount;
        let max_amount = props.max_amount;
        #[cfg(feature = "cashu")]
        let lightning_only = props.lightning_only;
        // NIP-A3: when the profile declares a lightning payment target and
        // no kind-0 lightning address exists, zap the declared target.
        if lud16.is_none() && lud06.is_none()
            && let Some(target) = payto_targets
                .read()
                .iter()
                .find(|t| crate::utils::nips::nipa3::render_kind_for(t)
                    == crate::utils::nips::nipa3::RenderKind::NativeLightning)
            {
                lud16 = Some(target.address.clone());
            }
        let amount = *zap_amount.read();
        if let Err(err) = validate_zap_amount(amount, min_amount, max_amount) {
            error_msg.set(Some(err));
            return;
        }
        let message = zap_message.read().clone();
        let visibility = *zap_visibility.read();
        let event_id_str = props.event_id.clone();
        let relay_hints = props.relay_hints.clone();
        let zap_splits = props.zap_splits.clone();
        let toast_api = toast;
        loading.set(true);
        error_msg.set(None);
        invoice.set(None);
        split_invoices.set(Vec::new());
        spawn(async move {
            let signer_type = match signer::get_signer() {
                Some(s) => s,
                None => {
                    error_msg.set(Some(
                        "No signer available. Please connect a signer first.".to_string(),
                    ));
                    loading.set(false);
                    return;
                }
            };
            let event_id = if let Some(eid_str) = event_id_str {
                match EventId::parse(&eid_str) {
                    Ok(eid) => Some(eid),
                    Err(e) => {
                        error_msg.set(Some(format!("Invalid event ID: {}", e)));
                        loading.set(false);
                        return;
                    }
                }
            } else {
                None
            };
            let relays = collect_zap_relays(relay_hints.as_ref()).await;
            if relays.is_empty() {
                error_msg.set(Some("No relays available".to_string()));
                loading.set(false);
                return;
            }
            // General NIP-57 zap split / single-recipient zap forwarding flow
            // (largest-remainder exact sat allocation).
            if !zap_splits.is_empty() {
                let allocations =
                    nostrblue_protocol::zap_splits::compute_zap_split_allocations(&zap_splits, amount);
                let msg_opt = (!message.is_empty()).then(|| message.clone());
                let futs = allocations.into_iter().filter(|a| a.amount_sats > 0).map(|alloc| {
                    let relays_base = relays.clone();
                    let extra_tags = extra_tags.clone();
                    let signer_clone = signer_type.clone();
                    let msg_clone = msg_opt.clone();
                    async move {
                        let pk = PublicKey::parse(&alloc.split.pubkey_hex)
                            .map_err(|e| format!("Invalid split pubkey: {e}"))?;
                        let profile = crate::stores::profiles::fetch_profile(alloc.split.pubkey_hex.clone())
                            .await
                            .ok();
                        let meta = profile
                            .as_ref()
                            .map(crate::stores::profiles::profile_to_metadata);
                        let label = profile
                            .as_ref()
                            .map(|p| p.get_display_name())
                            .unwrap_or_else(|| crate::utils::format::truncate_pubkey(&alloc.split.pubkey_hex));
                        let s_lud16 = meta.as_ref().and_then(|m| m.lud16.clone());
                        let s_lud06 = meta.as_ref().and_then(|m| m.lud06.clone());
                        if s_lud16.is_none() && s_lud06.is_none() {
                            return Err(format!("{label}: no Lightning address"));
                        }
                        let mut target_relays = relays_base;
                        if let Some(ref hint) = alloc.split.relay_hint
                            && let Ok(r) = RelayUrl::parse(hint)
                                && !target_relays.contains(&r) {
                                    target_relays.insert(0, r);
                                    target_relays.truncate(MAX_RELAYS);
                                }
                        let (pay_info, amount_msats) = lnurl::prepare_zap(
                            s_lud16.as_deref(),
                            s_lud06.as_deref(),
                            alloc.amount_sats,
                        )
                        .await
                        .map_err(|e| format!("{label}: {e}"))?;
                        let zap_req = match visibility {
                            ZapVisibility::Public => {
                                let builder = lnurl::create_zap_request_unsigned(
                                    pk,
                                    target_relays,
                                    amount_msats,
                                    msg_clone,
                                    event_id,
                                    None,
                                    &extra_tags,
                                );
                                sign_event_builder_with_signer(builder, signer_clone)
                                    .await
                                    .map_err(|e| format!("{label}: {e}"))?
                            }
                            ZapVisibility::Anonymous => dip03::build_anonymous_zap_request(
                                pk,
                                target_relays,
                                amount_msats,
                                msg_clone,
                                event_id,
                                None,
                                &extra_tags,
                            )
                            .map_err(|e| format!("{label}: {e}"))?,
                            ZapVisibility::Private => dip03::build_private_zap_request(
                                pk,
                                target_relays,
                                amount_msats,
                                msg_clone,
                                event_id,
                                None,
                                &extra_tags,
                            )
                            .await
                            .map_err(|e| format!("{label}: {e}"))?,
                        };
                        let lnurl_param = if s_lud16.is_some() { None } else { s_lud06.as_deref() };
                        let inv_resp = lnurl::request_zap_invoice(
                            &pay_info.callback,
                            amount_msats,
                            &zap_req,
                            lnurl_param,
                        )
                        .await
                        .map_err(|e| format!("{label}: {e}"))?;
                        let req_json = zap_req.as_json();
                        check_zap_invoice(&inv_resp.pr, amount_msats, &req_json)
                            .map_err(|e| format!("{label}: {e}"))?;
                        Ok::<(String, u64, String), String>((label, alloc.amount_sats, inv_resp.pr))
                    }
                });

                let results = futures::future::join_all(futs).await;
                let mut ready: Vec<(String, u64, String)> = Vec::new();
                let mut failures: Vec<String> = Vec::new();
                for res in results {
                    match res {
                        Ok(item) => ready.push(item),
                        Err(e) => failures.push(e),
                    }
                }
                if ready.is_empty() {
                    error_msg.set(Some(format!(
                        "Could not generate split invoices: {}",
                        failures.join("; ")
                    )));
                    loading.set(false);
                    return;
                }
                let nwc_available = nwc_store::is_connected();
                // Do not auto-pay a partial subset when one or more split
                // recipients failed invoice generation — let the user inspect
                // the error and confirm paying the surviving invoices manually.
                if (nwc_available || webln_available) && failures.is_empty() {
                    let mut paid = 0usize;
                    let mut unpaid_manual = Vec::new();
                    for (label, share_sats, pr) in ready {
                        if nwc_available {
                            match nwc_store::pay_invoice_verified(pr.clone()).await {
                                nwc_store::NwcPayOutcome::Paid { .. } => {
                                    paid += 1;
                                }
                                nwc_store::NwcPayOutcome::Ambiguous(msg) => {
                                    // Do NOT fall back to manual QR on ambiguous NWC status
                                    // to avoid double-paying this split recipient.
                                    failures.push(format!("{label}: {msg}"));
                                }
                                nwc_store::NwcPayOutcome::Failed(_) => {
                                    unpaid_manual.push((label, share_sats, pr));
                                }
                            }
                        } else if lightning::pay_webln(&pr).await.is_ok() {
                            paid += 1;
                        } else {
                            unpaid_manual.push((label, share_sats, pr));
                        }
                    }
                    if unpaid_manual.is_empty() && failures.is_empty() {
                        loading.set(false);
                        zap_sent(&toast_api, &format!("split zap ({paid} recipients)"));
                        notify_success();
                        return;
                    }
                    if paid > 0 {
                        toast_api.info(
                            format!("Paid {paid} split recipients"),
                            ToastOptions::new()
                                .description("Remaining invoices are shown below.")
                                .duration(Duration::from_secs(3)),
                        );
                    }
                    if !failures.is_empty() {
                        error_msg.set(Some(failures.join("; ")));
                    }
                    split_invoices.set(unpaid_manual);
                    loading.set(false);
                    return;
                }
                if !failures.is_empty() {
                    error_msg.set(Some(failures.join("; ")));
                }
                split_invoices.set(ready);
                loading.set(false);
                return;
            }
            let recipient_pubkey = match PublicKey::parse(&recipient_pubkey_str) {
                Ok(pk) => pk,
                Err(e) => {
                    error_msg.set(Some(format!("Invalid recipient pubkey: {}", e)));
                    loading.set(false);
                    return;
                }
            };
            let (pay_info, amount_msats) =
                match lnurl::prepare_zap(lud16.as_deref(), lud06.as_deref(), amount).await {
                    Ok(info) => info,
                    Err(e) => {
                        error_msg.set(Some(format!("Failed to prepare zap: {}", e)));
                        loading.set(false);
                        return;
                    }
                };
            let msg_opt = if message.is_empty() {
                None
            } else {
                Some(message.clone())
            };
            let zap_request = match visibility {
                ZapVisibility::Public => {
                    let builder = lnurl::create_zap_request_unsigned(
                        recipient_pubkey,
                        relays,
                        amount_msats,
                        msg_opt,
                        event_id,
                        None,
                        &extra_tags,
                    );
                    match sign_event_builder_with_signer(builder, signer_type.clone()).await {
                        Ok(event) => event,
                        Err(e) => {
                            error_msg.set(Some(format!("Failed to sign zap request: {}", e)));
                            loading.set(false);
                            return;
                        }
                    }
                }
                ZapVisibility::Anonymous => {
                    match dip03::build_anonymous_zap_request(
                        recipient_pubkey,
                        relays,
                        amount_msats,
                        msg_opt,
                        event_id,
                        None,
                        &extra_tags,
                    ) {
                        Ok(event) => event,
                        Err(e) => {
                            error_msg.set(Some(format!("Failed to create anonymous zap: {}", e)));
                            loading.set(false);
                            return;
                        }
                    }
                }
                ZapVisibility::Private => {
                    match dip03::build_private_zap_request(
                        recipient_pubkey,
                        relays,
                        amount_msats,
                        msg_opt,
                        event_id,
                        None,
                        &extra_tags,
                    )
                    .await
                    {
                        Ok(event) => event,
                        Err(e) => {
                            error_msg.set(Some(format!("Failed to create private zap: {}", e)));
                            loading.set(false);
                            return;
                        }
                    }
                }
            };
            let lnurl_param = if lud16.is_some() {
                None
            } else {
                lud06.as_deref()
            };
            let inv = match lnurl::request_zap_invoice(
                &pay_info.callback,
                amount_msats,
                &zap_request,
                lnurl_param,
            )
            .await
            {
                Ok(response) => response.pr,
                Err(e) => {
                    error_msg.set(Some(format!("Failed to get invoice: {}", e)));
                    loading.set(false);
                    return;
                }
            };
            let inv_clone = inv.clone();
            // Never show or pay an invoice that is not exactly what was
            // approved. This guards the WebLN and QR paths below as well.
            let zap_request_json = zap_request.as_json();
            if let Err(e) = check_zap_invoice(&inv_clone, amount_msats, &zap_request_json) {
                error_msg.set(Some(format!("Refusing to pay: {}", e)));
                loading.set(false);
                return;
            }
            let chosen_override = selected_wallet_override.read().clone();
            let settings_snap = settings_store::SETTINGS.read().clone();
            #[cfg_attr(not(feature = "cashu"), allow(unused_variables))]
            let ordered_rails = settings_snap
                .payments
                .effective_ordered_rails(&settings_snap);
            let payment_preference = settings_snap.payment_method_preference.clone();
            let nwc_available = nwc_store::is_connected();

            // Explicit per-zap wallet selection from inline multi-rail pills.
            if let Some(ref forced_rail) = chosen_override {
                use nostrblue_protocol::wallet_keys::rail_ids;
                match forced_rail.as_str() {
                    rail_ids::EXTERNAL_QR => {
                        invoice.set(Some(inv_clone.clone()));
                        loading.set(false);
                        return;
                    }
                    rail_ids::NWC if nwc_available => {
                        match zap_with_nwc(&inv_clone, amount_msats, &zap_request_json, toast_api, loading).await {
                            Ok(true) => {
                                notify_success();
                                return;
                            }
                            Ok(false) => {
                                invoice.set(Some(inv));
                                loading.set(false);
                                return;
                            }
                            Err(e) => {
                                error_msg.set(Some(format!("Refusing to pay: {}", e)));
                                loading.set(false);
                                return;
                            }
                        }
                    }
                    rail_ids::WEBLN if webln_available => {
                        match lightning::pay_webln(&inv_clone).await {
                            Ok(()) => {
                                loading.set(false);
                                zap_sent(&toast_api, "WebLN");
                                notify_success();
                                return;
                            }
                            Err(e) => {
                                error_msg.set(Some(format!("WebLN payment failed: {e}")));
                                invoice.set(Some(inv));
                                loading.set(false);
                                return;
                            }
                        }
                    }
                    #[cfg(feature = "cashu")]
                    rail_ids::CASHU_LIGHTNING => {
                        let target = crate::services::payments::coordinator::PaymentTarget {
                            amount_sats: amount,
                            bolt11: Some(inv_clone.clone()),
                            ..Default::default()
                        };
                        match crate::services::payments::coordinator::pay_via_rail(
                            rail_ids::CASHU_LIGHTNING,
                            &target,
                            None,
                        )
                        .await
                        {
                            crate::services::payments::coordinator::CoordinatorPayOutcome::Paid { .. } => {
                                loading.set(false);
                                zap_sent(&toast_api, "Cashu Lightning");
                                notify_success();
                                return;
                            }
                            crate::services::payments::coordinator::CoordinatorPayOutcome::Ambiguous { reason, .. } => {
                                error_msg.set(Some(reason));
                                loading.set(false);
                                return;
                            }
                            crate::services::payments::coordinator::CoordinatorPayOutcome::Failed { reason, .. } => {
                                error_msg.set(Some(reason));
                                invoice.set(Some(inv));
                                loading.set(false);
                                return;
                            }
                        }
                    }
                    _ => {}
                }
            }

            // If Cashu Lightning melt is top priority in user's multi-rail settings (and no direct nutzap ran)
            #[cfg(feature = "cashu")]
            if chosen_override.is_none()
                && ordered_rails.first().map(String::as_str)
                    == Some(nostrblue_protocol::wallet_keys::rail_ids::CASHU_LIGHTNING)
                && crate::services::payments::coordinator::pick_cashu_mint(amount, &[])
                    .is_some_and(|(_, bal)| bal >= amount)
            {
                let target = crate::services::payments::coordinator::PaymentTarget {
                    amount_sats: amount,
                    bolt11: Some(inv_clone.clone()),
                    ..Default::default()
                };
                if let crate::services::payments::coordinator::CoordinatorPayOutcome::Paid { .. } =
                    crate::services::payments::coordinator::pay_via_rail(
                        nostrblue_protocol::wallet_keys::rail_ids::CASHU_LIGHTNING,
                        &target,
                        None,
                    )
                    .await
                {
                    loading.set(false);
                    zap_sent(&toast_api, "Cashu Lightning");
                    notify_success();
                    return;
                }
            }

            let effective_pref = if chosen_override.as_deref()
                == Some(nostrblue_protocol::wallet_keys::rail_ids::CASHU_DIRECT)
            {
                "cashu_first"
            } else {
                payment_preference.as_str()
            };
            match effective_pref {
                #[cfg(feature = "cashu")]
                "cashu_first" if !lightning_only => {
                    // DIP-03 private/anonymous zaps can't ride nutzaps (kind 7374
                    // exposes the sender) — go straight to Lightning.
                    let is_public = visibility == ZapVisibility::Public;
                    if is_public {
                        use futures::future::{select, Either};
                        let timeout = async {
                            crate::platform::timer::sleep_ms(5000).await;
                        };
                        let check_done = async {
                            while *checking_nutzap.peek() {
                                crate::platform::timer::sleep_ms(100).await;
                            }
                        };
                        match select(Box::pin(timeout), Box::pin(check_done)).await {
                            Either::Left(_) => {
                                log::warn!(
                                    "Nutzap eligibility check timed out, proceeding with Lightning"
                                );
                            }
                            Either::Right(_) => {}
                        }
                        let selected_nutzap_mint = nutzap_mint.read().clone();
                        if let Some(mint) = selected_nutzap_mint.as_ref() {
                            if mint.unit != "sat" {
                                log::info!(
                                    "Mint {} uses unit '{}', not sats - skipping nutzap",
                                    mint.url,
                                    mint.unit
                                );
                            } else {
                                let normalized_mint_url = cashu::normalize_mint_url(&mint.url);
                                let balance = cashu::get_mint_unit_spendable_balance(
                                    &normalized_mint_url,
                                    &mint.unit,
                                );
                                if balance >= amount {
                                    log::info!(
                                        "Attempting payment with Cashu nutzap via {}",
                                        mint.url
                                    );
                                    let nutzap_event_id =
                                        event_id.as_ref().map(|e| e.to_hex());
                                    let nutzap_comment_opt = if message.is_empty() {
                                        None
                                    } else {
                                        Some(message.clone())
                                    };
                                    match cashu::send_nutzap(
                                        &recipient_pubkey_str,
                                        amount,
                                        nutzap_event_id.as_deref(),
                                        None,
                                        nutzap_comment_opt.as_deref(),
                                    )
                                    .await
                                    {
                                        Ok(result) => {
                                            log::info!(
                                                "Nutzap successful: {} sats (fee: {} sats)",
                                                result.amount,
                                                result.fee
                                            );
                                            loading.set(false);
                                            toast_api.success(
                                                "Nutzap sent!".to_string(),
                                                ToastOptions::new()
                                                    .description(format!(
                                                        "Sent {} sats via ecash (fee: {} sats)",
                                                        result.amount, result.fee,
                                                    ))
                                                    .duration(Duration::from_secs(3))
                                                    .permanent(false),
                                            );
                                            notify_success();
                                            return;
                                        }
                                        Err(e) => {
                                            log::warn!(
                                                "Nutzap failed, falling back to Lightning: {}",
                                                e
                                            );
                                        }
                                    }
                                } else {
                                    log::info!(
                                        "Insufficient Cashu balance ({} < {}), using Lightning",
                                        balance,
                                        amount
                                    );
                                }
                            }
                        } else {
                            log::info!("Recipient doesn't support nutzaps, using Lightning");
                        }
                    } else {
                        log::info!("Non-public zap; skipping nutzap in favor of Lightning");
                    }
                    if nwc_available {
                        match zap_with_nwc(&inv_clone, amount_msats, &zap_request_json, toast_api, loading).await {
                        Ok(true) => {
                            notify_success();
                            return;
                        }
                        Ok(false) => {}
                        Err(e) => {
                            error_msg.set(Some(format!("Refusing to pay: {}", e)));
                            loading.set(false);
                            return;
                        }
                    }
                    }
                }
                "nwc_first" if nwc_available => {
                    log::info!("Attempting payment with NWC");
                    match zap_with_nwc(&inv_clone, amount_msats, &zap_request_json, toast_api, loading).await {
                        Ok(true) => {
                            notify_success();
                            return;
                        }
                        Ok(false) => {}
                        Err(e) => {
                            error_msg.set(Some(format!("Refusing to pay: {}", e)));
                            loading.set(false);
                            return;
                        }
                    }
                }
                "webln_first" if webln_available => {}
                "manual_only" => {
                    invoice.set(Some(inv_clone.clone()));
                    loading.set(false);
                    return;
                }
                _ => {
                    if nwc_available {
                        match zap_with_nwc(&inv_clone, amount_msats, &zap_request_json, toast_api, loading).await {
                        Ok(true) => {
                            notify_success();
                            return;
                        }
                        Ok(false) => {}
                        Err(e) => {
                            error_msg.set(Some(format!("Refusing to pay: {}", e)));
                            loading.set(false);
                            return;
                        }
                    }
                    }
                }
            }
            if webln_available {
                match lightning::pay_webln(&inv_clone).await {
                    Ok(()) => {
                        loading.set(false);
                        zap_sent(&toast_api, "WebLN");
                        notify_success();
                        return;
                    }
                    Err(e) => {
                        log::info!("WebLN payment failed: {}", e);
                    }
                }
                if payment_preference == "webln_first" && nwc_available {
                    log::info!("WebLN failed, trying NWC as fallback");
                    match zap_with_nwc(&inv_clone, amount_msats, &zap_request_json, toast_api, loading).await {
                        Ok(true) => {
                            notify_success();
                            return;
                        }
                        Ok(false) => {}
                        Err(e) => {
                            error_msg.set(Some(format!("Refusing to pay: {}", e)));
                            loading.set(false);
                            return;
                        }
                    }
                }
            }
            invoice.set(Some(inv));
            loading.set(false);
        });
    };
    rsx! {
        Modal {
            open: open,
            size: ModalSize::Md,
            class: "bg-background shadow-lg mx-4 max-h-[90vh] overflow-y-auto scrollbar-styled".to_string(),
            on_close: Some(EventHandler::new(move |_| {
                props.on_close.call(());
            })),
            div { class: "flex items-center justify-between p-4 border-b border-border",
                div { class: "min-w-0",
                    DialogTitle { class: "text-xl font-bold", "⚡ Zap {props.recipient_name}" }
                    if let Some(sub) = props.subtitle.as_ref() {
                        p { class: "text-sm text-muted-foreground mt-0.5 truncate", "{sub}" }
                    }
                }
                DialogDescription {
                    class: "sr-only",
                    "Send sats to {props.recipient_name}, publicly, anonymously or privately"
                }
                button {
                    class: "text-muted-foreground hover:text-foreground",
                    onclick: move |_| props.on_close.call(()),
                    "✕"
                }
            }
            div { class: "p-4 space-y-4",
                if let Some(target_sats) = props.zapraiser_target_sats {
                    {
                        let pct = ((props.zapraiser_raised_sats as f64 / target_sats.max(1) as f64) * 100.0).min(100.0);
                        rsx! {
                            div { class: "rounded-lg border border-amber-500/30 bg-amber-500/10 p-3 space-y-1.5",
                                div { class: "flex items-center justify-between text-xs font-medium",
                                    span { class: "text-amber-700 dark:text-amber-300", "⚡ ZapRaiser Goal" }
                                    span { class: "font-mono", "{props.zapraiser_raised_sats} / {target_sats} sats ({pct:.0}%)" }
                                }
                                div { class: "w-full h-2 rounded-full bg-muted overflow-hidden",
                                    div {
                                        class: "h-full bg-amber-500 transition-all",
                                        style: "width: {pct:.1}%;",
                                    }
                                }
                            }
                        }
                    }
                }
                if !split_invoices.read().is_empty() {
                    div { class: "space-y-3",
                        p { class: "text-sm font-medium", "Pay Split Invoices" }
                        for (idx, (label, share_sats, pr)) in split_invoices.read().iter().cloned().enumerate() {
                            div {
                                key: "split-inv-{idx}",
                                class: "rounded-lg border border-border p-3 space-y-2",
                                div { class: "flex items-center justify-between text-xs font-medium",
                                    span { "{label}" }
                                    span { class: "text-amber-600 dark:text-amber-400 font-mono", "⚡ {share_sats} sats" }
                                }
                                div { class: "flex items-center gap-2",
                                    input {
                                        r#type: "text",
                                        readonly: true,
                                        value: "{pr}",
                                        class: "flex-1 px-2 py-1 text-xs font-mono bg-muted rounded border border-border",
                                    }
                                    crate::components::CopyButton { value: pr.clone() }
                                }
                            }
                        }
                    }
                } else if let Some(inv) = invoice.read().clone() {
                    LightningInvoicePanel {
                        invoice: inv,
                        on_paid: move |_| notify_success(),
                    }
                } else {
                    if zap_splits_for_view.len() >= 2 {
                        {
                            let allocs = nostrblue_protocol::zap_splits::compute_zap_split_allocations(
                                &zap_splits_for_view,
                                *zap_amount.read(),
                            );
                            rsx! {
                                div { class: "rounded-lg border border-border bg-muted/40 p-3 space-y-1.5",
                                    div { class: "text-xs font-semibold text-foreground",
                                        "Zap Split ({allocs.len()} recipients)"
                                    }
                                    for alloc in allocs {
                                        {
                                            let pk = alloc.split.pubkey_hex.clone();
                                            let name = crate::stores::profiles::get_profile_tracked(&pk)
                                                .and_then(|m| m.display_name.or(m.name))
                                                .filter(|s| !s.trim().is_empty())
                                                .unwrap_or_else(|| crate::utils::format::truncate_pubkey(&pk));
                                            rsx! {
                                                div {
                                                    key: "split-{pk}",
                                                    class: "flex items-center justify-between text-xs text-muted-foreground",
                                                    span { class: "truncate", "{name} ({alloc.percentage:.0}%)" }
                                                    span { class: "font-mono text-foreground shrink-0", "{alloc.amount_sats} sats" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if props.lightning_only {
                        div { class: "bg-amber-500/10 border border-amber-500/20 rounded-lg px-3 py-2 text-xs text-amber-700 dark:text-amber-300",
                            "Zap poll votes use Lightning NIP-57 receipts."
                        }
                    } else {
                        {
                            // NIP-A3: method chips offer alternative payment
                            // targets alongside the Lightning zap flow.
                            let generic_targets: Vec<crate::utils::nips::nipa3::PayToTarget> =
                                payto_targets
                                    .read()
                                    .iter()
                                    .filter(|t| crate::utils::nips::nipa3::render_kind_for(t)
                                        != crate::utils::nips::nipa3::RenderKind::NativeLightning)
                                    .cloned()
                                    .collect();
                            #[cfg(feature = "scruple")]
                            let kind0_scruple_l1_for_chip =
                                crate::stores::profiles::get_cached_profile(
                                    &recipient_pubkey_for_scruple,
                                )
                                .and_then(|p| p.raw_metadata_json)
                                .and_then(|raw| {
                                    nostrblue_protocol::scruple_tips::parse_kind0_scruple_fields(
                                        &raw,
                                    )
                                    .l1_address
                                });
                            #[cfg(feature = "scruple")]
                            let show_scruple_chip = scruple_tip_config.read().is_some()
                                || generic_targets.iter().any(|t| t.payto_type == "scruple")
                                || kind0_scruple_l1_for_chip.is_some();
                            #[cfg(not(feature = "scruple"))]
                            let show_scruple_chip = false;
                            if generic_targets.is_empty() && !show_scruple_chip {
                                rsx! {}
                            } else {
                                #[cfg(feature = "scruple")]
                                let is_scruple_active = *scruple_mode.read();
                                #[cfg(not(feature = "scruple"))]
                                let is_scruple_active = false;
                                rsx! {
                                    div { class: "flex flex-wrap gap-2 mb-2",
                                        button {
                                            class: if selected_payto.read().is_none() && !is_scruple_active {
                                                "px-3 py-1.5 rounded-full bg-primary text-primary-foreground text-sm font-medium"
                                            } else {
                                                "px-3 py-1.5 rounded-full border border-border text-sm hover:bg-accent"
                                            },
                                            r#type: "button",
                                            onclick: move |_| {
                                                selected_payto.set(None);
                                                #[cfg(feature = "scruple")]
                                                scruple_mode.set(false);
                                            },
                                            "⚡ Lightning"
                                        }
                                        if show_scruple_chip {
                                            button {
                                                class: if is_scruple_active {
                                                    "px-3 py-1.5 rounded-full bg-teal-600 text-white text-sm font-medium"
                                                } else {
                                                    "px-3 py-1.5 rounded-full border border-teal-500/40 text-teal-700 dark:text-teal-300 text-sm hover:bg-teal-500/10"
                                                },
                                                r#type: "button",
                                                onclick: move |_| {
                                                    selected_payto.set(None);
                                                    #[cfg(feature = "scruple")]
                                                    {
                                                        scruple_mode.set(true);
                                                        scruple_error.set(None);
                                                    }
                                                },
                                                "℈ Scruple"
                                            }
                                        }
                                        for target in generic_targets.iter() {
                                            {
                                                let target = target.clone();
                                                let selected = selected_payto
                                                    .read()
                                                    .as_ref()
                                                    .is_some_and(|s| *s == target);
                                                rsx! {
                                                    button {
                                                        class: if selected {
                                                            "px-3 py-1.5 rounded-full bg-primary text-primary-foreground text-sm font-medium"
                                                        } else {
                                                            "px-3 py-1.5 rounded-full border border-border text-sm hover:bg-accent"
                                                        },
                                                        r#type: "button",
                                                        onclick: move |_| {
                                                            #[cfg(feature = "scruple")]
                                                            scruple_mode.set(false);
                                                            selected_payto.set(Some(target.clone()));
                                                        },
                                                        "{crate::utils::nips::nipa3::label_for(&target)}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    {
                        #[cfg(feature = "scruple")]
                        let scruple_tab_open = !props.lightning_only && *scruple_mode.read();
                        #[cfg(not(feature = "scruple"))]
                        let scruple_tab_open = false;

                        if scruple_tab_open {
                            #[cfg(feature = "scruple")]
                            {
                                use nostrblue_protocol::scruple_tips::{
                                    format_grains_exact, format_scruple_auto,
                                    parse_kind0_scruple_fields, SCRUPLE_L1_DUST_GRAINS,
                                };
                                const SCRUPLE_PRESETS: [(u64, &str); 6] = [
                                    (10_000, "10k gr"),
                                    (50_000, "50k gr"),
                                    (10_000_000, "0.1 XSL"),
                                    (50_000_000, "0.5 XSL"),
                                    (100_000_000, "1 XSL"),
                                    (500_000_000, "5 XSL"),
                                ];
                                let cfg_snap = scruple_tip_config.read().clone();
                                let kind0_scruple =
                                    crate::stores::profiles::get_cached_profile(
                                        &recipient_pubkey_for_scruple,
                                    )
                                    .and_then(|p| p.raw_metadata_json)
                                    .map(|raw| parse_kind0_scruple_fields(&raw));
                                let l1_target_opt = payto_targets
                                    .read()
                                    .iter()
                                    .find(|t| t.payto_type == "scruple")
                                    .cloned();
                                let recip_pk_scruple = recipient_pubkey_for_scruple.clone();
                                let event_id_scruple = event_id_for_scruple.clone();
                                let toast_scruple = toast;
                                let l1_addr_for_send = l1_target_opt
                                    .as_ref()
                                    .map(|t| t.address.clone())
                                    .or_else(|| {
                                        kind0_scruple.as_ref().and_then(|k| k.l1_address.clone())
                                    });
                                let min_l1_label = format_grains_exact(SCRUPLE_L1_DUST_GRAINS);

                                rsx! {
                                    div { class: "space-y-4",
                                        if let Some(ref cfg) = cfg_snap {
                                            div { class: "rounded-lg border border-teal-500/30 bg-teal-500/10 p-3 text-xs text-teal-800 dark:text-teal-200",
                                                "✓ Recipient accepts instant private Scruple Tips (kind:9322) across {cfg.mints.len()} federation(s)."
                                            }
                                        } else if l1_addr_for_send.is_some() {
                                            div { class: "rounded-lg border border-border bg-muted/40 p-3 text-xs text-muted-foreground",
                                                "Recipient has a Scruple On-Chain L1 address (min {min_l1_label})."
                                            }
                                        }

                                        div { class: "space-y-2",
                                            div { class: "flex items-center justify-between",
                                                label { class: "block text-sm font-medium", "Select Amount (Scruple)" }
                                                button {
                                                    r#type: "button",
                                                    class: "text-xs text-primary hover:underline cursor-pointer",
                                                    onclick: move |_| {
                                                        let next = !*scruple_in_xsl.peek();
                                                        scruple_in_xsl.set(next);
                                                    },
                                                    if *scruple_in_xsl.read() { "Input: XSL" } else { "Input: grains" }
                                                }
                                            }
                                            div { class: "grid grid-cols-3 gap-2",
                                                for (amt, label) in SCRUPLE_PRESETS {
                                                    button {
                                                        key: "{amt}",
                                                        r#type: "button",
                                                        class: if *scruple_amount_grains.read() == amt {
                                                            "px-3 py-2 rounded-lg bg-teal-600 text-white text-xs font-semibold cursor-pointer"
                                                        } else {
                                                            "px-3 py-2 rounded-lg bg-secondary text-secondary-foreground hover:bg-secondary/80 text-xs font-medium cursor-pointer"
                                                        },
                                                        onclick: move |_| {
                                                            scruple_amount_grains.set(amt);
                                                            scruple_custom_input.set(String::new());
                                                            scruple_error.set(None);
                                                        },
                                                        "{label}"
                                                    }
                                                }
                                            }
                                            div { class: "flex items-center gap-2 mt-2",
                                                input {
                                                    class: "flex-1 px-3 py-2 bg-background border border-border rounded text-sm font-mono",
                                                    r#type: "text",
                                                    placeholder: if *scruple_in_xsl.read() { "Custom XSL (e.g. 0.25)" } else { "Custom grains (e.g. 25000)" },
                                                    value: "{scruple_custom_input}",
                                                    oninput: move |e| {
                                                        let val = e.value();
                                                        scruple_custom_input.set(val.clone());
                                                        if let Ok(g) = crate::components::scruple::parse_scruple_input_to_grains(&val, *scruple_in_xsl.peek()) {
                                                            scruple_amount_grains.set(g);
                                                            scruple_error.set(None);
                                                        }
                                                    },
                                                }
                                                span { class: "text-xs font-mono text-muted-foreground shrink-0",
                                                    "{format_grains_exact(*scruple_amount_grains.read())}"
                                                }
                                            }
                                        }

                                        if cfg_snap.is_some() {
                                            div { class: "space-y-2",
                                                input {
                                                    class: "w-full px-3 py-2 bg-background border border-border rounded text-sm",
                                                    r#type: "text",
                                                    placeholder: "Optional tip note…",
                                                    value: "{zap_message}",
                                                    oninput: move |e| zap_message.set(e.value()),
                                                }
                                                label { class: "flex items-center gap-2 text-xs text-muted-foreground cursor-pointer",
                                                    input {
                                                        r#type: "checkbox",
                                                        checked: *scruple_anonymous.read(),
                                                        onchange: move |e| scruple_anonymous.set(e.checked()),
                                                    }
                                                    span { "Send anonymously (sign kind:9322 with a fresh ephemeral key)" }
                                                }
                                            }
                                        }

                                        if let Some(ref err) = *scruple_error.read() {
                                            p { class: "text-xs text-destructive break-words", "{err}" }
                                        }

                                        button {
                                            r#type: "button",
                                            disabled: *scruple_sending.read(),
                                            class: "w-full py-2.5 rounded-xl bg-teal-600 hover:bg-teal-700 text-white text-sm font-semibold disabled:opacity-50 transition cursor-pointer",
                                            onclick: move |_| {
                                                let amt = *scruple_amount_grains.peek();
                                                let comment = zap_message.peek().clone();
                                                let anon = *scruple_anonymous.peek();
                                                let has_cfg = scruple_tip_config.peek().is_some();
                                                let rpk = recip_pk_scruple.clone();
                                                let eid = event_id_scruple.clone();
                                                let l1_addr = l1_addr_for_send.clone();
                                                scruple_sending.set(true);
                                                scruple_error.set(None);
                                                spawn(async move {
                                                    if !scruple::is_wallet_ready()
                                                        && let Err(e) = scruple::init_wallet().await
                                                    {
                                                        scruple_error.set(Some(e));
                                                        scruple_sending.set(false);
                                                        return;
                                                    }
                                                    let outcome = if has_cfg {
                                                        scruple::send_scruple_tip(scruple::SendScrupleTipRequest {
                                                            recipient_pubkey: rpk,
                                                            amount_grains: amt,
                                                            comment,
                                                            target_event_id: eid,
                                                            target_coordinate: None,
                                                            target_kind: None,
                                                            anonymous: anon,
                                                            federation_id: None,
                                                        })
                                                        .await
                                                        .map(|r| format!("Sent {} Scruple tip!", format_scruple_auto(r.amount_grains)))
                                                    } else if let Some(addr) = l1_addr {
                                                        scruple::send_l1(&addr, amt, None)
                                                            .await
                                                            .map(|r| format!("Broadcast {} on Scruple L1!", format_scruple_auto(r.amount_grains)))
                                                    } else {
                                                        Err("Recipient has no Scruple tip config or L1 address".to_string())
                                                    };
                                                    match outcome {
                                                        Ok(desc) => {
                                                            toast_scruple.success(
                                                                "Scruple sent!".to_string(),
                                                                ToastOptions::new()
                                                                    .description(desc)
                                                                    .duration(Duration::from_secs(3))
                                                                    .permanent(false),
                                                            );
                                                            scruple_sending.set(false);
                                                            notify_success();
                                                        }
                                                        Err(e) => {
                                                            scruple_error.set(Some(e));
                                                            scruple_sending.set(false);
                                                        }
                                                    }
                                                });
                                            },
                                            if *scruple_sending.read() {
                                                "Proving STARK & Sending Scruple…"
                                            } else if cfg_snap.is_some() {
                                                "℈ Send {format_scruple_auto(*scruple_amount_grains.read())} Tip"
                                            } else {
                                                "℈ Send {format_scruple_auto(*scruple_amount_grains.read())} On-Chain"
                                            }
                                        }

                                        if let Some(ref target) = l1_target_opt {
                                            div { class: "pt-3 border-t border-border/60",
                                                crate::components::PayToTargetPanel { target: target.clone() }
                                            }
                                        }
                                    }
                                }
                            }
                            #[cfg(not(feature = "scruple"))]
                            {
                                rsx! {}
                            }
                        } else if let Some(target) = selected_payto.read().clone() {
                            rsx! { crate::components::PayToTargetPanel { target: target.clone() } }
                        } else {
                            rsx! {
                    {
                        #[cfg(feature = "cashu")]
                        {
                            rsx! {
                                if !props.lightning_only && settings_store::SETTINGS.read().payment_method_preference == "cashu_first" {
                                    if *checking_nutzap.read() {
                                        div { class: "bg-blue-50 dark:bg-blue-900/20 border border-blue-200 dark:border-blue-800 rounded-lg p-3 mb-4",
                                            p { class: "text-sm text-blue-700 dark:text-blue-300",
                                                "Checking nutzap availability..."
                                            }
                                        }
                                    } else if let Some(mint) = nutzap_mint.read().as_ref() {
                                        {
                                            let normalized_url = cashu::normalize_mint_url(&mint.url);
                                            if mint.unit != "sat" {
                                                rsx! {
                                                    div { class: "bg-amber-50 dark:bg-amber-900/20 border border-amber-200 dark:border-amber-800 rounded-lg p-3 mb-4",
                                                        p { class: "text-sm text-amber-700 dark:text-amber-300",
                                                            "Mint uses '{mint.unit}' unit, not sats. Will use Lightning."
                                                        }
                                                    }
                                                }
                                            } else {
                                                let balance = cashu::get_mint_unit_spendable_balance(
                                                    &normalized_url,
                                                    &mint.unit,
                                                );
                                                rsx! {
                                                    div { class: "bg-green-50 dark:bg-green-900/20 border border-green-200 dark:border-green-800 rounded-lg p-3 mb-4",
                                                        p { class: "text-sm text-green-700 dark:text-green-300",
                                                            "✓ Nutzap available via {normalized_url} ({balance} sats at mint)"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    } else {
                                        div { class: "bg-amber-50 dark:bg-amber-900/20 border border-amber-200 dark:border-amber-800 rounded-lg p-3 mb-4",
                                            p { class: "text-sm text-amber-700 dark:text-amber-300",
                                                "Recipient doesn't support nutzaps. Will use Lightning."
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    div { class: "space-y-2",
                        div { class: "flex items-center justify-between mb-2",
                            label { class: "block text-sm font-medium", "Select Amount (sats)" }
                            if props.min_amount.is_some() || props.max_amount.is_some() {
                                span { class: "text-xs text-muted-foreground",
                                    {
                                        match (props.min_amount, props.max_amount) {
                                            (Some(min), Some(max)) if min == max => format!("Exact: {min} sats"),
                                            (Some(min), Some(max)) => format!("Allowed: {min}–{max} sats"),
                                            (Some(min), None) => format!("Min: {min} sats"),
                                            (None, Some(max)) => format!("Max: {max} sats"),
                                            (None, None) => String::new(),
                                        }
                                    }
                                }
                            }
                        }
                        div { class: "grid grid-cols-3 gap-2",
                            for amount in PRESET_AMOUNTS {
                                {
                                    let out_of_range = validate_zap_amount(amount, props.min_amount, props.max_amount).is_err();
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            disabled: out_of_range,
                                            class: if out_of_range {
                                                "px-4 py-2 rounded bg-muted text-muted-foreground/50 cursor-not-allowed"
                                            } else if *zap_amount.read() == amount {
                                                "px-4 py-2 rounded bg-primary text-primary-foreground font-medium"
                                            } else {
                                                "px-4 py-2 rounded bg-secondary text-secondary-foreground hover:bg-secondary/80"
                                            },
                                            onclick: move |_| {
                                                if !out_of_range {
                                                    custom_amount.set(String::new());
                                                    zap_amount.set(amount);
                                                    error_msg.set(None);
                                                }
                                            },
                                            "{amount}"
                                        }
                                    }
                                }
                            }
                        }
                        div { class: "flex items-center gap-2 mt-2",
                            input {
                                class: "flex-1 px-3 py-2 bg-background border border-border rounded",
                                r#type: "number",
                                min: props.min_amount.unwrap_or(1).max(1).to_string(),
                                max: props.max_amount.map(|m| m.to_string()).unwrap_or_default(),
                                placeholder: "Custom amount",
                                value: "{custom_amount}",
                                oninput: move |e| {
                                    custom_amount.set(e.value());
                                    if let Ok(amt) = e.value().parse::<u64>() {
                                        zap_amount.set(amt);
                                        error_msg.set(validate_zap_amount(amt, props.min_amount, props.max_amount).err());
                                    }
                                },
                            }
                            span { class: "text-sm text-muted-foreground", "sats" }
                        }
                    }
                    ZapVisibilitySelector {
                        visibility: zap_visibility,
                        recipient: props.recipient_name.clone(),
                    }
                    // Multi-rail inline wallet switcher (never locked to a single wallet)
                    {
                        use nostrblue_protocol::wallet_keys::{find_rail_spec, rail_ids};
                        let settings_snap = settings_store::SETTINGS.read().clone();
                        let active_rails: Vec<String> = settings_snap
                            .payments
                            .effective_ordered_rails(&settings_snap)
                            .into_iter()
                            .filter(|r| {
                                !matches!(r.as_str(), rail_ids::NIP_A3_PAYTO | rail_ids::PAY_LATER)
                                    && (r != rail_ids::WEBLN || webln_available)
                            })
                            .collect();
                        if !active_rails.is_empty() {
                            rsx! {
                                div { class: "space-y-1.5",
                                    div { class: "flex items-center justify-between gap-2",
                                        span { class: "text-xs font-medium text-muted-foreground", "Pay with wallet" }
                                        Link {
                                            to: crate::routes::Route::SettingsPayments {},
                                            onclick: move |_| props.on_close.call(()),
                                            class: "text-xs text-primary hover:underline",
                                            "Manage wallets"
                                        }
                                    }
                                    div { class: "flex flex-wrap gap-1.5",
                                        button {
                                            r#type: "button",
                                            class: if selected_wallet_override.read().is_none() {
                                                "px-2.5 py-1 rounded-full text-xs font-medium bg-primary text-primary-foreground"
                                            } else {
                                                "px-2.5 py-1 rounded-full text-xs font-medium border border-border text-muted-foreground hover:text-foreground hover:bg-accent"
                                            },
                                            onclick: move |_| selected_wallet_override.set(None),
                                            "Auto"
                                        }
                                        for rail_id in active_rails.iter() {
                                            {
                                                let rid = rail_id.clone();
                                                let selected = selected_wallet_override
                                                    .read()
                                                    .as_deref()
                                                    == Some(rail_id.as_str());
                                                let label = find_rail_spec(rail_id)
                                                    .map(|s| s.short_label)
                                                    .unwrap_or(rail_id.as_str());
                                                rsx! {
                                                    button {
                                                        key: "zap-rail-{rail_id}",
                                                        r#type: "button",
                                                        class: if selected {
                                                            "px-2.5 py-1 rounded-full text-xs font-medium bg-primary text-primary-foreground"
                                                        } else {
                                                            "px-2.5 py-1 rounded-full text-xs font-medium border border-border text-muted-foreground hover:text-foreground hover:bg-accent"
                                                        },
                                                        onclick: move |_| selected_wallet_override.set(Some(rid.clone())),
                                                        "{label}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        } else {
                            rsx! {}
                        }
                    }
                    div { class: "space-y-2",
                        label { class: "block text-sm font-medium",
                            if *zap_visibility.read() == ZapVisibility::Private {
                                "Private message (optional)"
                            } else {
                                "Message (optional)"
                            }
                        }
                        textarea {
                            class: "w-full px-3 py-2 bg-background border border-border rounded resize-none",
                            rows: 3,
                            placeholder: if *zap_visibility.read() == ZapVisibility::Private {
                                "Encrypted message only the recipient can read..."
                            } else {
                                "Add a message with your zap..."
                            },
                            value: "{zap_message}",
                            oninput: move |e| zap_message.set(e.value()),
                        }
                    }
                    if let Some(err) = error_msg.read().as_ref() {
                        div { class: "bg-red-500/10 border border-red-500/20 text-red-500 p-3 rounded",
                            "{err}"
                        }
                    }
                    div { class: "flex gap-2 pt-2",
                        button {
                            class: "flex-1 bg-secondary text-secondary-foreground px-4 py-2 rounded hover:bg-secondary/90 transition",
                            onclick: move |_| props.on_close.call(()),
                            "Cancel"
                        }
                        button {
                            class: "flex-1 bg-yellow-500 text-white px-4 py-2 rounded hover:bg-yellow-600 transition font-medium disabled:opacity-50 disabled:cursor-not-allowed",
                            disabled: *loading.read() || validate_zap_amount(*zap_amount.read(), props.min_amount, props.max_amount).is_err(),
                            onclick: handle_zap,
                            if *loading.read() {
                                "⚡ Creating invoice..."
                            } else {
                                "⚡ Zap {zap_amount} sats"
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_zap_amount_enforces_bounds() {
        assert_eq!(clamp_zap_amount(0, None, None), 1);
        assert_eq!(clamp_zap_amount(21, Some(100), None), 100);
        assert_eq!(clamp_zap_amount(500, None, Some(100)), 100);
        assert_eq!(clamp_zap_amount(21, Some(50), Some(100)), 50);
        assert_eq!(clamp_zap_amount(75, Some(50), Some(100)), 75);
        assert_eq!(clamp_zap_amount(200, Some(50), Some(100)), 100);
    }

    #[test]
    fn validate_zap_amount_checks_min_and_max() {
        assert!(validate_zap_amount(0, None, None).is_err());
        assert!(validate_zap_amount(1, None, None).is_ok());
        assert!(validate_zap_amount(20, Some(21), Some(100)).is_err());
        assert!(validate_zap_amount(21, Some(21), Some(100)).is_ok());
        assert!(validate_zap_amount(100, Some(21), Some(100)).is_ok());
        assert!(validate_zap_amount(101, Some(21), Some(100)).is_err());
    }
}
