use crate::components::mostro::order_detail_body::OrderDetailBody;
use crate::routes::mostro::header::MostroHeader;
use crate::stores::social::p2p_store;
use crate::utils::nip69::P2POrder;
use dioxus::prelude::*;
use nostr::nips::nip19::Nip19Coordinate;
use nostr::prelude::*;

#[component]
pub fn MostroOrderDetail(naddr: String) -> Element {
    let nav = navigator();
    let mut loading = use_signal(|| false);
    let mut error_msg = use_signal(|| None::<String>);
    let mut fetched_order = use_signal(|| None::<P2POrder>);
    let load_guard = crate::hooks::use_stale_guard::use_stale_guard();

    let cached_order = p2p_store::get_cached_order(&naddr);
    let has_cached = cached_order.is_some();
    let client_initialized = *crate::stores::nostr_client::CLIENT_INITIALIZED.read();

    // Parse coordinate + embedded relay hints for both initial fetch and live updates.
    let parsed_nip19 = Nip19Coordinate::from_bech32(&naddr).ok();
    let live_filter = parsed_nip19.as_ref().map(|n19| {
        p2p_store::order_filter_by_coordinate(
            n19.coordinate.public_key,
            &n19.coordinate.identifier,
        )
        .since(crate::stores::mostro::client::live_since_timestamp())
    });
    let live_relays: Vec<String> = {
        let mut urls = crate::stores::relay::specialty::resolve_p2p_relay_urls();
        if let Some(ref n19) = parsed_nip19 {
            for r in &n19.relays {
                let s = r.to_string();
                if !urls.iter().any(|u| u == &s) {
                    urls.push(s);
                }
            }
        }
        urls
    };

    // Live kind-38383 subscription: updates `cached_order` in real time if the
    // order is taken, canceled, or expires while the user is reading it.
    crate::hooks::use_relay_subscription_to(
        live_filter,
        None,
        live_relays,
        move |event: &nostr::event::Event| {
            p2p_store::upsert_order_from_event(event);
            crate::stores::mostro::reconciliation::reconcile_order_event(event);
        },
    );

    // Fetch via `p2p_store::fetch_order_by_naddr` (honoring `nip19.relays` hints)
    // whenever `naddr` changes and isn't already in cache.
    use_effect(use_reactive(
        (&naddr, &has_cached, &client_initialized),
        move |(naddr_clone, has_cached, initialized)| {
            if has_cached {
                load_guard.bump();
                loading.set(false);
                error_msg.set(None);
                return;
            }
            if !initialized {
                return;
            }
            let stamp = load_guard.bump();
            fetched_order.set(None);
            error_msg.set(None);
            loading.set(true);
            spawn(async move {
                match p2p_store::fetch_order_by_naddr(&naddr_clone).await {
                    Ok(Some(parsed)) => {
                        if !load_guard.is_stale(stamp) {
                            fetched_order.set(Some(parsed));
                        }
                    }
                    Ok(None) => {
                        if !load_guard.is_stale(stamp) {
                            error_msg.set(Some("Order not found".to_string()));
                        }
                    }
                    Err(e) => {
                        if !load_guard.is_stale(stamp) {
                            error_msg.set(Some(e));
                        }
                    }
                }
                if !load_guard.is_stale(stamp) {
                    loading.set(false);
                }
            });
        },
    ));

    let order = cached_order.or_else(|| fetched_order.read().clone());
    let subtitle = order
        .as_ref()
        .map(|o| nostrblue_protocol::format::truncate_mid(&o.order_id, 8, 4, "…"));

    rsx! {
        div { class: "bg-background",
            MostroHeader {
                back_to: Some(crate::route_paths::mostro_home().into()),
                title: Some("Order Detail".to_string()),
                subtitle,
            }

            div { class: "pt-[var(--shell-warning-dock-height,0px)] lg:pt-0",
                if *loading.read() {
                    div { class: "max-w-3xl mx-auto px-4 py-5 space-y-4 animate-pulse",
                        div { class: "h-20 rounded-2xl bg-muted" }
                        div { class: "h-56 rounded-2xl bg-muted" }
                        div { class: "h-24 rounded-2xl bg-muted" }
                    }
                } else if let Some(err) = error_msg.read().as_ref() {
                    div { class: "max-w-md mx-auto px-4 py-12 text-center space-y-4",
                        p { class: "text-sm text-destructive", "{err}" }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 bg-primary text-primary-foreground rounded-xl text-sm font-semibold cursor-pointer",
                            onclick: move |_| { let _ = nav.push(crate::route_paths::mostro_home()); },
                            "Back to Order Book"
                        }
                    }
                } else if let Some(ord) = order {
                    OrderDetailBody { order: ord }
                }
            }
        }
    }
}
