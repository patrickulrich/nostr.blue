//! Inert preview cards & verified favicon orbs for NIP-5A sites and NIP-5D napplets.
//!
//! Security invariant: `NsiteCard` and `NsiteAddressCard` NEVER mount iframes or
//! execute guest scripts inline in feeds/notes/address views — launching always
//! requires an explicit user tap on **"Open in App"** (`Route::SiteBrowser`).

use dioxus::prelude::*;
use nostrblue_protocol::nsite::{parse_address_param, NsiteManifest};

use crate::components::icons::{
    CheckCircleIcon, FileTextIcon, GlobeIcon, PinIcon, PlayIcon, ShieldIcon, SparklesIcon,
    SpinnerIcon,
};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::stores::nsite::{
    fetch_manifest, get_site_cache_status, get_site_icon_data_url, is_site_pinned,
    prefetch_site_icon, SiteCacheStatus,
};
use crate::stores::profiles;
use crate::stores::sidebar_store::{pin_nsite_to_fast_pass, unpin_nsite_from_fast_pass};
use crate::utils::format::format_npub_short;

/// Reusable circular verified favicon orb for `NsiteCard`, Fast Pass, Desktop Sidebar,
/// Tablet Compact Rail, and `SiteBrowser` app-bar.
#[component]
pub fn NsiteIconOrb(
    site_key: String,
    title: String,
    #[props(default = false)] is_napplet: bool,
    #[props(default = false)] offline_cached: bool,
    #[props(default = "w-11 h-11".to_string())] size_class: String,
) -> Element {
    let icon_url = get_site_icon_data_url(&site_key);
    let cache_status = get_site_cache_status(&site_key);
    let is_cached = offline_cached || matches!(cache_status, SiteCacheStatus::Cached { .. });

    rsx! {
        span {
            class: "relative {size_class} rounded-full nb-orb-surface flex items-center justify-center overflow-visible shrink-0",
            if let Some(ref data_url) = icon_url {
                img {
                    src: "{data_url}",
                    alt: "{title}",
                    class: "w-full h-full rounded-full object-cover p-1.5",
                }
            } else if is_napplet {
                SparklesIcon { class: "w-5 h-5 text-violet-500".to_string() }
            } else {
                GlobeIcon { class: "w-5 h-5 text-cyan-500".to_string() }
            }
            if is_cached {
                span {
                    class: "absolute -bottom-0.5 -right-0.5 w-3 h-3 rounded-full bg-emerald-500 ring-2 ring-background",
                    title: "Cached for offline use",
                }
            }
        }
    }
}

