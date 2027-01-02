use crate::components::icons::{GitHubIcon, MastodonIcon, TelegramIcon, TwitterIcon};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::stores::nostr_client;
use crate::utils::nips::nip39::{self, ExternalIdentityInfo};
use dioxus::prelude::*;

#[component]
pub fn ExternalIdentitiesSection(pubkey: String) -> Element {
    let mut identities = use_signal(Vec::<ExternalIdentityInfo>::new);
    let guard = use_stale_guard();

    let canonical_hex = crate::utils::nips::nip19::parse_pubkey(&pubkey)
        .map(|pk| pk.to_hex())
        .unwrap_or_else(|| pubkey.clone());

    use_effect(use_reactive(
        (&canonical_hex, &*nostr_client::CLIENT_INITIALIZED.read()),
        move |(pk, client_initialized)| {
            let stamp = guard.bump();
            identities.set(Vec::new());
            if !client_initialized {
                return;
            }
            spawn(async move {
                match nip39::fetch_external_identities(&pk).await {
                    Ok(found) => {
                        if !guard.is_stale(stamp) {
                            identities.set(found);
                        }
                    }
                    Err(e) => {
                        crate::utils::log_fetch_error("external identities", e);
                    }
                }
            });
        },
    ));

    let identity_list = identities.read();
    if identity_list.is_empty() {
        return rsx! {};
    }

    rsx! {
        div { class: "pb-2.5 px-4",
            div { class: "flex flex-wrap gap-2",
                for identity in identity_list.iter() {
                    IdentityBadge {
                        key: "{identity.platform}:{identity.ident}",
                        identity: identity.clone(),
                    }
                }
            }
        }
    }
}

fn platform_icon(platform: &str) -> Element {
    match platform {
        "github" => rsx! { GitHubIcon { class: "w-3.5 h-3.5".to_string() } },
        "twitter" => rsx! { TwitterIcon { class: "w-3.5 h-3.5".to_string() } },
        "mastodon" => rsx! { MastodonIcon { class: "w-3.5 h-3.5".to_string() } },
        "telegram" => rsx! { TelegramIcon { class: "w-3.5 h-3.5".to_string() } },
        _ => rsx! {
            span { class: "w-3.5 h-3.5 inline-flex items-center justify-center text-xs font-bold", "?" }
        },
    }
}

#[component]
fn IdentityBadge(identity: ExternalIdentityInfo) -> Element {
    let display = identity.display_name();
    let platform = identity.platform.clone();
    let platform_label = match platform.as_str() {
        "github" => "GitHub",
        "twitter" => "X (Twitter)",
        "mastodon" => "Mastodon",
        "telegram" => "Telegram",
        _ => "External",
    };
    let Some(proof_url) = crate::utils::validation::safe_external_href(&identity.proof_url())
    else {
        return rsx! {
            span {
                class: "inline-flex items-center gap-1.5 px-2.5 py-1 text-xs rounded-full bg-muted/70 text-muted-foreground border border-border/60",
                title: "Linked on {platform_label}",
                {platform_icon(&platform)}
                span { "{display}" }
            }
        };
    };

    rsx! {
        a {
            href: "{proof_url}",
            target: "_blank",
            rel: "noopener noreferrer",
            class: "inline-flex items-center gap-1.5 px-2.5 py-1 text-xs rounded-full bg-muted/70 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/60 transition-colors",
            title: "Linked on {platform_label}",
            onclick: move |e: MouseEvent| e.stop_propagation(),
            {platform_icon(&platform)}
            span { "{display}" }
        }
    }
}
