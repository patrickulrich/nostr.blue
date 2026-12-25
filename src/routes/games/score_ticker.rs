//! Live High-Score Ticker strip for `/games`.
//!
//! Streams live Gamestr (`kind 30762`) and NIP-133 (`kind 33334`) score events
//! from `wss://relay.gamestr.io` via `use_relay_subscription_to` and displays a
//! smooth, calm horizontal pill strip of verified & recent high scores.

use dioxus::prelude::*;
use nostr_sdk::prelude::{Filter, Kind};
use nostrblue_protocol::games::{
    GameScore, KIND_GAMESTR_SCORE, KIND_LEGACY_GAME_SCORE, KIND_NIP133_SCORE,
};

use crate::components::icons::{AwardIcon, CheckCircleIcon, FlameIcon};
use crate::hooks::{use_pinned_since, use_relay_subscription_to};
use crate::routes::Route;
use crate::stores::games::{ingest_live_score, RECENT_HIGH_SCORES};
use crate::stores::{nostr_client, profiles, relay};
use crate::stores::relay::specialty::urls::GAMES_GAMESTR;
use crate::utils::format::{format_npub_short, format_relative_time_or};

fn resolve_player_label(pubkey_hex: &str) -> String {
    if let Some(profile) = profiles::get_cached_profile_tracked(pubkey_hex) {
        return profile.get_display_name();
    }
    format_npub_short(pubkey_hex)
}

#[component]
pub fn ScoreTicker() -> Element {
    let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
    use_effect(use_reactive(&client_initialized, move |ready| {
        if !ready {
            return;
        }
        spawn(async move {
            if let Some(client) = nostr_client::get_client() {
                let _ = relay::specialty::ensure_games_relay_connected(&client).await;
            }
        });
    }));

    let since = use_pinned_since("games_live_score_ticker");
    let sub_filter = Some(
        Filter::new()
            .kinds([
                Kind::Custom(KIND_GAMESTR_SCORE),
                Kind::Custom(KIND_LEGACY_GAME_SCORE),
                Kind::Custom(KIND_NIP133_SCORE),
            ])
            .since(since)
            .limit(40),
    );

    use_relay_subscription_to(
        sub_filter,
        None,
        vec![GAMES_GAMESTR.to_string()],
        move |event| {
            ingest_live_score(event);
        },
    );

    let scores: Vec<GameScore> = RECENT_HIGH_SCORES
        .read()
        .iter()
        .take(14)
        .cloned()
        .collect();

    if scores.is_empty() {
        return rsx! {};
    }

    rsx! {
        div { class: "border-b border-border/60 bg-card/40",
            div { class: "max-w-7xl mx-auto px-3 sm:px-4 py-2 flex items-center gap-2.5 overflow-x-auto scrollbar-none",
                span { class: "inline-flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wider text-amber-600 dark:text-amber-400 shrink-0 pr-1",
                    FlameIcon { class: "w-3.5 h-3.5".to_string() }
                    "Live Scores"
                }
                for score in scores {
                    {
                        let player = resolve_player_label(&score.pubkey);
                        let rel = format_relative_time_or(score.created_at, "now");
                        let detail_naddr = score
                            .game_id
                            .strip_prefix("gamestr:")
                            .unwrap_or(&score.game_id)
                            .to_string();
                        let score_str = score.score_display.clone();
                        let game_name = score.game_name.clone();
                        let verified = score.verified_developer;
                        rsx! {
                            Link {
                                key: "ticker-{score.event_id}",
                                to: Route::GameDetail { naddr: detail_naddr },
                                class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-background/90 border border-border/70 hover:border-primary/40 text-xs shrink-0 transition",
                                AwardIcon { class: "w-3.5 h-3.5 text-amber-500 shrink-0".to_string() }
                                span { class: "font-medium text-foreground max-w-[110px] truncate", "{player}" }
                                span { class: "font-mono font-bold text-primary", "{score_str}" }
                                span { class: "text-muted-foreground max-w-[120px] truncate", "in {game_name}" }
                                if verified {
                                    span {
                                        class: "inline-flex items-center text-emerald-500",
                                        title: "Developer-verified score",
                                        CheckCircleIcon { class: "w-3 h-3".to_string() }
                                    }
                                }
                                span { class: "text-[10px] text-muted-foreground/80", "{rel}" }
                            }
                        }
                    }
                }
            }
        }
    }
}
