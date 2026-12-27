//! MerchantCard component — displays merchant trust summary & link to Storefront.

use crate::components::icons::{ChevronRightAltIcon, StarFilledIcon};
use crate::components::{Nip05Badge, WotAuthorCue};
use crate::routes::Route;
use crate::stores::profiles;
use crate::utils::format::format_npub_short;
use dioxus::prelude::*;
use nostr::prelude::ToBech32;

#[derive(Props, Clone, PartialEq)]
pub struct MerchantCardProps {
    pub pubkey: String,
    #[props(default)]
    pub name: Option<String>,
    #[props(default)]
    pub product_count: Option<usize>,
    #[props(default)]
    pub review_count: Option<usize>,
    #[props(default)]
    pub avg_rating: Option<f32>,
}

/// Merchant trust & storefront entry card with verified NIP-05 badge and WoT cue.
#[component]
pub fn MerchantCard(props: MerchantCardProps) -> Element {
    let profile = profiles::get_profile_tracked(&props.pubkey);
    let display_name = props
        .name
        .clone()
        .or_else(|| {
            profile
                .as_ref()
                .and_then(|p| p.display_name.clone().or_else(|| p.name.clone()))
        })
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format_npub_short(&props.pubkey));
    let picture = profile.as_ref().and_then(|p| p.picture.clone());
    let nip05 = profile.as_ref().and_then(|p| p.nip05.clone());
    let npub = nostr::key::PublicKey::from_hex(&props.pubkey)
        .ok()
        .and_then(|pk| pk.to_bech32().ok())
        .unwrap_or_else(|| props.pubkey.clone());

    rsx! {
        Link {
            to: Route::ShopStorefront { npub },
            class: "block bg-card border border-border/80 rounded-2xl p-4 hover:border-primary/50 hover:shadow-xs transition group",
            div { class: "flex items-center gap-3",
                if let Some(ref pic) = picture {
                    img {
                        src: "{pic}",
                        alt: "{display_name}",
                        class: "w-11 h-11 rounded-full object-cover shrink-0 bg-muted border border-border/60",
                        loading: "lazy",
                    }
                } else {
                    div { class: "w-11 h-11 rounded-full bg-primary/12 text-primary font-bold text-sm flex items-center justify-center shrink-0",
                        "{display_name.chars().next().unwrap_or('S').to_uppercase()}"
                    }
                }
                div { class: "flex-1 min-w-0 space-y-0.5",
                    div { class: "flex items-center gap-1.5",
                        h4 { class: "text-sm font-bold text-foreground group-hover:text-primary truncate transition",
                            "{display_name}"
                        }
                        WotAuthorCue { author_pubkey: props.pubkey.clone() }
                    }
                    if let Some(ref n05) = nip05 {
                        div { class: "text-[11px] text-muted-foreground truncate",
                            Nip05Badge {
                                pubkey: props.pubkey.clone(),
                                nip05: n05.clone(),
                                show_address: true,
                            }
                        }
                    }
                    div { class: "flex flex-wrap items-center gap-2.5 text-xs text-muted-foreground",
                        if let Some(count) = props.product_count {
                            span { "{count} listings" }
                        }
                        if let Some(rating) = props.avg_rating {
                            span { class: "inline-flex items-center gap-1 text-foreground font-medium tabular-nums",
                                StarFilledIcon { class: "w-3.5 h-3.5 text-amber-500" }
                                "{rating:.1}"
                                if let Some(reviews) = props.review_count {
                                    span { class: "text-muted-foreground font-normal", "({reviews})" }
                                }
                            }
                        }
                        span { class: "text-primary font-medium", "Visit Storefront" }
                    }
                }
                ChevronRightAltIcon { class: "w-4.5 h-4.5 text-muted-foreground group-hover:text-primary shrink-0 transition" }
            }
        }
    }
}
