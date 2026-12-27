//! Shared composable Nostr publishing options toolbar & drawer.
//!
//! Surfaces NIP-36 Content Warnings, NIP-70 Protected Events (with live NIP-42
//! write-relay checking), NIP-57 Zap Splits (with cached profile search and
//! lightning-address hints), Zapraiser goals, NIP-37-backed Scheduled Posts,
//! Promote-to-Feed cross-posting, Write Relay transparency, and a raw Nostr tag
//! inspector — all in one DRY component.

use crate::components::icons::{
    AlertTriangleIcon, CheckIcon, ClockIcon, CodeBracketIcon, EyeOffIcon, GlobeIcon, LockIcon,
    ShareNodesAltIcon, XIcon, ZapIcon,
};
use crate::stores::nostr_client::publish_options::PublishOptions;
use crate::stores::{profiles, relay};
use dioxus::prelude::*;

/// Feature capabilities enabled for a given composer's Nostr options bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NostrOptionsCaps {
    pub content_warning: bool,
    pub protected_event: bool,
    pub zap_splits: bool,
    pub zapraiser: bool,
    pub schedule: bool,
    pub promote_to_feed: bool,
    pub relay_inspector: bool,
    pub tag_inspector: bool,
}

impl NostrOptionsCaps {
    /// Media creators (Photos, Videos, Verts, Voice).
    pub const MEDIA: Self = Self {
        content_warning: true,
        protected_event: true,
        zap_splits: true,
        zapraiser: false,
        schedule: false,
        promote_to_feed: true,
        relay_inspector: true,
        tag_inspector: true,
    };

    /// Long-form / structured creators (Articles, Wiki, Recipes, Events, Streams).
    pub const LONGFORM: Self = Self {
        content_warning: true,
        protected_event: true,
        zap_splits: true,
        zapraiser: true,
        schedule: false,
        promote_to_feed: true,
        relay_inspector: true,
        tag_inspector: true,
    };

    /// Polls (NIP-88 & Zap Polls).
    pub const POLL: Self = Self {
        content_warning: true,
        protected_event: false,
        zap_splits: false,
        zapraiser: false,
        schedule: false,
        promote_to_feed: true,
        relay_inspector: true,
        tag_inspector: true,
    };

    /// Code hosting (NIP-34 Repos/Issues/PRs, Discussions, NIP-C0 Snippets).
    #[cfg_attr(not(feature = "code_hosting"), allow(dead_code))]
    pub const CODE: Self = Self {
        content_warning: true,
        protected_event: true,
        zap_splits: true,
        zapraiser: false,
        schedule: false,
        promote_to_feed: false,
        relay_inspector: true,
        tag_inspector: true,
    };
}

/// Reactive state bundle owned by a composer and passed to [`NostrPublishOptionsBar`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NostrOptionsState {
    pub is_sensitive: bool,
    pub sensitive_reason: String,
    pub is_protected: bool,
    pub zap_splits: Vec<(String, u64)>,
    pub zapraiser_sats: String,
    pub schedule_delay_mins: u64,
    pub promote_to_feed: bool,
}

