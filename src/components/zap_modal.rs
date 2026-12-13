use crate::services::lnurl;
use crate::stores::nostr_client::get_client;
#[cfg(feature = "cashu")]
use crate::stores::cashu;
use crate::components::LightningInvoicePanel;
use crate::platform::lightning;
use crate::stores::publish_queue::signing::sign_event_builder_with_signer;
use crate::stores::{nwc_store, settings_store, signer};
use crate::utils::nips::dip03::{self, ZapVisibility};
use dioxus::hooks::use_reactive;
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions, Toasts};
use nostr::prelude::{EventId, PublicKey, RelayUrl};
use std::time::Duration;
#[cfg(feature = "cashu")]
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

    if relays.is_empty() {
        if let Some(client) = get_client() {
            for relay in client.relays().await.into_keys() {
                if relays.iter().all(|existing| existing != &relay) {
                    relays.push(relay);
                }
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
    match nwc_store::pay_invoice(invoice.to_string()).await {
        Ok(_) => {
            log::info!("NWC payment successful");
            loading.set(false);
            zap_sent(&toast, "Nostr Wallet Connect");
            Ok(true)
        }
        Err(e) => {
            log::warn!("NWC payment failed: {}", e);
            Ok(false)
        }
    }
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
    pub on_close: EventHandler<()>,
}
#[component]
pub fn ZapModal(props: ZapModalProps) -> Element {
    let open = use_signal(|| true);
    let initial_amount = props.initial_amount.unwrap_or(21);
    let initial_custom_amount = props
        .initial_amount
        .filter(|amount| !PRESET_AMOUNTS.contains(amount))
        .map(|amount| amount.to_string())
        .unwrap_or_default();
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
    let webln_available = lightning::webln_available();
    let toast = consume_toast();
    #[cfg(feature = "cashu")]
    let mut nutzap_mint = use_signal(|| None::<cashu::NutzapMint>);
    #[cfg(feature = "cashu")]
    let mut checking_nutzap = use_signal(|| false);
    #[cfg(feature = "cashu")]
    let nutzap_request_version = use_stale_guard();
    {
        let initial_amount_prop = props.initial_amount;
        use_effect(use_reactive!(|initial_amount_prop| {
            let initial_amount = initial_amount_prop.unwrap_or(21);
            let initial_custom_amount = initial_amount_prop
                .filter(|amount| !PRESET_AMOUNTS.contains(amount))
                .map(|amount| amount.to_string())
                .unwrap_or_default();
            zap_amount.set(initial_amount);
            custom_amount.set(initial_custom_amount);
        }));
    }
    #[cfg(feature = "cashu")]
    {
        let recipient_pubkey = props.recipient_pubkey.clone();
        use_effect(use_reactive!(|recipient_pubkey| {
            let current_version = nutzap_request_version.bump();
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
    let handle_zap = move |_| {
        let recipient_pubkey_str = props.recipient_pubkey.clone();
        let mut lud16 = props.lud16.clone();
        let lud06 = props.lud06.clone();
        // NIP-A3: when the profile declares a lightning payment target and
        // no kind-0 lightning address exists, zap the declared target.
        if lud16.is_none() && lud06.is_none() {
            if let Some(target) = payto_targets
                .read()
                .iter()
                .find(|t| crate::utils::nips::nipa3::render_kind_for(t)
                    == crate::utils::nips::nipa3::RenderKind::NativeLightning)
            {
                lud16 = Some(target.address.clone());
            }
        }
        let amount = *zap_amount.read();
        let message = zap_message.read().clone();
        let visibility = *zap_visibility.read();
        let event_id_str = props.event_id.clone();
        let relay_hints = props.relay_hints.clone();
        let toast_api = toast;
        loading.set(true);
        error_msg.set(None);
        invoice.set(None);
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
            let recipient_pubkey = match PublicKey::parse(&recipient_pubkey_str) {
                Ok(pk) => pk,
                Err(e) => {
                    error_msg.set(Some(format!("Invalid recipient pubkey: {}", e)));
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
            let payment_preference = settings_store::SETTINGS
                .read()
                .payment_method_preference
                .clone();
            let nwc_available = nwc_store::is_connected();
            match payment_preference.as_str() {
                #[cfg(feature = "cashu")]
                "cashu_first" => {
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
                        if let Some(mint) = nutzap_mint.read().as_ref() {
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
                                            props.on_close.call(());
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
                            props.on_close.call(());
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
                            props.on_close.call(());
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
                            props.on_close.call(());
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
                        props.on_close.call(());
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
                            props.on_close.call(());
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
            class: "bg-background shadow-lg mx-4 max-h-[90vh] overflow-y-auto".to_string(),
            on_close: Some(EventHandler::new(move |_| {
                props.on_close.call(());
            })),
            div { class: "flex items-center justify-between p-4 border-b border-border",
                DialogTitle { class: "text-xl font-bold", "⚡ Zap {props.recipient_name}" }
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
                if let Some(inv) = invoice.read().clone() {
                    LightningInvoicePanel {
                        invoice: inv,
                        on_paid: move |_| props.on_close.call(()),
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
                        if generic_targets.is_empty() {
                            rsx! {}
                        } else {
                            rsx! {
                                div { class: "flex flex-wrap gap-2 mb-2",
                                    button {
                                        class: if selected_payto.read().is_none() {
                                            "px-3 py-1.5 rounded-full bg-primary text-primary-foreground text-sm font-medium"
                                        } else {
                                            "px-3 py-1.5 rounded-full border border-border text-sm hover:bg-accent"
                                        },
                                        r#type: "button",
                                        onclick: move |_| selected_payto.set(None),
                                        "⚡ Lightning"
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
                                                    onclick: move |_| selected_payto.set(Some(target.clone())),
                                                    "{crate::utils::nips::nipa3::label_for(&target)}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if let Some(target) = selected_payto.read().clone() {
                        crate::components::PayToTargetPanel { target: target.clone() }
                    } else {
                    {
                        #[cfg(feature = "cashu")]
                        {
                            rsx! {
                                if settings_store::SETTINGS.read().payment_method_preference == "cashu_first" {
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
                        label { class: "block text-sm font-medium mb-2", "Select Amount (sats)" }
                        div { class: "grid grid-cols-3 gap-2",
                            for amount in PRESET_AMOUNTS {
                                button {
                                    class: if *zap_amount.read() == amount { "px-4 py-2 rounded bg-primary text-primary-foreground font-medium" } else { "px-4 py-2 rounded bg-secondary text-secondary-foreground hover:bg-secondary/80" },
                                    onclick: move |_| {
                                        custom_amount.set(String::new());
                                        zap_amount.set(amount);
                                    },
                                    "{amount}"
                                }
                            }
                        }
                        div { class: "flex items-center gap-2 mt-2",
                            input {
                                class: "flex-1 px-3 py-2 bg-background border border-border rounded",
                                r#type: "number",
                                placeholder: "Custom amount",
                                value: "{custom_amount}",
                                oninput: move |e| {
                                    custom_amount.set(e.value());
                                    if let Ok(amt) = e.value().parse::<u64>() {
                                        zap_amount.set(amt);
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
                            class: "flex-1 bg-yellow-500 text-white px-4 py-2 rounded hover:bg-yellow-600 transition font-medium",
                            disabled: *loading.read(),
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
