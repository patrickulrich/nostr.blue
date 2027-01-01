//! `/sites/open/:address` — Sandboxed In-App NIP-5A / NIP-5D Browser Host.
//!
//! Renders verified Blossom-backed static sites and interactive napplets inside
//! an isolated sandboxed iframe (`nsite://s-<hash>/` on Desktop,
//! `https://nsite.localhost/s-<hash>/` on Android, `/__nsite__/s-<hash>/` SW or
//! `srcdoc` fallback on Web) wired to the 3-stage `NsiteBroker` via a static
//! zero-interpolation `document::eval` MessageChannel bridge.

use dioxus::prelude::*;
use futures::channel::oneshot;
use futures::future::{select, Either};
use futures::pin_mut;
use nostr::nips::nip19::ToBech32;
use nostr_sdk::prelude::PublicKey;
use nostrblue_protocol::nsite::{parse_address_param, NsiteManifest};

use crate::components::icons::{
    AlertTriangleIcon, ArrowLeftIcon, CheckCircleIcon, DownloadIcon, ExternalLinkIcon, PinIcon,
    RefreshIcon, ShieldIcon, SpinnerIcon,
};
use crate::components::nsite_card::NsiteIconOrb;
use crate::components::PopoverBackdrop;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::services::nsite::broker::{
    cancel_site_consents, handle_rpc_request, BridgeInboundMessage,
};
use crate::services::nsite::{
    generate_bridge_nonce, iframe_url_for_site, NSITE_HOST_BRIDGE_JS,
};
use crate::stores::nsite::{
    fetch_manifest, get_site_cache_status, is_site_pinned, prefetch_site_for_offline,
    prefetch_site_icon, register_active_site_manifest, revoke_site_permissions, SiteCacheStatus,
    NSITE_PREFS,
};
use crate::stores::sidebar_store::{pin_nsite_to_fast_pass, unpin_nsite_from_fast_pass};

#[derive(Clone, Debug, PartialEq, Eq)]
enum HostFrameSource {
    Url(String),
    #[cfg_attr(not(feature = "web"), allow(dead_code))]
    SrcDoc(String),
}