/// Inert NIP-5A / NIP-5D card with verified favicon, capability summary,
/// 1-click **"Open in App"**, and 1-tap **"Pin to Fast Pass"**.
#[component]
pub fn NsiteCard(
    manifest: NsiteManifest,
    #[props(default = false)] compact: bool,
    #[props(default = false)] show_files_preview: bool,
) -> Element {
    let navigator = navigator();
    let site_key = manifest.site_key();
    let address_key = manifest.address_key();
    let route_address = manifest.target().to_route_address();
    let title = manifest.display_title();
    let is_napplet = manifest.is_napplet();
    let pinned = is_site_pinned(&address_key);
    let cache_status = get_site_cache_status(&site_key);
    let is_cached = matches!(cache_status, SiteCacheStatus::Cached { .. });
    let mut pinning = use_signal(|| false);

    // Lazy icon hydration (SHA-256 verified before caching).
    let manifest_for_icon = manifest.clone();
    use_effect(use_reactive(&site_key, move |sk| {
        if get_site_icon_data_url(&sk).is_none() && manifest_for_icon.icon_blob().is_some() {
            let m = manifest_for_icon.clone();
            spawn(async move {
                let _ = prefetch_site_icon(&m).await;
            });
        }
    }));

    // Hydrate author display label.
    let author_hex = manifest.pubkey.clone();
    let author_label = profiles::get_profile_tracked(&author_hex)
        .and_then(|p| profiles::display_name_or_name(&p))
        .unwrap_or_else(|| format_npub_short(&author_hex));
    use_effect(use_reactive(&author_hex, move |pk| {
        if profiles::get_cached_profile(&pk).is_none() {
            profiles::queue_profile_request(pk);
        }
    }));

    let route_for_open = route_address.clone();
    let manifest_for_pin = manifest.clone();
    let addr_for_unpin = address_key.clone();
    let file_count = manifest.paths.len();
    let cap_count = manifest.required_capabilities.len() + manifest.optional_capabilities.len();

    rsx! {
        article {
            class: if compact {
                "my-2 rounded-2xl border border-border bg-card p-3.5 hover:border-primary/40 transition space-y-3"
            } else {
                "rounded-2xl border border-border bg-card p-4 hover:border-primary/40 transition flex flex-col justify-between gap-3.5 shadow-xs"
            },
            onclick: move |e: MouseEvent| e.stop_propagation(),

            div { class: "space-y-2.5",
                // Top row: icon orb + title + kind badge + pin button
                div { class: "flex items-start gap-3",
                    NsiteIconOrb {
                        site_key: site_key.clone(),
                        title: title.clone(),
                        is_napplet,
                        offline_cached: is_cached,
                        size_class: "w-11 h-11".to_string(),
                    }
                    div { class: "min-w-0 flex-1",
                        div { class: "flex items-center gap-1.5 flex-wrap",
                            h3 { class: "text-sm font-semibold text-foreground truncate",
                                "{title}"
                            }
                            span {
                                class: if is_napplet {
                                    "text-[10px] font-semibold px-1.5 py-0.5 rounded-full bg-violet-500/15 text-violet-600 dark:text-violet-400"
                                } else {
                                    "text-[10px] font-semibold px-1.5 py-0.5 rounded-full bg-cyan-500/15 text-cyan-600 dark:text-cyan-400"
                                },
                                if is_napplet { "NIP-5D Napplet" } else { "NIP-5A Site" }
                            }
                            if manifest.is_versioned() {
                                span { class: "text-[10px] font-medium px-1.5 py-0.5 rounded-full bg-muted text-muted-foreground",
                                    "Immutable"
                                }
                            }
                        }
                        div { class: "flex items-center gap-2 text-xs text-muted-foreground mt-0.5 flex-wrap",
                            span { class: "truncate max-w-[180px]", "by {author_label}" }
                            span { "·" }
                            span { "{file_count} files" }
                            if is_cached {
                                span { class: "inline-flex items-center gap-1 text-emerald-600 dark:text-emerald-400 font-medium",
                                    CheckCircleIcon { class: "w-3 h-3".to_string() }
                                    "Offline ready"
                                }
                            }
                        }
                    }
                    button {
                        r#type: "button",
                        disabled: *pinning.read(),
                        title: if pinned { "Unpin from Fast Pass" } else { "Pin to Fast Pass" },
                        aria_label: if pinned { "Unpin from Fast Pass" } else { "Pin to Fast Pass" },
                        class: if pinned {
                            "p-2 rounded-xl bg-primary/15 text-primary hover:bg-primary/25 transition cursor-pointer shrink-0"
                        } else {
                            "p-2 rounded-xl border border-border bg-background hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer shrink-0"
                        },
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            let was_pinned = pinned;
                            let m = manifest_for_pin.clone();
                            let ak = addr_for_unpin.clone();
                            spawn(async move {
                                pinning.set(true);
                                if was_pinned {
                                    unpin_nsite_from_fast_pass(&ak).await;
                                } else {
                                    pin_nsite_to_fast_pass(&m).await;
                                }
                                pinning.set(false);
                            });
                        },
                        PinIcon { class: "w-4 h-4".to_string(), filled: pinned }
                    }
                }

                // Description
                if let Some(ref desc) = manifest.description {
                    p { class: "text-xs text-muted-foreground line-clamp-2 leading-relaxed",
                        "{desc}"
                    }
                }

                // Capability chips (NIP-5D R / O)
                if cap_count > 0 {
                    div { class: "flex flex-wrap items-center gap-1.5",
                        for cap in manifest.required_capabilities.iter().take(4) {
                            span {
                                key: "req-{cap.as_tag_value()}",
                                class: "inline-flex items-center gap-1 text-[11px] px-2 py-0.5 rounded-full bg-amber-500/12 text-amber-700 dark:text-amber-300 border border-amber-500/25",
                                ShieldIcon { class: "w-3 h-3".to_string() }
                                "{cap.as_tag_value()}"
                            }
                        }
                        for cap in manifest.optional_capabilities.iter().take(3) {
                            span {
                                key: "opt-{cap.as_tag_value()}",
                                class: "inline-flex items-center gap-1 text-[11px] px-2 py-0.5 rounded-full bg-muted text-muted-foreground",
                                "{cap.as_tag_value()}"
                            }
                        }
                    }
                }

                // Optional manifest files preview (used on AddressViewer)
                if show_files_preview && !manifest.paths.is_empty() {
                    div { class: "rounded-xl border border-border bg-muted/30 p-3 space-y-1.5",
                        div { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground flex items-center gap-1.5",
                            FileTextIcon { class: "w-3.5 h-3.5".to_string() }
                            span { "Manifest Files ({file_count})" }
                        }
                        div { class: "max-h-48 overflow-y-auto scrollbar-minimal divide-y divide-border/50",
                            for (path, sha) in manifest.paths.iter().take(40) {
                                div {
                                    key: "mf-{path}",
                                    class: "py-1 flex items-center justify-between gap-2 text-xs font-mono",
                                    span { class: "text-foreground truncate", "{path}" }
                                    span { class: "text-[10px] text-muted-foreground shrink-0",
                                        "{&sha[..8.min(sha.len())]}…"
                                    }
                                }
                            }
                            if file_count > 40 {
                                div { class: "pt-1.5 text-[11px] text-muted-foreground",
                                    "+ {file_count - 40} more files"
                                }
                            }
                        }
                    }
                }
            }

            // Action bar
            div { class: "flex items-center justify-between gap-2 pt-2 border-t border-border/60",
                div { class: "flex flex-wrap gap-1 min-w-0",
                    for tag in manifest.tags.iter().take(3) {
                        span {
                            key: "t-{tag}",
                            class: "text-[11px] px-2 py-0.5 rounded-md bg-muted text-muted-foreground",
                            "#{tag}"
                        }
                    }
                }
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-xl bg-primary hover:bg-primary/90 text-primary-foreground text-xs font-semibold transition cursor-pointer shrink-0",
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        navigator.push(Route::SiteBrowser {
                            address: route_for_open.clone(),
                        });
                    },
                    PlayIcon { class: "w-3.5 h-3.5".to_string() }
                    span { "Open in App" }
                }
            }
        }
    }
}

