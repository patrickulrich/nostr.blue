//! Protocol handler route (`/open?:uri`) for `web+nostr:` PWA protocol_handlers
//! and invalid/blocked `nostr:` deep links.
//!
//! Lives in `main.wasm` (~1 KB) for instant frame-0 redirection without pulling
//! any deferred vertical chunk.

use crate::components::icons::{AlertTriangleIcon, ArrowLeftIcon, SpinnerIcon};
use crate::components::viewers::ViewerHeader;
use crate::routes::Route;
use dioxus::prelude::*;
use nostrblue_protocol::deep_links::{parse_nostr_uri, DeepLinkError, NostrDeepLink};

#[component]
pub fn ProtocolOpen(uri: Option<String>) -> Element {
    let nav = use_navigator();
    let uri = nostrblue_core::stores::ui::resolve_router_query_param(&["/open"], "uri", uri);
    let parsed = uri.as_deref().map(parse_nostr_uri);

    // On FOSS builds, forward `nostr:noffer1…` / `nostr:ndebit1…` / bare CLINK
    // pointers straight into the unified `/wallet?uri=…` handler.
    #[cfg(any(
        feature = "cashu",
        feature = "scruple",
        feature = "bch",
        feature = "spark"
    ))]
    let clink_redirect: Option<String> = uri.as_deref().and_then(|raw| {
        let stripped = nostrblue_protocol::deep_links::without_any_nostr_scheme(raw);
        nostrblue_protocol::clink::ClinkPointerParser::parse(stripped).map(|_| {
            nostrblue_core::route_paths::wallet_hub(None, None, None, Some(stripped)).0
        })
    });
    #[cfg(not(any(
        feature = "cashu",
        feature = "scruple",
        feature = "bch",
        feature = "spark"
    )))]
    let clink_redirect: Option<String> = None;

    let redirect_target: Option<String> = clink_redirect.or_else(|| match &parsed {
        Some(Ok(deep)) => deep.to_internal_path(),
        _ => None,
    });

    let target_for_effect = redirect_target.clone();
    use_effect(use_reactive(&target_for_effect, move |target| {
        if let Some(path) = target {
            let (clean_path, invite_opt) =
                nostrblue_protocol::deep_links::split_address_invite_from_path(&path);
            if let Some((addr, code)) = invite_opt {
                nostrblue_core::stores::ui::set_pending_group_invite(&addr, code);
            }
            nav.replace(NavigationTarget::<String>::Internal(clean_path));
        }
    }));

    if redirect_target.is_some() {
        return rsx! {
            div { class: "min-h-screen flex flex-col bg-background",
                ViewerHeader {
                    back_to: Some(Route::Home { list: String::new() }),
                    title: "Opening Link".to_string(),
                }
                div { class: "flex-1 flex items-center justify-center p-4",
                    div { class: "text-center space-y-3",
                        div { class: "w-12 h-12 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-primary",
                            SpinnerIcon { class: "w-6 h-6 animate-spin".to_string() }
                        }
                        p { class: "text-sm font-medium text-foreground", "Opening Nostr link…" }
                    }
                }
            }
        };
    }

    let (heading, message, show_raw_uri) = match parsed {
        Some(Ok(NostrDeepLink::UnsupportedRelay(_))) => (
            "Unsupported Relay Link",
            "Relay-only URIs (nrelay) are not yet supported as direct links.".to_string(),
            false,
        ),
        Some(Err(DeepLinkError::PrivateKeyRejected)) => (
            "Private Key Blocked",
            DeepLinkError::PrivateKeyRejected.to_string(),
            false,
        ),
        Some(Err(err)) => ("Invalid Nostr Link", err.to_string(), true),
        None => (
            "Missing Nostr Link",
            "No Nostr URI was provided to open.".to_string(),
            false,
        ),
        Some(Ok(NostrDeepLink::Address { .. })) => unreachable!(),
    };

    rsx! {
        div { class: "min-h-screen flex flex-col bg-background",
            ViewerHeader {
                back_to: Some(Route::Home { list: String::new() }),
                title: "Open Nostr Link".to_string(),
            }
            div { class: "flex-1 flex items-center justify-center p-4",
                div { class: "text-center max-w-md space-y-4",
                    div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-destructive",
                        AlertTriangleIcon { class: "w-7 h-7".to_string() }
                    }
                    h2 { class: "text-2xl font-bold text-foreground", "{heading}" }
                    p { class: "text-muted-foreground text-sm", "{message}" }
                    if show_raw_uri && let Some(ref raw) = uri {
                        div { class: "p-3 bg-muted rounded-xl",
                            p { class: "text-xs font-mono break-all text-foreground", "{raw}" }
                        }
                    }
                    div { class: "pt-2",
                        Link {
                            to: Route::Home { list: String::new() },
                            class: "inline-flex items-center gap-2 px-5 py-2.5 border border-border hover:bg-accent rounded-full text-sm font-medium text-foreground transition",
                            ArrowLeftIcon { class: "w-4 h-4".to_string() }
                            span { "Go Home" }
                        }
                    }
                }
            }
        }
    }
}