fn format_mb(bytes: u64) -> String {
    if bytes < 1024 * 1024 {
        format!("{:.0} KB", (bytes as f64 / 1024.0).max(1.0))
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

#[component]
pub fn SiteBrowser(address: String) -> Element {
    let navigator = navigator();
    let mut manifest_sig = use_signal(|| None::<NsiteManifest>);
    let mut frame_src = use_signal(|| None::<HostFrameSource>);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut bridge_connected = use_signal(|| false);
    let reload_trigger = use_stale_guard();
    let mut show_perms_popover = use_signal(|| false);
    let mut pinning = use_signal(|| false);
    let mut bridge_close_tx = use_signal(|| None::<oneshot::Sender<()>>);
    let guard = use_stale_guard();

    // Ensure JS bridge cleans up its window listener, MessagePort, and any
    // pending consent prompt on unmount.
    use_drop(move || {
        guard.bump();
        if let Ok(m) = manifest_sig.try_peek()
            && let Some(manifest) = m.as_ref()
        {
            cancel_site_consents(&manifest.site_key());
        }
        if let Ok(mut w) = bridge_close_tx.try_write()
            && let Some(tx) = w.take()
        {
            let _ = tx.send(());
        }
    });

    // Resolve manifest, prepare host URL / Web SW cache (or srcdoc fallback),
    // and bind the zero-interpolation `document::eval` RPC bridge.
    let reload_stamp = reload_trigger.track();
    use_effect(use_reactive(
        (&address, &reload_stamp),
        move |(addr, tick)| {
            let stamp = guard.bump();
            loading.set(true);
            error.set(None);
            frame_src.set(None);
            bridge_connected.set(false);
            if let Some(manifest) = manifest_sig.peek().as_ref() {
                cancel_site_consents(&manifest.site_key());
            }
            if let Some(prev_tx) = bridge_close_tx.write().take() {
                let _ = prev_tx.send(());
            }

            spawn(async move {
                let target = match parse_address_param(&addr) {
                    Ok(t) => t,
                    Err(e) => {
                        if !guard.is_stale(stamp) {
                            error.set(Some(e));
                            loading.set(false);
                        }
                        return;
                    }
                };

                let manifest = match fetch_manifest(&target).await {
                    Ok(m) => m,
                    Err(e) => {
                        if !guard.is_stale(stamp) {
                            error.set(Some(e));
                            loading.set(false);
                        }
                        return;
                    }
                };
                if guard.is_stale(stamp) {
                    return;
                }

                register_active_site_manifest(manifest.clone());
                manifest_sig.set(Some(manifest.clone()));

                // Background icon hydration for app-bar orb.
                let m_icon = manifest.clone();
                spawn(async move {
                    let _ = prefetch_site_icon(&m_icon).await;
                });

                let nonce = generate_bridge_nonce();
                let site_key = manifest.site_key();
                let site_title = manifest.display_title();
                let iframe_id = format!("nb-nsite-frame-{site_key}-{tick}");
                crate::stores::nsite::manifests::set_active_site_bridge_nonce(&site_key, &nonce);

                // Prepare iframe source per platform.
                let prepared_source = prepare_frame_source(&manifest, &target.path, &nonce).await;
                if guard.is_stale(stamp) {
                    return;
                }

                match prepared_source {
                    Ok(src) => {
                        // Start the static zero-interpolation RPC bridge and wait for its
                        // `bridge_ready` confirmation (bounded by a short fallback timeout)
                        // BEFORE mounting the iframe so the handshake listener is armed on
                        // frame 0 even on instant cached/srcdoc loads.
                        let (tx, rx) = oneshot::channel::<()>();
                        let (ready_tx, ready_rx) = oneshot::channel::<()>();
                        bridge_close_tx.set(Some(tx));
                        spawn_host_bridge(
                            nonce,
                            iframe_id,
                            site_key,
                            site_title,
                            rx,
                            ready_tx,
                            bridge_connected,
                        );
                        {
                            let timeout = crate::platform::timer::sleep_ms(500);
                            pin_mut!(ready_rx, timeout);
                            let _ = select(ready_rx, timeout).await;
                        }
                        if guard.is_stale(stamp) {
                            return;
                        }
                        frame_src.set(Some(src));
                        loading.set(false);
                    }
                    Err(e) => {
                        error.set(Some(e));
                        loading.set(false);
                    }
                }
            });
        },
    ));

    let manifest_opt = manifest_sig.read().clone();
    let title = manifest_opt
        .as_ref()
        .map(NsiteManifest::display_title)
        .unwrap_or_else(|| "Loading Site…".to_string());
    let is_napplet = manifest_opt.as_ref().is_some_and(NsiteManifest::is_napplet);
    let site_key = manifest_opt
        .as_ref()
        .map(NsiteManifest::site_key)
        .unwrap_or_default();
    let address_key = manifest_opt
        .as_ref()
        .map(NsiteManifest::address_key)
        .unwrap_or_default();
    let pinned = !address_key.is_empty() && is_site_pinned(&address_key);
    let cache_status = if site_key.is_empty() {
        SiteCacheStatus::NotCached
    } else {
        get_site_cache_status(&site_key)
    };
    let active_grant = if site_key.is_empty() {
        None
    } else {
        NSITE_PREFS
            .read()
            .permissions
            .iter()
            .find(|g| g.site_key == site_key)
            .cloned()
    };
    let grant_count = active_grant
        .as_ref()
        .map(|g| g.allowed_methods.len() + g.allowed_kinds.len())
        .unwrap_or(0);

    let external_gateway_url = manifest_opt.as_ref().and_then(|m| {
        PublicKey::from_hex(&m.pubkey)
            .ok()
            .and_then(|pk| pk.to_bech32().ok())
            .map(|npub| format!("https://{npub}.nsite.lol"))
    });

    // Strict iframe sandbox:
    // - On Web & Android: NO `allow-same-origin` (strict opaque origin isolation).
    // - On Desktop: each site already has a dedicated custom protocol origin `nsite://s-<hash>/`.
    #[cfg(feature = "desktop")]
    let sandbox_attr = "allow-scripts allow-forms allow-pointer-lock allow-same-origin";
    #[cfg(not(feature = "desktop"))]
    let sandbox_attr = "allow-scripts allow-forms allow-pointer-lock";

    rsx! {
        div { class: "flex flex-col h-dynamic-screen w-full bg-background overflow-hidden",
            // Slim 52px frosted app-bar
            header { class: "shrink-0 bg-background/95 backdrop-blur-md border-b border-border pt-safe-top z-30",
                div { class: "h-[52px] px-2.5 sm:px-4 flex items-center justify-between gap-2",
                    // Left: Back + Icon + Title
                    div { class: "flex items-center gap-2 min-w-0 flex-1",
                        button {
                            r#type: "button",
                            aria_label: "Back",
                            title: "Back",
                            class: "p-2 rounded-xl text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer shrink-0",
                            onclick: move |_| {
                                if navigator.can_go_back() {
                                    navigator.go_back();
                                } else {
                                    navigator.push(Route::SitesHome {});
                                }
                            },
                            ArrowLeftIcon { class: "w-4 h-4".to_string() }
                        }
                        if !site_key.is_empty() {
                            NsiteIconOrb {
                                site_key: site_key.clone(),
                                title: title.clone(),
                                is_napplet,
                                offline_cached: matches!(cache_status, SiteCacheStatus::Cached { .. }),
                                size_class: "w-8 h-8".to_string(),
                            }
                        }
                        div { class: "min-w-0",
                            div { class: "flex items-center gap-1.5",
                                h1 { class: "text-sm font-bold text-foreground truncate", "{title}" }
                                if manifest_opt.is_some() {
                                    span {
                                        class: if is_napplet {
                                            "hidden sm:inline-block text-[10px] font-semibold px-1.5 py-0.5 rounded-full bg-violet-500/15 text-violet-600 dark:text-violet-400 shrink-0"
                                        } else {
                                            "hidden sm:inline-block text-[10px] font-semibold px-1.5 py-0.5 rounded-full bg-cyan-500/15 text-cyan-600 dark:text-cyan-400 shrink-0"
                                        },
                                        if is_napplet { "Napplet" } else { "Site" }
                                    }
                                }
                            }
                            if *bridge_connected.read() {
                                div { class: "text-[10px] text-emerald-600 dark:text-emerald-400 font-medium leading-none mt-0.5",
                                    "Sandboxed bridge active"
                                }
                            }
                        }
                    }

                    // Right: Offline cache, Pin, Permissions, Reload, External Gateway
                    div { class: "flex items-center gap-1 shrink-0 relative",
                        if let Some(ref m) = manifest_opt {
                            // Offline cache button
                            {
                                let m_cache = m.clone();
                                rsx! {
                                    button {
                                        r#type: "button",
                                        title: "Cache site offline",
                                        disabled: matches!(cache_status, SiteCacheStatus::Caching { .. }),
                                        class: match &cache_status {
                                            SiteCacheStatus::Cached { .. } => "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-xl bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 text-xs font-medium cursor-pointer",
                                            _ => "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-xl border border-border bg-card hover:bg-accent text-xs font-medium text-foreground cursor-pointer",
                                        },
                                        onclick: move |_| {
                                            let mc = m_cache.clone();
                                            spawn(async move {
                                                let _ = prefetch_site_for_offline(&mc).await;
                                            });
                                        },
                                        match &cache_status {
                                            SiteCacheStatus::Caching { done, total } => rsx! {
                                                SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                                                span { class: "hidden sm:inline", "{done}/{total}" }
                                            },
                                            SiteCacheStatus::Cached { bytes, .. } => rsx! {
                                                CheckCircleIcon { class: "w-3.5 h-3.5".to_string() }
                                                span { class: "hidden sm:inline", "{format_mb(*bytes)}" }
                                            },
                                            _ => rsx! {
                                                DownloadIcon { class: "w-3.5 h-3.5".to_string() }
                                                span { class: "hidden md:inline", "Cache" }
                                            },
                                        }
                                    }
                                }
                            }

                            // 1-tap Pin to Fast Pass
                            {
                                let m_pin = m.clone();
                                let ak_unpin = address_key.clone();
                                rsx! {
                                    button {
                                        r#type: "button",
                                        disabled: *pinning.read(),
                                        title: if pinned { "Unpin from Fast Pass" } else { "Pin to Fast Pass" },
                                        aria_label: if pinned { "Unpin from Fast Pass" } else { "Pin to Fast Pass" },
                                        class: if pinned {
                                            "p-2 rounded-xl bg-primary/15 text-primary hover:bg-primary/25 transition cursor-pointer"
                                        } else {
                                            "p-2 rounded-xl text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                                        },
                                        onclick: move |_| {
                                            let was_pinned = pinned;
                                            let mp = m_pin.clone();
                                            let ak = ak_unpin.clone();
                                            spawn(async move {
                                                pinning.set(true);
                                                if was_pinned {
                                                    unpin_nsite_from_fast_pass(&ak).await;
                                                } else {
                                                    pin_nsite_to_fast_pass(&mp).await;
                                                }
                                                pinning.set(false);
                                            });
                                        },
                                        PinIcon { class: "w-4 h-4".to_string(), filled: pinned }
                                    }
                                }
                            }

                            // Permissions shield popover trigger
                            button {
                                r#type: "button",
                                title: "App Permissions",
                                aria_label: "App Permissions",
                                class: "relative p-2 rounded-xl text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                onclick: move |_| {
                                    let next = !*show_perms_popover.peek();
                                    show_perms_popover.set(next);
                                },
                                ShieldIcon { class: "w-4 h-4".to_string() }
                                if grant_count > 0 {
                                    span { class: "absolute top-1 right-1 w-3.5 h-3.5 rounded-full bg-primary text-primary-foreground text-[9px] font-bold flex items-center justify-center",
                                        "{grant_count}"
                                    }
                                }
                            }
                        }

                        button {
                            r#type: "button",
                            title: "Reload site",
                            aria_label: "Reload site",
                            class: "p-2 rounded-xl text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                            onclick: move |_| {
                                reload_trigger.bump();
                            },
                            RefreshIcon { class: "w-4 h-4".to_string() }
                        }

                        if let Some(ref ext_url) = external_gateway_url {
                            a {
                                href: "{ext_url}",
                                target: "_blank",
                                rel: "noopener noreferrer",
                                title: "Open in external gateway",
                                aria_label: "Open in external gateway",
                                class: "p-2 rounded-xl text-muted-foreground hover:text-foreground hover:bg-accent transition",
                                ExternalLinkIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                    }
                }
            }

            // Permissions popover
            if *show_perms_popover.read() {
                if let Some(ref m) = manifest_opt {
                    {
                        let sk_revoke = site_key.clone();
                        rsx! {
                            PopoverBackdrop {
                                on_close: move |_| show_perms_popover.set(false),
                                z_class: "z-40".to_string(),
                                div {
                                    class: "fixed top-[calc(var(--safe-area-top)+58px)] right-3 w-80 max-w-[calc(100vw-1.5rem)] rounded-2xl border border-border bg-card shadow-2xl p-4 space-y-3",
                                    onclick: move |e: MouseEvent| e.stop_propagation(),
                                    div { class: "flex items-center justify-between",
                                        div { class: "flex items-center gap-1.5 text-xs font-bold text-foreground",
                                            ShieldIcon { class: "w-4 h-4 text-primary".to_string() }
                                            "Sandbox & Capabilities"
                                        }
                                        span { class: "text-[10px] font-mono text-muted-foreground", "{site_key}" }
                                    }
                                    p { class: "text-[11px] text-muted-foreground leading-relaxed",
                                        "Every file is SHA-256 verified against the author's Nostr manifest. Payments and sensitive account kinds always require per-action approval."
                                    }
                                    if !m.required_capabilities.is_empty() || !m.optional_capabilities.is_empty() {
                                        div { class: "space-y-1",
                                            div { class: "text-[11px] font-semibold text-foreground", "Declared by manifest" }
                                            div { class: "flex flex-wrap gap-1",
                                                for cap in m.required_capabilities.iter() {
                                                    span {
                                                        key: "pr-{cap.as_tag_value()}",
                                                        class: "text-[10px] px-2 py-0.5 rounded-full bg-amber-500/12 text-amber-700 dark:text-amber-300",
                                                        "Req: {cap.as_tag_value()}"
                                                    }
                                                }
                                                for cap in m.optional_capabilities.iter() {
                                                    span {
                                                        key: "po-{cap.as_tag_value()}",
                                                        class: "text-[10px] px-2 py-0.5 rounded-full bg-muted text-muted-foreground",
                                                        "Opt: {cap.as_tag_value()}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    if let Some(ref grant) = active_grant {
                                        div { class: "pt-2 border-t border-border space-y-2",
                                            div { class: "text-[11px] font-semibold text-foreground", "Remembered permissions" }
                                            div { class: "flex flex-wrap gap-1",
                                                for method in &grant.allowed_methods {
                                                    span {
                                                        key: "gm-{method}",
                                                        class: "text-[10px] px-2 py-0.5 rounded-full bg-primary/12 text-primary font-mono",
                                                        "{method}"
                                                    }
                                                }
                                                for kind in &grant.allowed_kinds {
                                                    span {
                                                        key: "gk-{kind}",
                                                        class: "text-[10px] px-2 py-0.5 rounded-full bg-primary/12 text-primary font-mono",
                                                        "signEvent:{kind}"
                                                    }
                                                }
                                            }
                                            button {
                                                r#type: "button",
                                                class: "w-full py-1.5 rounded-xl border border-destructive/40 bg-destructive/10 hover:bg-destructive/20 text-xs font-semibold text-destructive transition cursor-pointer",
                                                onclick: move |_| {
                                                    let key = sk_revoke.clone();
                                                    spawn(async move {
                                                        revoke_site_permissions(&key).await;
                                                    });
                                                },
                                                "Revoke Site Permissions"
                                            }
                                        }
                                    } else {
                                        div { class: "pt-2 border-t border-border text-[11px] text-muted-foreground",
                                            "No remembered permissions for this site."
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Main sandboxed viewport
            div { class: "flex-1 min-h-0 relative bg-background",
                if *loading.read() {
                    div { class: "absolute inset-0 flex flex-col items-center justify-center gap-3 p-6 text-center",
                        SpinnerIcon { class: "w-7 h-7 animate-spin text-primary".to_string() }
                        p { class: "text-sm font-medium text-foreground", "Resolving & verifying site bundle…" }
                        p { class: "text-xs text-muted-foreground font-mono break-all max-w-md", "{address}" }
                    }
                } else if let Some(ref err) = *error.read() {
                    div { class: "absolute inset-0 flex flex-col items-center justify-center gap-4 p-6 text-center max-w-md mx-auto",
                        div { class: "w-12 h-12 rounded-full bg-destructive/12 text-destructive flex items-center justify-center",
                            AlertTriangleIcon { class: "w-6 h-6".to_string() }
                        }
                        h2 { class: "text-base font-bold text-foreground", "Unable to open site" }
                        p { class: "text-xs text-muted-foreground", "{err}" }
                        div { class: "flex items-center gap-2",
                            button {
                                r#type: "button",
                                class: "px-4 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold cursor-pointer",
                                onclick: move |_| {
                                    reload_trigger.bump();
                                },
                                "Retry"
                            }
                            if let Some(ref ext_url) = external_gateway_url {
                                a {
                                    href: "{ext_url}",
                                    target: "_blank",
                                    rel: "noopener noreferrer",
                                    class: "px-4 py-2 rounded-xl border border-border bg-card text-xs font-semibold text-foreground",
                                    "Open External Gateway"
                                }
                            }
                        }
                    }
                } else if let Some(ref src) = *frame_src.read() {
                    {
                        let frame_dom_id = format!("nb-nsite-frame-{site_key}-{reload_stamp}");
                        match src {
                            HostFrameSource::Url(url) => rsx! {
                                for _ in std::iter::once(()) {
                                    iframe {
                                        key: "nsite-frame-{reload_stamp}-{url}",
                                        id: "{frame_dom_id}",
                                        src: "{url}",
                                        title: "{title}",
                                        "sandbox": "{sandbox_attr}",
                                        allow: "camera 'none'; microphone 'none'; display-capture 'none'; geolocation 'none'; fullscreen; clipboard-write",
                                        referrerpolicy: "no-referrer",
                                        class: "w-full h-full border-0 bg-white",
                                    }
                                }
                            },
                            HostFrameSource::SrcDoc(html) => rsx! {
                                for _ in std::iter::once(()) {
                                    iframe {
                                        key: "nsite-srcdoc-{reload_stamp}",
                                        id: "{frame_dom_id}",
                                        srcdoc: "{html}",
                                        title: "{title}",
                                        "sandbox": "allow-scripts allow-forms allow-pointer-lock",
                                        allow: "camera 'none'; microphone 'none'; display-capture 'none'; geolocation 'none'; fullscreen; clipboard-write",
                                        referrerpolicy: "no-referrer",
                                        class: "w-full h-full border-0 bg-white",
                                    }
                                }
                            },
                        }
                    }
                }
            }
        }
    }
}

async fn prepare_frame_source(
    manifest: &NsiteManifest,
    initial_path: &str,
    nonce: &str,
) -> Result<HostFrameSource, String> {
    let site_key = manifest.site_key();

    #[cfg(not(feature = "web"))]
    {
        let _ = nonce;
        // Native Desktop (`nsite://s-<hash>/...`) and Android (`https://nsite.localhost/s-<hash>/...`)
        // serve every asset directly through the registered asynchronous WRY custom protocol handler
        // (injecting the ephemeral bridge nonce via `<meta>` instead of query string).
        let url = iframe_url_for_site(&site_key, initial_path);
        Ok(HostFrameSource::Url(url))
    }

    #[cfg(feature = "web")]
    {
        use crate::services::nsite::web_bridge::{cache_site_file_in_sw, is_web_sw_available};
        use crate::services::nsite::{inject_shim_into_html, NSITE_SHIM_JS};
        use crate::stores::media::blossom_store;
        use crate::stores::nsite::blob_cache::{current_account_partition, fetch_and_verify_blob};
        use nostrblue_protocol::nsite::content_type_for_site_path;

        let (resolved_path, sha, _) = manifest
            .resolve_path(initial_path)?
            .ok_or_else(|| "Site manifest does not contain an index.html entry".to_string())?;
        let fallback_servers = blossom_store::get_servers();
        let partition = current_account_partition();
        let max_bytes = NSITE_PREFS.peek().max_cache_bytes();

        let entry_bytes = fetch_and_verify_blob(
            manifest,
            sha,
            resolved_path,
            &fallback_servers,
            &partition,
            max_bytes,
        )
        .await?;

        if is_web_sw_available().await {
            // Seed the guest shim & entry page into the SW cache immediately so
            // `/__nsite__/<site_key>/...` serves cleanly with zero network stall.
            let _ = cache_site_file_in_sw(
                &site_key,
                "/__nb_shim__.js",
                NSITE_SHIM_JS.as_bytes(),
                "application/javascript; charset=utf-8",
            )
            .await;
            let ct = content_type_for_site_path(resolved_path);
            let _ = cache_site_file_in_sw(&site_key, resolved_path, &entry_bytes, ct).await;
            if resolved_path == "/index.html" {
                let _ = cache_site_file_in_sw(&site_key, "/", &entry_bytes, ct).await;
            }
            // Prefetch sibling assets into SW CacheStorage before mounting the iframe
            // (bounded inside `prefetch_site_for_offline`).
            let _ = prefetch_site_for_offline(manifest).await;
            let url = iframe_url_for_site(&site_key, initial_path);
            Ok(HostFrameSource::Url(url))
        } else {
            // Fallback when Service Worker is unavailable (e.g. private browsing / dev HTTP):
            // render verified HTML via `srcdoc` with inline nonce-authenticated shim.
            let injected = inject_shim_into_html(&entry_bytes, "", Some(nonce), true);
            let html = String::from_utf8_lossy(&injected).into_owned();
            Ok(HostFrameSource::SrcDoc(html))
        }
    }
}

fn spawn_host_bridge(
    nonce: String,
    iframe_id: String,
    site_key: String,
    site_title: String,
    mut close_rx: oneshot::Receiver<()>,
    ready_tx: oneshot::Sender<()>,
    mut connected_sig: Signal<bool>,
) {
    let expected_origin = crate::services::nsite::expected_iframe_origin(&site_key);
    spawn(async move {
        let mut ready_tx = Some(ready_tx);
        let mut eval = document::eval(NSITE_HOST_BRIDGE_JS);
        if eval
            .send(serde_json::json!({
                "nonce": nonce,
                "iframeId": iframe_id,
                "expectedOrigin": expected_origin,
            }))
            .is_err()
        {
            return;
        }
        loop {
            let mut should_close = false;
            let next_msg = {
                let recv_fut = eval.recv::<BridgeInboundMessage>();
                pin_mut!(recv_fut);
                match select(recv_fut, &mut close_rx).await {
                    Either::Left((res, _)) => res.ok(),
                    Either::Right((_, _)) => {
                        should_close = true;
                        None
                    }
                }
            };
            if should_close {
                cancel_site_consents(&site_key);
                let _ = eval.send(serde_json::json!({ "kind": "close" }));
                break;
            }
            let Some(msg) = next_msg else {
                cancel_site_consents(&site_key);
                break;
            };
            if msg.kind == "bridge_ready" {
                if let Some(tx) = ready_tx.take() {
                    let _ = tx.send(());
                }
                continue;
            }
            if msg.kind == "connected" {
                if let Some(tx) = ready_tx.take() {
                    let _ = tx.send(());
                }
                connected_sig.set(true);
                continue;
            }
            if msg.kind == "rpc" {
                let rpc_fut = handle_rpc_request(&site_key, &site_title, msg);
                pin_mut!(rpc_fut);
                let resp = match select(rpc_fut, &mut close_rx).await {
                    Either::Left((resp, _)) => resp,
                    Either::Right((_, _)) => {
                        cancel_site_consents(&site_key);
                        let _ = eval.send(serde_json::json!({ "kind": "close" }));
                        break;
                    }
                };
                if eval.send(resp).is_err() {
                    break;
                }
            }
        }
    });
}
