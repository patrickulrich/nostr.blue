use crate::components::mostro::order_detail_body::OrderDetailBody;
use crate::routes::mostro::header::MostroHeader;
use crate::routes::Route;
use crate::stores::social::p2p_store;
use crate::utils::nip69::P2POrder;
use dioxus::prelude::*;
use nostr::nips::nip01::Coordinate;
use nostr::prelude::*;
use nostr_sdk::prelude::Kind as NostrKind;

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

    // Fetch once per `naddr` change when not already in cache.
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
                let coord = match Coordinate::parse(&naddr_clone) {
                    Ok(c) => c,
                    Err(_) => {
                        if !load_guard.is_stale(stamp) {
                            error_msg.set(Some("Invalid order address".to_string()));
                            loading.set(false);
                        }
                        return;
                    }
                };
                let pk = coord.public_key;
                let d = coord.identifier.clone();
                let filter = Filter::new()
                    .kind(NostrKind::Custom(coord.kind.as_u16()))
                    .author(pk)
                    .identifier(&d)
                    .limit(1);
                let client = match crate::stores::nostr_client::get_client() {
                    Some(c) => c,
                    None => {
                        if !load_guard.is_stale(stamp) {
                            error_msg.set(Some("Client not ready".to_string()));
                            loading.set(false);
                        }
                        return;
                    }
                };
                let connected =
                    crate::stores::relay::specialty::ensure_p2p_relays_connected(&client).await;
                if load_guard.is_stale(stamp) {
                    return;
                }
                let fetch_result = if !connected.is_empty() {
                    let targets: Vec<_> = connected
                        .into_iter()
                        .filter_map(|u| nostr::types::RelayUrl::parse(&u).ok())
                        .map(|u| (u, vec![filter.clone()]))
                        .collect();
                    if targets.is_empty() {
                        crate::stores::nostr_client::fetch_with_client(
                            &client,
                            crate::stores::nostr_client::FetchTarget::Auto(vec![filter]),
                            crate::stores::nostr_client::FetchProfile::Std,
                        )
                        .await
                    } else {
                        crate::stores::nostr_client::fetch_with_client(
                            &client,
                            crate::stores::nostr_client::FetchTarget::Targeted(targets),
                            crate::stores::nostr_client::FetchProfile::Std,
                        )
                        .await
                    }
                } else {
                    crate::stores::nostr_client::fetch_with_client(
                        &client,
                        crate::stores::nostr_client::FetchTarget::Auto(vec![filter]),
                        crate::stores::nostr_client::FetchProfile::Std,
                    )
                    .await
                };
                if load_guard.is_stale(stamp) {
                    return;
                }
                match fetch_result {
                    Ok(events) => {
                        if let Some(event) = events.iter().max_by_key(|e| e.created_at) {
                            match crate::utils::nip69::parse_p2p_order(event) {
                                Ok(parsed) => {
                                    p2p_store::cache_order(parsed.clone());
                                    fetched_order.set(Some(parsed));
                                }
                                Err(e) => {
                                    error_msg.set(Some(format!("Failed to parse order: {e}")));
                                }
                            }
                        } else {
                            error_msg.set(Some("Order not found".to_string()));
                        }
                    }
                    Err(e) => {
                        error_msg.set(Some(format!("Failed to fetch: {e}")));
                    }
                }
                loading.set(false);
            });
        },
    ));

    let order = cached_order.or_else(|| fetched_order.read().clone());
    let subtitle = order.as_ref().map(|o| {
        let oid = &o.order_id;
        if oid.len() > 12 {
            format!("{}…{}", &oid[..8], &oid[oid.len() - 4..])
        } else {
            oid.clone()
        }
    });

    rsx! {
        div { class: "min-h-screen bg-background pb-24",
            MostroHeader {
                back_to: Some(Route::MostroHome {}),
                title: Some("Order Detail".to_string()),
                subtitle,
            }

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
                        onclick: move |_| { let _ = nav.push(Route::MostroHome {}); },
                        "Back to Order Book"
                    }
                }
            } else if let Some(ord) = order {
                OrderDetailBody { order: ord }
            }
        }
    }
}
