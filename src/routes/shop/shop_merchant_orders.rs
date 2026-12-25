//! Shop Merchant Orders — the seller's incoming orders.
use crate::components::icons::{MailIcon, SendIcon};
use crate::components::{
    CopyButton, OrderCard, OrderDetailsModal, OrderSide, OrdersPage, use_shop_orders,
};
use crate::routes::shop::header::{ShopHeader, ShopHubTab};
use crate::routes::Route;
use crate::stores::shop_store::{send_seller_payment_request, update_order_status};
#[cfg(any(feature = "scruple", feature = "bch"))]
use crate::stores::shop_store::send_seller_payment_options;
use crate::utils::format::truncate_id;
#[cfg(any(feature = "scruple", feature = "bch"))]
use crate::utils::nip99::OrderPaymentOption;
use crate::utils::nip99::{OrderStatus, ShippingStatus, ShopOrder};
use dioxus::prelude::*;

/// Order filter options
#[derive(Clone, Copy, PartialEq)]
enum OrderFilter {
    All,
    Pending,
    Confirmed,
    Processing,
    Completed,
}

impl OrderFilter {
    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Pending => "Pending",
            Self::Confirmed => "Confirmed",
            Self::Processing => "Processing",
            Self::Completed => "Completed",
        }
    }

    fn admits(self, order: &ShopOrder) -> bool {
        match self {
            Self::All => true,
            Self::Pending => order.status == OrderStatus::Pending,
            Self::Confirmed => order.status == OrderStatus::Confirmed,
            Self::Processing => order.status == OrderStatus::Processing,
            Self::Completed => order.status == OrderStatus::Completed,
        }
    }
}

