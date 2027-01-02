//! Mostro deep link handler component.
//!
//! Phase 11: mounted at the app root. Does two things:
//!
//! 1. **Detection**: checks `window.location.hash` on initial load and
//!    listens for `hashchange` events for `mostro:` prefixed URLs. When
//!    found, parses the URL and dispatches `handle_mostro_deep_link`.
//!
//! 2. **Navigation**: watches `PENDING_DEEP_LINK` and navigates to
//!    `P2POrderDetail` when a pending deep link is set.

use dioxus::prelude::*;

use crate::components::modal::{DialogDescription, DialogTitle, Modal};
use crate::components::mostro::use_mostro_back_dismiss;
use crate::services::mostro_deeplink;
use crate::utils::format::truncate_pubkey;

/// Router-scoped component that handles Mostro deep links, safe navigation,
/// and the explicit daemon-switch confirmation modal.
#[component]
pub fn MostroDeepLinkHandler() -> Element {
    let mut switching = use_signal(|| false);
    let mut switch_anyway = use_signal(|| false);
    let mut switch_error = use_signal(|| None::<String>);
    let open = use_signal(|| true);

    // Phase 11.2: on mount, check window.location.hash for a `mostro:` deep
    // link and subscribe to `hashchange` events, cleaning up the listener on
    // unmount instead of leaking via `Closure::forget()`.
    //
    // Runtime safety: the JS `hashchange` closure runs OUTSIDE any Dioxus
    // runtime scope, so it NEVER calls `dioxus::prelude::spawn` or touches
    // signals directly — it only extracts the raw `mostro:` URL and forwards it
    // over a lock-free `mpsc::unbounded` channel to a `use_future` inside the
    // Dioxus runtime. Deep links are held until `CLIENT_INITIALIZED == true`
    // so cold-start links are never lost before Nostr relays boot.
    #[cfg(feature = "web")]
    {
        use futures::StreamExt;
        use wasm_bindgen::closure::Closure;
        use wasm_bindgen::JsCast;

        type HashChangeSlot = std::rc::Rc<std::cell::RefCell<Option<Closure<dyn FnMut()>>>>;

        let mut queued_raw_url: Signal<Option<String>> = use_signal(|| None);
        let client_initialized = *crate::stores::nostr_client::CLIENT_INITIALIZED.read();
        let hash_cb_holder: HashChangeSlot =
            use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(None)));
        let (tx, rx_slot) = use_hook(|| {
            let (tx, rx) = futures::channel::mpsc::unbounded::<String>();
            (tx, std::rc::Rc::new(std::cell::RefCell::new(Some(rx))))
        });

        let rx_for_future = rx_slot.clone();
        use_future(move || {
            let rx_opt = rx_for_future.borrow_mut().take();
            async move {
                let Some(mut rx) = rx_opt else {
                    return;
                };
                while let Some(url) = rx.next().await {
                    queued_raw_url.set(Some(url));
                }
            }
        });

        let holder_for_effect = hash_cb_holder.clone();
        let tx_for_effect = tx.clone();
        use_effect(move || {
            if let Some(url) = extract_hash_deep_link() {
                queued_raw_url.set(Some(url));
            }
            if holder_for_effect.borrow().is_some() {
                return;
            }
            if let Some(window) = web_sys::window() {
                let tx_cb = tx_for_effect.clone();
                let cb = Closure::<dyn FnMut()>::new(move || {
                    if let Some(url) = extract_hash_deep_link() {
                        let _ = tx_cb.unbounded_send(url);
                    }
                });
                let _ = window.add_event_listener_with_callback(
                    "hashchange",
                    cb.as_ref().unchecked_ref(),
                );
                *holder_for_effect.borrow_mut() = Some(cb);
            }
        });

        use_effect(use_reactive(&client_initialized, move |initialized| {
            if !initialized {
                return;
            }
            let pending = queued_raw_url.read().clone();
            if let Some(url) = pending {
                queued_raw_url.set(None);
                spawn(async move {
                    process_mostro_url(&url).await;
                });
            }
        }));

        use_drop(move || {
            if let Some(cb) = hash_cb_holder.borrow_mut().take()
                && let Some(window) = web_sys::window()
            {
                let _ = window.remove_event_listener_with_callback(
                    "hashchange",
                    cb.as_ref().unchecked_ref(),
                );
            }
        });
    }

    #[cfg(not(feature = "web"))]
    use_future(move || async move {
        loop {
            while !*crate::stores::nostr_client::CLIENT_INITIALIZED.peek() {
                crate::platform::timer::sleep_ms(100).await;
            }
            if let Ok(Some(url)) =
                crate::platform::storage::get::<Option<String>>("mostro_pending_deeplink")
            {
                let _ = crate::platform::storage::delete("mostro_pending_deeplink");
                process_mostro_url(&url).await;
            }
            crate::stores::mostro::deeplink::wait_for_native_deeplink_signal().await;
        }
    });

    // Phase 11.3: navigate when a pending deep link is set.
    use_effect(move || {
        if let Some(naddr) = crate::stores::mostro::deeplink::take_pending_deep_link() {
            if let Some(router) =
                dioxus::router::try_router().or_else(dioxus::router::root_router)
            {
                let _ = router.replace(crate::route_paths::mostro_order_detail(&(naddr)));
            } else {
                log::warn!("MostroDeepLinkHandler: router unavailable for deep-link navigation");
            }
        }
    });

    let on_close_prompt = use_callback(move |()| {
        if !*switching.read() {
            switch_error.set(None);
            switch_anyway.set(false);
            crate::stores::mostro::deeplink::clear_pending_daemon_switch_prompt();
        }
    });

    let prompt = crate::stores::mostro::deeplink::PENDING_DAEMON_SWITCH_PROMPT.read().clone();
    use_mostro_back_dismiss(prompt.is_some(), on_close_prompt);
    let Some(prompt) = prompt else {
        return rsx! {};
    };

    let now = crate::platform::timestamp::now_secs() as i64;
    let active_count = crate::stores::mostro::trade_store::active_trades_for_daemon().len();
    let unclaimed_bonds = crate::stores::mostro::trade_store::all_trades_for_daemon()
        .into_iter()
        .filter(|t| t.has_unpaid_bond_claim(now))
        .count();
    let has_blockers = active_count > 0 || unclaimed_bonds > 0;
    let can_switch = !*switching.read() && (!has_blockers || *switch_anyway.read());

    let prompt_for_confirm = prompt.clone();
    let prompt_for_view_only = prompt.clone();

    rsx! {
        Modal {
            open,
            on_close: Some(on_close_prompt),
            class: "relative w-full max-w-md p-6 space-y-4".to_string(),
            DialogTitle { class: "text-lg font-bold",
                "Switch Mostro Escrow Daemon?"
            }
            DialogDescription { class: "text-sm text-muted-foreground",
                "This deep link references an order on a different Mostro escrow daemon. Switching changes your active daemon and syncs the choice across your devices."
            }
            div { class: "rounded-lg border border-border bg-muted/40 p-3 space-y-2 text-xs",
                if let Some(ref cur) = prompt.current_pubkey {
                    div {
                        span { class: "text-muted-foreground", "Current daemon: " }
                        code { class: "font-mono", "{truncate_pubkey(cur)}" }
                    }
                }
                div {
                    span { class: "text-muted-foreground", "New daemon: " }
                    code { class: "font-mono break-all text-foreground", "{prompt.target_pubkey}" }
                }
                div {
                    span { class: "text-muted-foreground", "Relays:" }
                    ul { class: "mt-1 space-y-0.5 font-mono text-foreground break-all",
                        for relay in prompt.target_relays.iter() {
                            li { key: "{relay}", "{relay}" }
                        }
                    }
                }
            }
            if has_blockers {
                div { class: "rounded-lg border border-amber-500/35 bg-amber-500/10 p-3 text-xs text-amber-800 dark:text-amber-300 space-y-2",
                    p {
                        "You currently have {active_count} active trade(s) and {unclaimed_bonds} unclaimed bond payout(s) on your current daemon. Multi-daemon background monitoring keeps them alive and routed to their original daemon while you switch."
                    }
                    label { class: "flex items-center gap-2 pt-1 text-foreground font-medium cursor-pointer",
                        input {
                            r#type: "checkbox",
                            class: "rounded border-border accent-primary h-4 w-4 cursor-pointer",
                            checked: *switch_anyway.read(),
                            onchange: move |e| switch_anyway.set(e.checked()),
                        }
                        span { "Switch anyway (keep monitoring existing trades in background)" }
                    }
                }
            }
            if let Some(err) = switch_error.read().as_ref() {
                div { class: "rounded-lg border border-destructive/50 bg-destructive/10 p-3 text-xs text-destructive",
                    "{err}"
                }
            }
            div { class: "flex flex-col gap-2 pt-2",
                button {
                    r#type: "button",
                    class: "w-full rounded-lg bg-primary px-4 py-2 text-sm font-medium text-primary-foreground hover:bg-primary/90 transition disabled:opacity-50 cursor-pointer",
                    disabled: !can_switch,
                    onclick: move |_| {
                        let p = prompt_for_confirm.clone();
                        let force = has_blockers;
                        switching.set(true);
                        switch_error.set(None);
                        spawn(async move {
                            let cfg = match crate::stores::mostro::node_config::MostroNodeConfig::new(
                                p.target_pubkey.clone(),
                                p.target_relays.clone(),
                                Some("confirmed (deep link)".to_string()),
                            ) {
                                Ok(c) => c,
                                Err(e) => {
                                    switch_error.set(Some(e));
                                    switching.set(false);
                                    return;
                                }
                            };
                            match crate::stores::mostro::discovery::switch_active_daemon(
                                cfg, None, force,
                            )
                            .await
                            {
                                Ok(()) => {
                                    switch_anyway.set(false);
                                    crate::stores::mostro::deeplink::clear_pending_daemon_switch_prompt();
                                    crate::stores::mostro::deeplink::set_pending_deep_link(p.naddr);
                                }
                                Err(e) => {
                                    switch_error.set(Some(format!("Failed to switch daemon: {e}")));
                                }
                            }
                            switching.set(false);
                        });
                    },
                    if *switching.read() {
                        "Switching Daemon..."
                    } else if has_blockers {
                        "Switch Anyway & Open Order"
                    } else {
                        "Switch Daemon & Open Order"
                    }
                }
                button {
                    r#type: "button",
                    class: "w-full rounded-lg border border-border px-4 py-2 text-sm font-medium hover:bg-accent transition disabled:opacity-50 cursor-pointer",
                    disabled: *switching.read(),
                    onclick: move |_| {
                        let naddr = prompt_for_view_only.naddr.clone();
                        switch_error.set(None);
                        crate::stores::mostro::deeplink::clear_pending_daemon_switch_prompt();
                        crate::stores::mostro::deeplink::set_pending_deep_link(naddr);
                    },
                    "View Order Without Switching"
                }
                button {
                    r#type: "button",
                    class: "w-full py-1.5 text-xs text-muted-foreground hover:text-foreground transition cursor-pointer",
                    disabled: *switching.read(),
                    onclick: move |_| {
                        switch_error.set(None);
                        crate::stores::mostro::deeplink::clear_pending_daemon_switch_prompt();
                    },
                    "Cancel"
                }
            }
        }
    }
}