impl NostrOptionsState {
    /// Convert UI state into backend [`PublishOptions`].
    pub fn to_publish_options(&self) -> PublishOptions {
        let content_warning = if self.is_sensitive {
            Some(self.sensitive_reason.trim().to_string())
        } else {
            None
        };
        let zapraiser_sats = self
            .zapraiser_sats
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|&s| s > 0);
        PublishOptions {
            content_warning,
            is_protected: self.is_protected,
            zap_splits: self.zap_splits.clone(),
            zapraiser_sats,
            target_relays: Vec::new(),
            promote_to_feed: self.promote_to_feed,
            extra_tags: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActivePanel {
    None,
    ContentWarning,
    Zaps,
    Schedule,
    Relays,
    RawTags,
}

/// Compact Nostr power-user options strip + expandable drawer.
#[component]
pub fn NostrPublishOptionsBar(
    mut state: Signal<NostrOptionsState>,
    caps: NostrOptionsCaps,
    /// Optional event kind number shown in the Raw Tags inspector.
    #[props(default = 1)]
    event_kind: u16,
    /// Optional preview tags from the composer (hashtags, imeta, title, etc.)
    /// combined with option tags inside the Raw Tags inspector.
    #[props(default)]
    preview_tags: Vec<Vec<String>>,
    #[props(default = false)] disabled: bool,
) -> Element {
    let mut panel = use_signal(|| ActivePanel::None);
    let mut show_nip42_warning = use_signal(|| false);
    let mut split_query = use_signal(String::new);
    let mut split_weight = use_signal(|| "1".to_string());
    let mut split_error = use_signal(|| None::<String>);

    let snap = state.read().clone();
    let active_panel = *panel.read();
    let write_relays = relay::nip65::get_write_relays();
    let write_relay_count = write_relays.len();

    let mut toggle_panel = move |target: ActivePanel| {
        let cur = *panel.peek();
        panel.set(if cur == target {
            ActivePanel::None
        } else {
            target
        });
    };

    let zap_active = !snap.zap_splits.is_empty()
        || snap
            .zapraiser_sats
            .trim()
            .parse::<u64>()
            .is_ok_and(|s| s > 0);

    // Lightweight cached-profile matches for Zap Split quick-pick
    let query_text = split_query.read().trim().to_lowercase();
    let profile_matches: Vec<(String, String, Option<String>, bool)> =
        if active_panel == ActivePanel::Zaps && query_text.len() >= 2 && !query_text.starts_with("npub1")
        {
            profiles::search_cached_profiles(&query_text, 5)
                .into_iter()
                .map(|p| {
                    let name = p
                        .display_name
                        .clone()
                        .or_else(|| p.name.clone())
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| crate::utils::truncate_pubkey(&p.pubkey));
                    let has_ln = p
                        .lud16
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty())
                        || p.lud06.as_deref().is_some_and(|s| !s.trim().is_empty());
                    (p.pubkey, name, p.nip05, has_ln)
                })
                .collect()
        } else {
            Vec::new()
        };