/// Merchant orders page
#[component]
pub fn ShopMerchantOrders() -> Element {
    let navigator = use_navigator();
    let shop_orders = use_shop_orders(OrderSide::Seller);
    let mut filter = use_signal(|| OrderFilter::All);
    let mut selected_order = use_signal(|| None::<ShopOrder>);
    let updating = use_signal(|| false);
    let mut tracking_number = use_signal(String::new);
    let mut carrier = use_signal(String::new);
    let mut payment_req_input = use_signal(String::new);
    let mut sending_payment_req = use_signal(|| false);
    #[cfg(feature = "scruple")]
    let mut scruple_verify_busy = use_signal(|| false);
    #[cfg(feature = "scruple")]
    let mut scruple_verify_status = use_signal(|| None::<Result<String, String>>);
    #[cfg(feature = "bch")]
    let mut bch_verify_busy = use_signal(|| false);
    #[cfg(feature = "bch")]
    let mut bch_verify_status = use_signal(|| None::<Result<String, String>>);

    let shown: Vec<ShopOrder> = shop_orders
        .orders
        .read()
        .iter()
        .filter(|order| filter.read().admits(order))
        .cloned()
        .collect();
    let pending_count = shop_orders
        .orders
        .read()
        .iter()
        .filter(|order| order.status == OrderStatus::Pending)
        .count();

    // Change an order's status — and its shipment, when the change is a
    // shipment — then load the orders again and close the details. A plain
    // `Fn` closure, so every button can hold it: it holds the signals as
    // they are, and writes them through its own copies.
    let for_status = (selected_order, updating, shop_orders.reload);
    let set_status = move |status: OrderStatus, shipping: Option<ShippingStatus>, tracking: Option<String>, carrier: Option<String>| {
        let (selected_order, updating, reload) = for_status;
        let Some(order) = selected_order.read().clone() else { return };
        let mut updating = updating;
        updating.set(true);
        spawn(async move {
            if let Err(e) = update_order_status(&order.order_id, status, shipping, tracking, carrier).await {
                log::error!("Failed to update order: {}", e);
            }
            reload.call(());
            updating.set(false);
            let mut selected_order = selected_order;
            selected_order.set(None);
        });
    };

    // Opening an order: what was already shipped, if anything, is the
    // starting point of its shipping form.
    let for_select = (selected_order, tracking_number, carrier);
    let select = move |order: ShopOrder| {
        let (selected_order, tracking_number, carrier) = for_select;
        let mut tracking_number = tracking_number;
        let mut carrier = carrier;
        let mut selected_order = selected_order;
        tracking_number.set(order.tracking_number.clone().unwrap_or_default());
        carrier.set(order.carrier.clone().unwrap_or_default());
        selected_order.set(Some(order));
    };

    rsx! {
        div { class: "min-h-screen bg-background pb-24",
            ShopHeader { active_tab: ShopHubTab::Seller }
        if crate::stores::auth_store::is_authenticated() {
            OrdersPage {
                title: "My Shop".to_string(),
                header_extra: rsx! {},
                below_header: rsx! {
                    div { class: "flex border-b border-border",
                        Link {
                            to: Route::ShopMerchant {},
                            class: "flex-1 py-3 text-center text-muted-foreground hover:text-foreground transition",
                            "Products"
                        }
                        Link {
                            to: Route::ShopMerchantOrders {},
                            class: "flex-1 py-3 text-center font-medium border-b-2 border-blue-500 text-blue-500 relative",
                            "Orders"
                            if pending_count > 0 {
                                span { class: "absolute top-2 ml-1 bg-red-500 text-white text-xs rounded-full px-1.5",
                                    "{pending_count}"
                                }
                            }
                        }
                    }
                    div { class: "flex overflow-x-auto gap-2 px-4 py-3",
                        for f in [OrderFilter::All, OrderFilter::Pending, OrderFilter::Confirmed, OrderFilter::Processing, OrderFilter::Completed] {
                            button {
                                key: "{f.label()}",
                                class: if *filter.read() == f { "px-3 py-1 text-sm bg-blue-500 text-white rounded-full whitespace-nowrap" } else { "px-3 py-1 text-sm text-muted-foreground hover:text-foreground rounded-full whitespace-nowrap" },
                                onclick: move |_| filter.set(f),
                                "{f.label()}"
                            }
                        }
                    }
                },
                loading: *shop_orders.loading.read(),
                error: shop_orders.error.read().clone(),
                on_retry: shop_orders.reload,
                on_refresh: shop_orders.reload,
                count: shown.len(),
                empty: rsx! {
                    div { class: "text-center py-12",
                        div { class: "text-6xl mb-4", "📦" }
                        h2 { class: "text-xl font-semibold mb-2",
                            if *filter.read() == OrderFilter::All { "No Incoming Orders" } else { "No Orders" }
                        }
                        p { class: "text-muted-foreground",
                            if *filter.read() == OrderFilter::All {
                                "Orders from buyers will appear here"
                            } else {
                                "No orders match this filter"
                            }
                        }
                    }
                },
                div { class: "space-y-4",
                    for order in shown.iter() {
                        {
                            let buyer = if order.buyer_pubkey.len() > 8 {
                                format!("{}...", truncate_id(&order.buyer_pubkey, 8))
                            } else {
                                order.buyer_pubkey.clone()
                            };
                            rsx! {
                                OrderCard {
                                    order: order.clone(),
                                    on_select: select,
                                    beside_total: rsx! {
                                        span { class: "text-xs text-muted-foreground", "from {buyer}" }
                                    },
                                    div { class: "text-sm text-muted-foreground mb-2",
                                        "{order.items.len()} item(s)"
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if let Some(order) = selected_order.read().clone() {
                {
                    let on_close = move |_| {
                        selected_order.set(None);
                        #[cfg(feature = "scruple")]
                        scruple_verify_status.set(None);
                        #[cfg(feature = "bch")]
                        bch_verify_status.set(None);
                    };
                    rsx! {
                        OrderDetailsModal { order: order.clone(), on_close,
                            div { class: "border-t border-border pt-4 flex items-center justify-between gap-2",
                                div { class: "min-w-0",
                                    h3 { class: "font-medium mb-1", "Buyer" }
                                    p { class: "text-xs font-mono text-muted-foreground truncate", "{order.buyer_pubkey}" }
                                }
                                {
                                    let buyer_pk = order.buyer_pubkey.clone();
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-semibold border border-border hover:bg-accent transition shrink-0 cursor-pointer",
                                            onclick: move |_| {
                                                selected_order.set(None);
                                                crate::stores::dms::open_conversation_with(buyer_pk.clone());
                                                navigator.push(Route::DMs {});
                                            },
                                            MailIcon { class: "w-3.5 h-3.5" }
                                            "Chat with Buyer"
                                        }
                                    }
                                }
                            }
                            if order.paid_at.is_none() && order.status == OrderStatus::Pending {
                                {
                                    let oid_for_req = order.order_id.clone();
                                    let reload_cb = shop_orders.reload;
                                    #[cfg(feature = "scruple")]
                                    let oid_for_scruple_opts = order.order_id.clone();
                                    #[cfg(feature = "scruple")]
                                    let is_scruple_order = order.is_scruple();
                                    #[cfg(feature = "bch")]
                                    let oid_for_bch_opts = order.order_id.clone();
                                    #[cfg(feature = "bch")]
                                    let is_bch_order = order.is_bch();
                                    rsx! {
                                        div { class: "border-t border-border pt-4 space-y-2",
                                            h3 { class: "font-medium text-sm", "Send Payment Request (Kind 16)" }
                                            p { class: "text-xs text-muted-foreground",
                                                "Paste a BOLT11 Lightning invoice, Cashu request, Bitcoin Cash CashAddr (bitcoincash:q...), or Scruple L1 address (xsl1...) for this Pay-Later order."
                                            }
                                            div { class: "flex gap-2",
                                                input {
                                                    r#type: "text",
                                                    class: "flex-1 px-3 py-2 rounded-lg border border-border bg-background text-xs font-mono",
                                                    placeholder: "lnbc1..., creq..., bitcoincash:q..., or xsl1p...",
                                                    value: "{payment_req_input}",
                                                    oninput: move |e| payment_req_input.set(e.value()),
                                                }
                                                button {
                                                    r#type: "button",
                                                    disabled: *sending_payment_req.read() || payment_req_input.read().trim().is_empty(),
                                                    class: "inline-flex items-center gap-1 px-3 py-2 rounded-lg text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer shrink-0",
                                                    onclick: move |_| {
                                                        let req = payment_req_input.read().trim().to_string();
                                                        if req.is_empty() {
                                                            return;
                                                        }
                                                        let low = req.to_ascii_lowercase();
                                                        let method = if low.starts_with("creq") {
                                                            "cashu"
                                                        } else if low.starts_with("xsl1") || low.starts_with("scruple:") {
                                                            "scruple"
                                                        } else if nostrblue_protocol::bch_tips::normalize_cashaddr(&req).is_ok() {
                                                            "bch"
                                                        } else {
                                                            "lightning"
                                                        };
                                                        let oid = oid_for_req.clone();
                                                        sending_payment_req.set(true);
                                                        spawn(async move {
                                                            if send_seller_payment_request(&oid, method, &req).await.is_ok() {
                                                                payment_req_input.set(String::new());
                                                                reload_cb.call(());
                                                            }
                                                            sending_payment_req.set(false);
                                                        });
                                                    },
                                                    SendIcon { class: "w-3.5 h-3.5" }
                                                    if *sending_payment_req.read() { "Sending..." } else { "Send" }
                                                }
                                            }
                                            {
                                                #[cfg(feature = "scruple")]
                                                {
                                                    use crate::stores::scruple::{ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};
                                                    let ready = crate::stores::scruple::is_wallet_ready();
                                                    if is_scruple_order && ready {
                                                        let store = SCRUPLE_WALLET.resolve();
                                                        let feds = store.federations().read().clone();
                                                        let lock_pk = store.tip_sqisign_pk().read().clone();
                                                        let l1_addr = store.current_l1_address().read().clone();
                                                        let has_any = (lock_pk.is_some() && !feds.is_empty()) || l1_addr.is_some();
                                                        rsx! {
                                                            if has_any {
                                                                button {
                                                                    r#type: "button",
                                                                    disabled: *sending_payment_req.read(),
                                                                    class: "w-full py-2 px-3 rounded-lg text-xs font-semibold border border-teal-500/40 bg-teal-500/10 text-teal-600 dark:text-teal-300 hover:bg-teal-500/20 disabled:opacity-50 transition cursor-pointer",
                                                                    onclick: move |_| {
                                                                        let mut opts: Vec<OrderPaymentOption> = Vec::new();
                                                                        if let Some(ref pk) = lock_pk {
                                                                            for fed in &feds {
                                                                                opts.push(OrderPaymentOption {
                                                                                    medium: "scruple".to_string(),
                                                                                    reference: "ecash".to_string(),
                                                                                    detail: Some(format!("{}:{}", fed.federation_id, pk)),
                                                                                });
                                                                            }
                                                                        }
                                                                        if let Some(ref addr) = l1_addr {
                                                                            opts.push(OrderPaymentOption {
                                                                                medium: "scruple".to_string(),
                                                                                reference: "onchain".to_string(),
                                                                                detail: Some(addr.clone()),
                                                                            });
                                                                        }
                                                                        if opts.is_empty() {
                                                                            return;
                                                                        }
                                                                        let oid = oid_for_scruple_opts.clone();
                                                                        sending_payment_req.set(true);
                                                                        spawn(async move {
                                                                            if send_seller_payment_options(&oid, opts).await.is_ok() {
                                                                                reload_cb.call(());
                                                                            }
                                                                            sending_payment_req.set(false);
                                                                        });
                                                                    },
                                                                    "Send My Scruple Payment Options (eCash + L1)"
                                                                }
                                                            }
                                                        }
                                                    } else {
                                                        rsx! {}
                                                    }
                                                }
                                                #[cfg(not(feature = "scruple"))]
                                                {
                                                    rsx! {}
                                                }
                                            }
                                            {
                                                #[cfg(feature = "bch")]
                                                {
                                                    let bch_ready = crate::stores::bch::is_wallet_ready();
                                                    if is_bch_order && bch_ready {
                                                        rsx! {
                                                            button {
                                                                r#type: "button",
                                                                disabled: *sending_payment_req.read(),
                                                                class: "w-full py-2 px-3 rounded-lg text-xs font-semibold border border-emerald-500/40 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 hover:bg-emerald-500/20 disabled:opacity-50 transition cursor-pointer",
                                                                onclick: move |_| {
                                                                    let oid = oid_for_bch_opts.clone();
                                                                    sending_payment_req.set(true);
                                                                    spawn(async move {
                                                                        if let Ok(fresh_addr) = crate::stores::bch::allocate_receive_address().await {
                                                                            let opts = vec![OrderPaymentOption {
                                                                                medium: "bch".to_string(),
                                                                                reference: "onchain".to_string(),
                                                                                detail: Some(fresh_addr),
                                                                            }];
                                                                            if send_seller_payment_options(&oid, opts).await.is_ok() {
                                                                                reload_cb.call(());
                                                                            }
                                                                        }
                                                                        sending_payment_req.set(false);
                                                                    });
                                                                },
                                                                "Send My BCH Payment Address (Fresh HD Receive)"
                                                            }
                                                        }
                                                    } else {
                                                        rsx! {}
                                                    }
                                                }
                                                #[cfg(not(feature = "bch"))]
                                                {
                                                    rsx! {}
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            if let Some(ref proof) = order.payment_proof {
                                div { class: "border-t border-border pt-4 space-y-2.5",
                                    div { class: "flex items-center justify-between gap-2",
                                        h3 { class: "font-medium text-sm", "Payment Receipt Proof" }
                                        if let Some(ref method) = order.payment_method {
                                            span { class: "text-[11px] font-mono px-2 py-0.5 rounded bg-muted text-muted-foreground",
                                                "{method}"
                                            }
                                        }
                                    }
                                    div { class: "flex items-center gap-2",
                                        code { class: "text-[11px] font-mono break-all flex-1 bg-muted/50 px-2.5 py-1.5 rounded border border-border",
                                            "{nostrblue_protocol::format::truncate_mid(proof, 36, 24, \"...\")}"
                                        }
                                        CopyButton {
                                            value: proof.clone(),
                                            icon: true,
                                            label: String::new(),
                                            copied_label: String::new(),
                                            title: "Copy payment proof".to_string(),
                                            class: "p-2 hover:bg-accent rounded transition shrink-0".to_string(),
                                        }
                                    }
                                    {
                                        #[cfg(feature = "scruple")]
                                        {
                                            let is_scash = proof.starts_with("scashA");
                                            let is_l1_txid = order.is_scruple()
                                                && proof.len() == 64
                                                && proof.chars().all(|c| c.is_ascii_hexdigit());
                                            let proof_for_claim = proof.clone();
                                            let proof_for_verify = proof.clone();
                                            let expected_grains = order.amount_grains.unwrap_or(0);
                                            let verify_l1_addr = {
                                                use crate::stores::scruple::{ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};
                                                order
                                                    .scruple_l1_option()
                                                    .or_else(|| SCRUPLE_WALLET.resolve().current_l1_address().read().clone())
                                            };
                                            rsx! {
                                                if is_scash {
                                                    button {
                                                        r#type: "button",
                                                        disabled: *scruple_verify_busy.read(),
                                                        class: "w-full py-2 px-3 rounded-lg text-xs font-semibold bg-teal-600 text-white hover:bg-teal-700 disabled:opacity-50 transition cursor-pointer",
                                                        onclick: move |_| {
                                                            let tok = proof_for_claim.clone();
                                                            scruple_verify_busy.set(true);
                                                            scruple_verify_status.set(None);
                                                            spawn(async move {
                                                                match crate::stores::scruple::receive_ecash_token(&tok).await {
                                                                    Ok(note) => {
                                                                        let amt = nostrblue_protocol::scruple_tips::format_scruple_auto(note.amount);
                                                                        scruple_verify_status.set(Some(Ok(format!(
                                                                            "Claimed ℈ {amt} into your Scruple eCash wallet!"
                                                                        ))));
                                                                    }
                                                                    Err(e) => scruple_verify_status.set(Some(Err(e))),
                                                                }
                                                                scruple_verify_busy.set(false);
                                                            });
                                                        },
                                                        if *scruple_verify_busy.read() { "Claiming..." } else { "Claim Scruple eCash Token" }
                                                    }
                                                } else if is_l1_txid {
                                                    div { class: "flex flex-wrap items-center gap-2",
                                                        a {
                                                            href: "{nostrblue_protocol::scruple_uri::explorer_tx_url(&proof)}",
                                                            target: "_blank",
                                                            rel: "noopener noreferrer",
                                                            class: "text-xs font-medium text-teal-600 dark:text-teal-400 hover:underline",
                                                            "View on Scruple Explorer ↗"
                                                        }
                                                    }
                                                    if let Some(target_addr) = verify_l1_addr {
                                                        button {
                                                            r#type: "button",
                                                            disabled: *scruple_verify_busy.read(),
                                                            class: "w-full py-2 px-3 rounded-lg text-xs font-semibold border border-teal-500/40 bg-teal-500/10 text-teal-600 dark:text-teal-300 hover:bg-teal-500/20 disabled:opacity-50 transition cursor-pointer",
                                                            onclick: move |_| {
                                                                let txid = proof_for_verify.clone();
                                                                let addr = target_addr.clone();
                                                                scruple_verify_busy.set(true);
                                                                scruple_verify_status.set(None);
                                                                spawn(async move {
                                                                    match crate::stores::scruple::verify_l1_payment_detailed(&txid, &addr, expected_grains).await {
                                                                        Ok(Some(v)) if v.double_spend_detected => {
                                                                            scruple_verify_status.set(Some(Err(format!(
                                                                                "DANGER — DOUBLE-SPEND DETECTED (DSProof) on 0-conf tx {}! DO NOT ship or approve this order.",
                                                                                &v.txid[..v.txid.len().min(14)]
                                                                            ))));
                                                                        }
                                                                        Ok(Some(v)) => {
                                                                            let amt = nostrblue_protocol::scruple_tips::format_scruple_auto(v.paid_grains);
                                                                            let conf_txt = if v.confirmed {
                                                                                format!("confirmed ({} conf)", v.confirmations)
                                                                            } else {
                                                                                "0-conf mempool — wait for 1+ block before shipping high-value items".to_string()
                                                                            };
                                                                            scruple_verify_status.set(Some(Ok(format!(
                                                                                "Verified {amt} to your L1 address ({conf_txt})."
                                                                            ))));
                                                                        }
                                                                        Ok(None) => scruple_verify_status.set(Some(Err(
                                                                            "Transaction not yet found or output below expected amount.".to_string()
                                                                        ))),
                                                                        Err(e) => scruple_verify_status.set(Some(Err(e))),
                                                                    }
                                                                    scruple_verify_busy.set(false);
                                                                });
                                                            },
                                                            if *scruple_verify_busy.read() { "Verifying on Electrum..." } else { "Verify L1 Payment on Electrum" }
                                                        }
                                                    }
                                                }
                                                if let Some(ref res) = *scruple_verify_status.read() {
                                                    match res {
                                                        Ok(msg) => rsx! {
                                                            p { class: "text-xs text-emerald-600 dark:text-emerald-400 bg-emerald-500/10 p-2 rounded-lg", "{msg}" }
                                                        },
                                                        Err(err) => rsx! {
                                                            p { class: "text-xs text-destructive bg-destructive/10 p-2 rounded-lg", "{err}" }
                                                        },
                                                    }
                                                }
                                            }
                                        }
                                        #[cfg(not(feature = "scruple"))]
                                        {
                                            rsx! {}
                                        }
                                    }
                                    {
                                        #[cfg(feature = "bch")]
                                        {
                                            let is_bch_txid = order.is_bch()
                                                && proof.len() == 64
                                                && proof.chars().all(|c| c.is_ascii_hexdigit());
                                            let proof_for_bch_verify = proof.clone();
                                            let expected_bch_sats = order.amount_bch_sats.unwrap_or(0);
                                            let verify_bch_addrs: Vec<String> = {
                                                use crate::stores::bch::{BchWalletStoreStoreExt, BCH_WALLET};
                                                let mut addrs = Vec::new();
                                                if let Some(opt_addr) = order.bch_onchain_option() {
                                                    addrs.push(opt_addr);
                                                }
                                                if addrs.is_empty() {
                                                    let store = BCH_WALLET.resolve();
                                                    if let Some(pub_addr) = store.published_tip_address().read().clone() {
                                                        addrs.push(pub_addr);
                                                    }
                                                    if let Some(cur_addr) = store.current_receive_address().read().clone()
                                                        && !addrs.contains(&cur_addr)
                                                    {
                                                        addrs.push(cur_addr);
                                                    }
                                                }
                                                addrs
                                            };
                                            rsx! {
                                                if is_bch_txid {
                                                    div { class: "flex flex-wrap items-center gap-2",
                                                        a {
                                                            href: "{nostrblue_protocol::bch_uri::explorer_tx_url(proof)}",
                                                            target: "_blank",
                                                            rel: "noopener noreferrer",
                                                            class: "text-xs font-medium text-emerald-600 dark:text-emerald-400 hover:underline",
                                                            "View on BCH Block Explorer ↗"
                                                        }
                                                    }
                                                    if !verify_bch_addrs.is_empty() {
                                                        button {
                                                            r#type: "button",
                                                            disabled: *bch_verify_busy.read(),
                                                            class: "w-full py-2 px-3 rounded-lg text-xs font-semibold border border-emerald-500/40 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 hover:bg-emerald-500/20 disabled:opacity-50 transition cursor-pointer",
                                                            onclick: move |_| {
                                                                let txid = proof_for_bch_verify.clone();
                                                                let addrs = verify_bch_addrs.clone();
                                                                bch_verify_busy.set(true);
                                                                bch_verify_status.set(None);
                                                                spawn(async move {
                                                                    match crate::stores::bch::verify_bch_payment(
                                                                        &txid,
                                                                        &addrs,
                                                                        expected_bch_sats,
                                                                        true,
                                                                    )
                                                                    .await
                                                                    {
                                                                        Ok(v) if v.double_spend_detected => {
                                                                            bch_verify_status.set(Some(Err(format!(
                                                                                "DANGER — DOUBLE-SPEND DETECTED (DSProof) on 0-conf tx {}! DO NOT ship or approve this order.",
                                                                                &v.txid[..v.txid.len().min(14)]
                                                                            ))));
                                                                        }
                                                                        Ok(v) if v.paid_sats < expected_bch_sats => {
                                                                            bch_verify_status.set(Some(Err(format!(
                                                                                "UNDERPAID — Received {} but expected {} (shortfall of {} sats).",
                                                                                nostrblue_protocol::bch_tips::format_bch_auto(v.paid_sats),
                                                                                nostrblue_protocol::bch_tips::format_bch_auto(expected_bch_sats),
                                                                                expected_bch_sats.saturating_sub(v.paid_sats),
                                                                            ))));
                                                                        }
                                                                        Ok(v) => {
                                                                            let amt = nostrblue_protocol::bch_tips::format_bch_auto(v.paid_sats);
                                                                            let conf_txt = if v.confirmed {
                                                                                if v.spv_merkle_verified {
                                                                                    format!("{} confirmations (SPV Merkle verified)", v.confirmations)
                                                                                } else {
                                                                                    format!("{} confirmations", v.confirmations)
                                                                                }
                                                                            } else {
                                                                                "0-conf mempool (no DSProof) — wait for 1+ block before shipping high-value items".to_string()
                                                                            };
                                                                            bch_verify_status.set(Some(Ok(format!(
                                                                                "Verified {amt} to your BCH address ({conf_txt})."
                                                                            ))));
                                                                        }
                                                                        Err(e) => bch_verify_status.set(Some(Err(e))),
                                                                    }
                                                                    bch_verify_busy.set(false);
                                                                });
                                                            },
                                                            if *bch_verify_busy.read() { "Verifying on Fulcrum..." } else { "Verify BCH Payment on Fulcrum" }
                                                        }
                                                    }
                                                }
                                                if let Some(ref res) = *bch_verify_status.read() {
                                                    match res {
                                                        Ok(msg) => rsx! {
                                                            p { class: "text-xs text-emerald-600 dark:text-emerald-400 bg-emerald-500/10 p-2 rounded-lg", "{msg}" }
                                                        },
                                                        Err(err) => rsx! {
                                                            p { class: "text-xs font-semibold text-destructive bg-destructive/10 border border-destructive/30 p-2.5 rounded-lg", "{err}" }
                                                        },
                                                    }
                                                }
                                            }
                                        }
                                        #[cfg(not(feature = "bch"))]
                                        {
                                            rsx! {}
                                        }
                                    }
                                }
                            }
                            div { class: "border-t border-border pt-4 space-y-4",
                                h3 { class: "font-medium", "Update Status" }
                                div { class: "flex flex-wrap gap-2",
                                    if order.status == OrderStatus::Pending {
                                        button {
                                            class: "px-4 py-2 bg-green-500 hover:bg-green-600 text-white rounded-lg text-sm font-medium transition disabled:opacity-50 disabled:cursor-not-allowed",
                                            disabled: *updating.read(),
                                            onclick: move |_| set_status(OrderStatus::Confirmed, None, None, None),
                                            "Confirm Order"
                                        }
                                    }
                                    if order.status == OrderStatus::Confirmed {
                                        button {
                                            class: "px-4 py-2 bg-blue-500 hover:bg-blue-600 text-white rounded-lg text-sm font-medium transition disabled:opacity-50 disabled:cursor-not-allowed",
                                            disabled: *updating.read(),
                                            onclick: move |_| set_status(OrderStatus::Processing, None, None, None),
                                            "Start Processing"
                                        }
                                    }
                                    if order.status == OrderStatus::Processing {
                                        div { class: "w-full space-y-3",
                                            div { class: "grid grid-cols-2 gap-2",
                                                input {
                                                    r#type: "text",
                                                    class: "px-3 py-2 bg-muted rounded-lg text-sm",
                                                    placeholder: "Tracking number",
                                                    value: "{tracking_number}",
                                                    oninput: move |e| tracking_number.set(e.value()),
                                                }
                                                input {
                                                    r#type: "text",
                                                    class: "px-3 py-2 bg-muted rounded-lg text-sm",
                                                    placeholder: "Carrier (USPS, FedEx...)",
                                                    value: "{carrier}",
                                                    oninput: move |e| carrier.set(e.value()),
                                                }
                                            }
                                            button {
                                                class: "w-full py-2 bg-purple-500 hover:bg-purple-600 text-white rounded-lg text-sm font-medium transition disabled:opacity-50 disabled:cursor-not-allowed",
                                                disabled: *updating.read(),
                                                onclick: move |_| {
                                                    let tracking = (!tracking_number.read().is_empty()).then(|| tracking_number.read().clone());
                                                    let carrier = (!carrier.read().is_empty()).then(|| carrier.read().clone());
                                                    set_status(OrderStatus::Processing, Some(ShippingStatus::Shipped), tracking, carrier)
                                                },
                                                "Mark as Shipped"
                                            }
                                        }
                                    }
                                    {
                                        // Something that ships can only be completed once it is shipped.
                                        let ships = order.shipping_address.is_some();
                                        let shipped = order.shipping_status == Some(ShippingStatus::Shipped);
                                        (order.status == OrderStatus::Processing && (!ships || shipped)).then(|| rsx! {
                                            button {
                                                class: "px-4 py-2 bg-green-500 hover:bg-green-600 text-white rounded-lg text-sm font-medium transition disabled:opacity-50 disabled:cursor-not-allowed",
                                                disabled: *updating.read(),
                                                onclick: move |_| set_status(OrderStatus::Completed, Some(ShippingStatus::Delivered), None, None),
                                                if ships { "Mark Delivered" } else { "Complete Order" }
                                            }
                                        })
                                    }
                                }
                            }
                        }
                    }
                }
            }
        } else {
            crate::components::ApiAuthRequiredState {
                description: Some("Sign in to see your shop's orders".to_string()),
                back_to: Some(Route::ShopMerchant {}),
                back_label: "Back to My Shop".to_string(),
            }
        }
        }
    }
}