#[cfg(feature = "web")]
fn extract_hash_deep_link() -> Option<String> {
    let window = web_sys::window()?;
    let hash = window.location().hash().unwrap_or_default();
    let hash = hash.strip_prefix('#').unwrap_or(&hash);
    if hash.starts_with("mostro:") {
        // Clear the hash by passing `pathname + search` (passing `None` to
        // `replace_state_with_url` leaves `window.location.hash` intact!).
        let clean_url = format!(
            "{}{}",
            window.location().pathname().unwrap_or_else(|_| "/".to_string()),
            window.location().search().unwrap_or_default(),
        );
        if let Ok(h) = window.history() {
            let _ = h.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(&clean_url));
        }
        return Some(hash.to_string());
    }
    None
}

async fn process_mostro_url(url: &str) {
    let link = match mostro_deeplink::parse_mostro_url(url) {
        Some(l) => l,
        None => {
            log::debug!("Unparseable mostro deep link: {url}");
            return;
        }
    };

    log::info!(
        "Mostro deep link: order {} on daemon {}",
        link.order_id,
        link.mostro_pubkey.to_hex()
    );

    // Handle the link (may switch daemon + set pending deep link).
    if let Err(e) = mostro_deeplink::handle_mostro_deep_link(&link).await {
        log::warn!("Deep link handling failed: {e}");
        crate::stores::mostro::enqueue_background_toast(
            "Deep link failed".to_string(),
            e,
        );
    }
}