    let mut add_split_pubkey = move |pk_hex: String| {
        let weight = split_weight
            .peek()
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|&w| w > 0)
            .unwrap_or(1);
        let mut st = state.write();
        if let Some(existing) = st.zap_splits.iter_mut().find(|(p, _)| *p == pk_hex) {
            existing.1 = existing.1.saturating_add(weight);
        } else {
            st.zap_splits.push((pk_hex, weight));
        }
        drop(st);
        split_query.set(String::new());
        split_weight.set("1".to_string());
        split_error.set(None);
    };

    rsx! {
        div { class: "space-y-2.5",
            // Quiet pill bar: minimal at rest, tinted when active
            div { class: "flex flex-wrap items-center gap-1.5",
                if caps.content_warning {
                    button {
                        r#type: "button",
                        disabled,
                        class: if snap.is_sensitive {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-semibold bg-amber-500/15 text-amber-600 dark:text-amber-400 border border-amber-500/30 transition cursor-pointer"
                        } else if active_panel == ActivePanel::ContentWarning {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-accent text-foreground border border-border transition cursor-pointer"
                        } else {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/60 transition cursor-pointer"
                        },
                        onclick: move |_| {
                            if !state.peek().is_sensitive {
                                state.write().is_sensitive = true;
                                panel.set(ActivePanel::ContentWarning);
                            } else {
                                toggle_panel(ActivePanel::ContentWarning);
                            }
                        },
                        EyeOffIcon { class: "w-3.5 h-3.5".to_string() }
                        if snap.is_sensitive { "CW active" } else { "CW" }
                    }
                }

                if caps.protected_event {
                    button {
                        r#type: "button",
                        disabled,
                        title: "Protected event (NIP-70): prevents third-party rebroadcast",
                        class: if snap.is_protected {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-semibold bg-blue-500/15 text-blue-600 dark:text-blue-400 border border-blue-500/30 transition cursor-pointer"
                        } else {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/60 transition cursor-pointer"
                        },
                        onclick: move |_| {
                            let next = !state.peek().is_protected;
                            state.write().is_protected = next;
                            if next {
                                spawn(async move {
                                    let has_nip42 = crate::utils::relay::check_nip42_support().await;
                                    show_nip42_warning.set(!has_nip42);
                                });
                            } else {
                                show_nip42_warning.set(false);
                            }
                        },
                        LockIcon { class: "w-3.5 h-3.5".to_string() }
                        if snap.is_protected { "NIP-70 Protected" } else { "Protect" }
                    }
                }

                if caps.zap_splits || caps.zapraiser {
                    button {
                        r#type: "button",
                        disabled,
                        class: if zap_active {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-semibold bg-amber-500/15 text-amber-600 dark:text-amber-400 border border-amber-500/30 transition cursor-pointer"
                        } else if active_panel == ActivePanel::Zaps {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-accent text-foreground border border-border transition cursor-pointer"
                        } else {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/60 transition cursor-pointer"
                        },
                        onclick: move |_| toggle_panel(ActivePanel::Zaps),
                        ZapIcon { class: "w-3.5 h-3.5".to_string() }
                        if !snap.zap_splits.is_empty() {
                            "Splits ({snap.zap_splits.len()})"
                        } else if caps.zapraiser && !snap.zapraiser_sats.trim().is_empty() {
                            "Goal: {snap.zapraiser_sats} sats"
                        } else if caps.zapraiser {
                            "Zap Splits & Goal"
                        } else {
                            "Zap Splits"
                        }
                    }
                }

                if caps.schedule {
                    button {
                        r#type: "button",
                        disabled,
                        class: if snap.schedule_delay_mins > 0 {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-semibold bg-blue-500/15 text-blue-600 dark:text-blue-400 border border-blue-500/30 transition cursor-pointer"
                        } else if active_panel == ActivePanel::Schedule {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-accent text-foreground border border-border transition cursor-pointer"
                        } else {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/60 transition cursor-pointer"
                        },
                        onclick: move |_| toggle_panel(ActivePanel::Schedule),
                        ClockIcon { class: "w-3.5 h-3.5".to_string() }
                        if snap.schedule_delay_mins > 0 {
                            "In +{snap.schedule_delay_mins}m"
                        } else {
                            "Schedule"
                        }
                    }
                }

                if caps.promote_to_feed {
                    button {
                        r#type: "button",
                        disabled,
                        title: "Also publish a Kind 1 note announcing this post to followers",
                        class: if snap.promote_to_feed {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-semibold bg-blue-500/15 text-blue-600 dark:text-blue-400 border border-blue-500/30 transition cursor-pointer"
                        } else {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/60 transition cursor-pointer"
                        },
                        onclick: move |_| {
                            let next = !state.peek().promote_to_feed;
                            state.write().promote_to_feed = next;
                        },
                        ShareNodesAltIcon { class: "w-3.5 h-3.5".to_string() }
                        if snap.promote_to_feed { "Announcing to feed" } else { "Announce to feed" }
                    }
                }

                if caps.relay_inspector {
                    button {
                        r#type: "button",
                        class: if active_panel == ActivePanel::Relays {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-accent text-foreground border border-border transition cursor-pointer"
                        } else {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/60 transition cursor-pointer"
                        },
                        onclick: move |_| toggle_panel(ActivePanel::Relays),
                        GlobeIcon { class: "w-3.5 h-3.5".to_string() }
                        "{write_relay_count} write relays"
                    }
                }

                if caps.tag_inspector {
                    button {
                        r#type: "button",
                        class: if active_panel == ActivePanel::RawTags {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-accent text-foreground border border-border transition cursor-pointer"
                        } else {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/60 transition cursor-pointer"
                        },
                        onclick: move |_| toggle_panel(ActivePanel::RawTags),
                        CodeBracketIcon { class: "w-3.5 h-3.5".to_string() }
                        "Tags"
                    }
                }
            }

            if *show_nip42_warning.read() && snap.is_protected {
                div { class: "px-3 py-2 text-xs rounded-xl bg-amber-500/10 border border-amber-500/25 text-amber-600 dark:text-amber-400 flex items-center gap-2",
                    AlertTriangleIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                    "None of your write relays advertise NIP-42 support. Protected events may be rejected."
                }
            }

            // Expandable detail tray for the active Nostr option
            match active_panel {
                ActivePanel::None => rsx! {},
                ActivePanel::ContentWarning => rsx! {
                    div { class: "p-3.5 rounded-2xl border border-border bg-muted/35 space-y-2.5",
                        div { class: "flex items-center justify-between",
                            span { class: "text-xs font-semibold text-foreground", "Content Warning (NIP-36)" }
                            button {
                                r#type: "button",
                                class: "text-xs font-medium text-destructive hover:underline cursor-pointer",
                                onclick: move |_| {
                                    let mut st = state.write();
                                    st.is_sensitive = false;
                                    st.sensitive_reason.clear();
                                    drop(st);
                                    panel.set(ActivePanel::None);
                                },
                                "Remove CW"
                            }
                        }
                        input {
                            r#type: "text",
                            disabled,
                            value: "{snap.sensitive_reason}",
                            placeholder: "Reason (optional, e.g. Spoilers, NSFW, Flashing lights)",
                            class: "w-full px-3 py-2 text-sm rounded-xl bg-background border border-border text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                            oninput: move |e| {
                                state.write().sensitive_reason = e.value();
                            },
                        }
                    }
                },
                ActivePanel::Zaps => rsx! {
                    div { class: "p-3.5 rounded-2xl border border-border bg-muted/35 space-y-3.5",
                        if caps.zapraiser {
                            div { class: "space-y-1.5",
                                div { class: "flex items-center justify-between",
                                    span { class: "text-xs font-semibold text-foreground", "Zapraiser Goal (sats)" }
                                    if !snap.zapraiser_sats.is_empty() {
                                        button {
                                            r#type: "button",
                                            class: "text-xs text-muted-foreground hover:text-foreground cursor-pointer",
                                            onclick: move |_| state.write().zapraiser_sats.clear(),
                                            "Clear"
                                        }
                                    }
                                }
                                div { class: "flex flex-wrap items-center gap-1.5",
                                    input {
                                        r#type: "number",
                                        min: "0",
                                        disabled,
                                        placeholder: "Target sats (optional)",
                                        value: "{snap.zapraiser_sats}",
                                        class: "flex-1 min-w-[140px] px-3 py-1.5 text-sm rounded-xl bg-background border border-border text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                        oninput: move |e| state.write().zapraiser_sats = e.value(),
                                    }
                                    for preset in [1_000u64, 5_000, 21_000, 100_000] {
                                        button {
                                            key: "zr-{preset}",
                                            r#type: "button",
                                            disabled,
                                            class: "px-2.5 py-1.5 rounded-xl text-xs font-medium bg-card hover:bg-accent border border-border text-foreground transition cursor-pointer",
                                            onclick: move |_| state.write().zapraiser_sats = preset.to_string(),
                                            "{preset / 1000}k"
                                        }
                                    }
                                }
                            }
                        }
                        if caps.zap_splits {
                            div { class: "space-y-2",
                                span { class: "text-xs font-semibold text-foreground block",
                                    "Zap Splits (NIP-57)"
                                }
                                div { class: "flex flex-wrap items-center gap-1.5",
                                    input {
                                        r#type: "text",
                                        disabled,
                                        placeholder: "Search cached name or paste npub1… / hex",
                                        value: "{split_query}",
                                        class: "flex-1 min-w-[180px] px-3 py-1.5 text-sm rounded-xl bg-background border border-border text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                        oninput: move |e| {
                                            split_query.set(e.value());
                                            split_error.set(None);
                                        },
                                    }
                                    input {
                                        r#type: "number",
                                        min: "1",
                                        disabled,
                                        title: "Relative split weight",
                                        value: "{split_weight}",
                                        class: "w-16 px-2.5 py-1.5 text-sm rounded-xl bg-background border border-border text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                        oninput: move |e| split_weight.set(e.value()),
                                    }
                                    button {
                                        r#type: "button",
                                        disabled,
                                        class: "px-3 py-1.5 rounded-xl text-xs font-semibold bg-blue-500 hover:bg-blue-600 text-white transition cursor-pointer",
                                        onclick: move |_| {
                                            let raw = split_query.peek().trim().to_string();
                                            match nostr::key::PublicKey::parse(&raw) {
                                                Ok(pk) => add_split_pubkey(pk.to_hex()),
                                                Err(_) => split_error.set(Some(
                                                    "Select a profile match or paste a valid npub1… / 64-char hex pubkey."
                                                        .to_string(),
                                                )),
                                            }
                                        },
                                        "+ Add"
                                    }
                                }
                                if !profile_matches.is_empty() {
                                    div { class: "rounded-xl border border-border bg-card divide-y divide-border overflow-hidden",
                                        for (pk_hex, name, nip05, has_ln) in profile_matches {
                                            {
                                                let pk_click = pk_hex.clone();
                                                rsx! {
                                                    button {
                                                        key: "spl-match-{pk_hex}",
                                                        r#type: "button",
                                                        class: "w-full px-3 py-2 text-left hover:bg-accent transition flex items-center justify-between gap-2 text-xs cursor-pointer",
                                                        onclick: move |_| add_split_pubkey(pk_click.clone()),
                                                        div { class: "min-w-0",
                                                            div { class: "font-medium text-foreground truncate", "{name}" }
                                                            if let Some(ref handle) = nip05 {
                                                                div { class: "text-[11px] text-muted-foreground truncate", "{handle}" }
                                                            }
                                                        }
                                                        if !has_ln {
                                                            span { class: "text-[11px] text-amber-500 shrink-0", "No LN address" }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                if let Some(ref err) = *split_error.read() {
                                    p { class: "text-xs text-destructive", "{err}" }
                                }
                                {
                                    let total_w: u64 = snap
                                        .zap_splits
                                        .iter()
                                        .map(|(_, w)| *w)
                                        .sum::<u64>()
                                        .max(1);
                                    let chips: Vec<(usize, String, String, u64, bool)> = snap
                                        .zap_splits
                                        .iter()
                                        .enumerate()
                                        .map(|(idx, (pk_hex, w))| {
                                            let pct = ((*w as f64 / total_w as f64) * 100.0).round() as u64;
                                            let prof = profiles::get_profile(pk_hex);
                                            let label = prof
                                                .as_ref()
                                                .and_then(|p| p.display_name.clone().or_else(|| p.name.clone()))
                                                .filter(|s| !s.trim().is_empty())
                                                .unwrap_or_else(|| crate::utils::truncate_pubkey(pk_hex));
                                            let missing_ln = prof.as_ref().is_some_and(|p| {
                                                p.lud16.as_deref().is_none_or(|s| s.trim().is_empty())
                                                    && p.lud06.as_deref().is_none_or(|s| s.trim().is_empty())
                                            });
                                            (idx, pk_hex.clone(), label, pct, missing_ln)
                                        })
                                        .collect();
                                    if !chips.is_empty() {
                                        rsx! {
                                            div { class: "flex flex-wrap gap-1.5 pt-1",
                                                for (idx, pk_hex, label, pct, missing_ln) in chips {
                                                    span {
                                                        key: "split-chip-{pk_hex}-{idx}",
                                                        class: "inline-flex items-center gap-1.5 pl-2.5 pr-1.5 py-1 rounded-full bg-card border border-border text-xs text-foreground",
                                                        span { "{label} · {pct}%" }
                                                        if missing_ln {
                                                            span {
                                                                class: "text-amber-500",
                                                                title: "No Lightning address found on profile",
                                                                AlertTriangleIcon { class: "w-3 h-3".to_string() }
                                                            }
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            aria_label: "Remove split",
                                                            class: "p-0.5 rounded-full text-muted-foreground hover:text-foreground cursor-pointer",
                                                            onclick: move |_| {
                                                                let mut st = state.write();
                                                                if idx < st.zap_splits.len() {
                                                                    st.zap_splits.remove(idx);
                                                                }
                                                            },
                                                            XIcon { class: "w-3 h-3".to_string() }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    } else {
                                        rsx! {}
                                    }
                                }
                            }
                        }
                    }
                },
                ActivePanel::Schedule => rsx! {
                    div { class: "p-3.5 rounded-2xl border border-border bg-muted/35 space-y-2.5",
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "text-xs font-semibold text-foreground", "Schedule Publish" }
                            span { class: "text-[11px] text-muted-foreground", "Backed up as encrypted NIP-37 draft" }
                        }
                        div { class: "flex flex-wrap gap-1.5",
                            for (mins, label) in [
                                (0u64, "Publish now"),
                                (15, "In 15m"),
                                (60, "In 1h"),
                                (360, "In 6h"),
                                (1440, "In 24h"),
                            ] {
                                button {
                                    key: "sched-{mins}",
                                    r#type: "button",
                                    disabled,
                                    class: if snap.schedule_delay_mins == mins {
                                        "px-3 py-1.5 rounded-xl text-xs font-semibold bg-blue-500 text-white transition cursor-pointer"
                                    } else {
                                        "px-3 py-1.5 rounded-xl text-xs font-medium bg-card hover:bg-accent border border-border text-foreground transition cursor-pointer"
                                    },
                                    onclick: move |_| state.write().schedule_delay_mins = mins,
                                    "{label}"
                                }
                            }
                        }
                    }
                },
                ActivePanel::Relays => rsx! {
                    div { class: "p-3.5 rounded-2xl border border-border bg-muted/35 space-y-2",
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "text-xs font-semibold text-foreground",
                                "Write Relays ({write_relay_count})"
                            }
                            span { class: "text-[11px] text-muted-foreground",
                                "Outbox gossip propagates to mentioned users"
                            }
                        }
                        if write_relays.is_empty() {
                            p { class: "text-xs text-muted-foreground",
                                "No write relays configured yet — events will queue until relays connect."
                            }
                        } else {
                            div { class: "flex flex-wrap gap-1.5",
                                for url in write_relays.iter() {
                                    {
                                        let host = url
                                            .trim_start_matches("wss://")
                                            .trim_start_matches("ws://")
                                            .trim_end_matches('/');
                                        rsx! {
                                            span {
                                                key: "wr-{url}",
                                                class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-card border border-border text-[11px] font-mono text-foreground",
                                                CheckIcon { class: "w-3 h-3 text-emerald-500".to_string() }
                                                "{host}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                },
                ActivePanel::RawTags => {
                    let mut all_tags = preview_tags.clone();
                    all_tags.extend(snap.to_publish_options().to_raw_tags());
                    rsx! {
                        div { class: "p-3.5 rounded-2xl border border-border bg-muted/35 space-y-2",
                            div { class: "flex items-center justify-between",
                                span { class: "text-xs font-semibold text-foreground",
                                    "Nostr Event Preview · Kind {event_kind}"
                                }
                                span { class: "text-[11px] text-muted-foreground font-mono",
                                    "{all_tags.len()} tag(s)"
                                }
                            }
                            if all_tags.is_empty() {
                                p { class: "text-xs text-muted-foreground",
                                    "No explicit tags yet — mentions, quotes, and imeta are extracted automatically on sign."
                                }
                            } else {
                                div { class: "space-y-1 max-h-40 overflow-y-auto scrollbar-styled font-mono text-[11px]",
                                    for (i, t) in all_tags.iter().enumerate() {
                                        div {
                                            key: "tag-prev-{i}",
                                            class: "px-2.5 py-1 rounded-lg bg-card border border-border/70 text-foreground break-all",
                                            {serde_json::to_string(t).unwrap_or_default()}
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
