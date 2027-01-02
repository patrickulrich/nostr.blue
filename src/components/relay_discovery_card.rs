use crate::components::icons::{CheckIcon, PlusIcon};
use crate::components::RttBadge;
use crate::routes::Route;
use crate::stores::{nostr_client, relay};
use crate::utils::nips::nip66::RelayDiscoveryData;
use dioxus::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub struct RelayDiscoveryCardProps {
    pub data: RelayDiscoveryData,
}

fn network_badge_class(nt: &str) -> &'static str {
    match nt {
        "clearnet" => "bg-blue-500/12 text-blue-600 dark:text-blue-400 border-blue-500/25",
        "tor" => "bg-violet-500/12 text-violet-600 dark:text-violet-400 border-violet-500/25",
        "i2p" => "bg-indigo-500/12 text-indigo-600 dark:text-indigo-400 border-indigo-500/25",
        "loki" => "bg-amber-500/12 text-amber-700 dark:text-amber-300 border-amber-500/25",
        _ => "bg-muted text-muted-foreground border-border/70",
    }
}

fn requirement_display(reqs: &[(String, bool)]) -> Vec<String> {
    reqs.iter()
        .map(|(val, negated)| {
            if *negated {
                format!("!{val}")
            } else {
                val.clone()
            }
        })
        .collect()
}

#[component]
pub fn RelayDiscoveryCard(props: RelayDiscoveryCardProps) -> Element {
    let mut adding = use_signal(|| false);
    let mut added = use_signal(|| false);
    let d = &props.data;
    let relay_url = d.relay_url.clone();
    let display_url = {
        if let Ok(parsed) = nostr::types::url::Url::parse(&relay_url) {
            let host = parsed.host_str().unwrap_or(&relay_url);
            match parsed.port() {
                Some(port) => format!("{host}:{port}"),
                None => host.to_string(),
            }
        } else {
            relay_url.clone()
        }
    };
    let route = Route::RelayDetail {
        relay_id: crate::utils::relay::encode_relay_route_id(&relay_url),
    };
    let nip_count = d.supported_nips.len();
    let reqs = requirement_display(&d.requirements);

    let handle_add = move |_| {
        if *adding.peek() || *added.peek() {
            return;
        }
        let url = relay_url.clone();
        adding.set(true);
        spawn(async move {
            if let Some(client) = nostr_client::get_client() {
                let _ = relay::pool::add_relay(&client, &url).await;
                added.set(true);
            }
            adding.set(false);
        });
    };

    rsx! {
        div { class: "bg-card border border-border/70 rounded-2xl p-4 shadow-xs hover:border-border transition flex flex-col gap-2.5",
            div { class: "flex items-start justify-between gap-2",
                Link {
                    to: route,
                    class: "min-w-0 flex-1",
                    p { class: "font-mono text-sm font-semibold text-foreground hover:text-blue-500 transition truncate",
                        "{display_url}"
                    }
                }
                if *added.read() {
                    span { class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 border border-emerald-500/25 text-xs font-semibold shrink-0",
                        CheckIcon { class: "w-3.5 h-3.5".to_string() }
                        "Added"
                    }
                } else if *adding.read() {
                    span { class: "px-2.5 py-1 rounded-full bg-muted text-muted-foreground text-xs font-medium shrink-0",
                        "Adding…"
                    }
                } else {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-blue-500/12 text-blue-600 dark:text-blue-400 hover:bg-blue-500/20 text-xs font-semibold transition shrink-0 cursor-pointer",
                        onclick: handle_add,
                        PlusIcon { class: "w-3.5 h-3.5".to_string() }
                        "Add"
                    }
                }
            }

            if d.network_type.is_some() || !d.relay_types.is_empty() {
                div { class: "flex flex-wrap gap-1.5",
                    if let Some(ref nt) = d.network_type {
                        span { class: "px-2 py-0.5 rounded-full text-[11px] font-medium border {network_badge_class(nt)}",
                            "{nt}"
                        }
                    }
                    for rt in &d.relay_types {
                        span { key: "{rt}", class: "px-2 py-0.5 rounded-full text-[11px] font-medium border bg-muted text-muted-foreground border-border/60",
                            "{rt}"
                        }
                    }
                }
            }

            div { class: "flex flex-wrap gap-1.5",
                RttBadge { label: "Open".to_string(), ms: d.rtt_open }
                RttBadge { label: "Read".to_string(), ms: d.rtt_read }
                RttBadge { label: "Write".to_string(), ms: d.rtt_write }
            }

            if !reqs.is_empty() {
                div { class: "flex flex-wrap gap-1.5",
                    for req in &reqs {
                        span {
                            key: "{req}",
                            class: if req.starts_with('!') {
                                "px-2 py-0.5 rounded-full text-[11px] border bg-muted/50 text-muted-foreground border-border/60"
                            } else {
                                "px-2 py-0.5 rounded-full text-[11px] font-medium border bg-amber-500/12 text-amber-700 dark:text-amber-300 border-amber-500/25"
                            },
                            "{req}"
                        }
                    }
                }
            }

            if nip_count > 0 {
                div {
                    span { class: "px-2 py-0.5 rounded-full text-[11px] font-medium bg-blue-500/12 text-blue-600 dark:text-blue-400 border border-blue-500/20",
                        "{nip_count} NIPs"
                    }
                }
            }

            if !d.topics.is_empty() {
                div { class: "flex flex-wrap gap-1",
                    for topic in &d.topics {
                        span { key: "{topic}", class: "px-2 py-0.5 rounded-full text-[11px] bg-muted text-muted-foreground",
                            "#{topic}"
                        }
                    }
                }
            }
        }
    }
}