/// Lazy-loading inert preview card for `AddressViewer` (kinds `15128`/`35128`/`5128`/
/// `15129`/`35129`/`5129`) — resolves the manifest and displays an inert preview with
/// manifest file list and explicit **"Open in App"** button.
#[component]
pub fn NsiteAddressCard(
    address: String,
    #[props(default = false)] compact: bool,
    #[props(default = true)] show_files_preview: bool,
) -> Element {
    let mut manifest_sig = use_signal(|| None::<NsiteManifest>);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let guard = use_stale_guard();

    use_effect(use_reactive(&address, move |addr| {
        let stamp = guard.bump();
        loading.set(true);
        error.set(None);
        spawn(async move {
            match parse_address_param(&addr) {
                Ok(target) => match fetch_manifest(&target).await {
                    Ok(m) if !guard.is_stale(stamp) => {
                        manifest_sig.set(Some(m));
                        loading.set(false);
                    }
                    Err(e) if !guard.is_stale(stamp) => {
                        error.set(Some(e));
                        loading.set(false);
                    }
                    _ => {}
                },
                Err(e) if !guard.is_stale(stamp) => {
                    error.set(Some(e));
                    loading.set(false);
                }
                _ => {}
            }
        });
    }));

    if *loading.read() {
        return rsx! {
            div { class: "my-2 rounded-2xl border border-border bg-card p-5 flex items-center gap-3 text-sm text-muted-foreground",
                SpinnerIcon { class: "w-4 h-4 animate-spin text-primary".to_string() }
                span { "Loading site manifest…" }
            }
        };
    }

    if let Some(ref m) = *manifest_sig.read() {
        return rsx! {
            NsiteCard {
                manifest: m.clone(),
                compact,
                show_files_preview,
            }
        };
    }

    let err_msg = error
        .read()
        .clone()
        .unwrap_or_else(|| "Site manifest unavailable".to_string());
    rsx! {
        div { class: "my-2 rounded-2xl border border-border bg-card p-4 space-y-2",
            div { class: "flex items-center gap-2 text-sm font-semibold text-foreground",
                GlobeIcon { class: "w-4 h-4 text-cyan-500".to_string() }
                span { "Decentralized Site / Napplet" }
            }
            p { class: "text-xs text-muted-foreground", "{err_msg}" }
            Link {
                to: Route::SiteBrowser { address },
                class: "inline-flex items-center gap-1.5 text-xs font-semibold text-primary hover:underline",
                "Try opening in App Browser →"
            }
        }
    }
}
