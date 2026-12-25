//! Ranked Gamestr (`kind 30762`) & NIP-133 (`kind 33334`) Leaderboard table.

use dioxus::prelude::*;
use nostrblue_protocol::games::{
    aggregate_leaderboard_with_direction, GameScore, ScoreDirection, KIND_GAMESTR_SCORE,
    KIND_LEGACY_GAME_SCORE,
};

use crate::components::icons::{AwardIcon, CheckCircleIcon, ShieldIcon};
use crate::components::UserAvatar;
use crate::routes::Route;
use crate::stores::profiles;
use crate::utils::format::{format_npub_short, format_relative_time_or};
use crate::utils::nips::nip19_urls::profile_route_id;

#[component]
pub fn LeaderboardTable(
    scores: Vec<GameScore>,
    #[props(default = false)] show_game_column: bool,
    #[props(default = 50)] max_rows: usize,
    #[props(default)] direction: ScoreDirection,
) -> Element {
    let mut verified_only = use_signal(|| false);

    let verified_count = scores.iter().filter(|s| s.verified_developer).count();
    let rows = aggregate_leaderboard_with_direction(&scores, *verified_only.read(), direction);

    rsx! {
        div { class: "rounded-2xl border border-border bg-card overflow-hidden",
            div { class: "px-4 py-3 border-b border-border/70 flex flex-wrap items-center justify-between gap-2",
                div { class: "flex items-center gap-2",
                    AwardIcon { class: "w-4 h-4 text-amber-500".to_string() }
                    h3 { class: "text-sm font-semibold text-foreground", "Leaderboard" }
                    span { class: "text-xs text-muted-foreground", "({rows.len()} players)" }
                }
                button {
                    r#type: "button",
                    class: if *verified_only.read() {
                        "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-semibold bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border border-emerald-500/35 transition cursor-pointer"
                    } else {
                        "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 text-muted-foreground hover:text-foreground border border-transparent transition cursor-pointer"
                    },
                    onclick: move |_| {
                        let next = !*verified_only.peek();
                        verified_only.set(next);
                    },
                    ShieldIcon { class: "w-3.5 h-3.5".to_string() }
                    "Verified Only ({verified_count})"
                }
            }

            if rows.is_empty() {
                div { class: "p-8 text-center space-y-1.5",
                    AwardIcon { class: "w-7 h-7 text-muted-foreground/50 mx-auto".to_string() }
                    p { class: "text-sm font-medium text-foreground",
                        if *verified_only.read() {
                            "No developer-verified scores yet"
                        } else {
                            "No high scores recorded yet"
                        }
                    }
                    p { class: "text-xs text-muted-foreground",
                        "Scores published via Gamestr (kind 30762) or NIP-133 (kind 33334) appear here automatically."
                    }
                }
            } else {
                div { class: "divide-y divide-border/60",
                    for row in rows.into_iter().take(max_rows) {
                        {
                            let pk = row.player_pubkey.clone();
                            let profile = profiles::get_cached_profile_tracked(&pk);
                            let name = profile
                                .as_ref()
                                .map(|p| p.get_display_name())
                                .unwrap_or_else(|| format_npub_short(&pk));
                            let picture = profile.and_then(|p| p.picture);
                            let profile_addr = profile_route_id(&pk);
                            let rel = format_relative_time_or(row.best_score.created_at, "just now");
                            let rank_badge = match row.rank {
                                1 => "bg-amber-500/15 text-amber-600 dark:text-amber-400 border-amber-500/35",
                                2 => "bg-muted text-muted-foreground border-border",
                                3 => "bg-orange-500/15 text-orange-600 dark:text-orange-400 border-orange-500/35",
                                _ => "bg-muted/70 text-muted-foreground border-border/60",
                            };
                            let proto_label = if row.best_score.source_kind == KIND_GAMESTR_SCORE {
                                "30762"
                            } else if row.best_score.source_kind == KIND_LEGACY_GAME_SCORE {
                                "5555"
                            } else {
                                "33334"
                            };
                            rsx! {
                                div {
                                    key: "lb-{row.rank}-{pk}-{row.best_score.event_id}",
                                    class: "px-4 py-2.5 flex items-center gap-3 hover:bg-accent/30 transition",
                                    span { class: "w-7 h-7 rounded-full border text-xs font-bold inline-flex items-center justify-center shrink-0 {rank_badge}",
                                        "#{row.rank}"
                                    }
                                    Link {
                                        to: Route::AddressViewer { address: profile_addr },
                                        class: "flex items-center gap-2.5 min-w-0 flex-1 group",
                                        UserAvatar {
                                            picture: picture,
                                            name: name.clone(),
                                            class: "w-8 h-8 rounded-full shrink-0".to_string(),
                                        }
                                        div { class: "min-w-0",
                                            div { class: "flex items-center gap-1.5",
                                                span { class: "text-sm font-medium text-foreground group-hover:underline truncate", "{name}" }
                                                if row.best_score.verified_developer {
                                                    span {
                                                        class: "inline-flex items-center gap-0.5 px-1.5 py-0.5 rounded-full text-[10px] font-semibold bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 shrink-0",
                                                        title: "Attested by game developer",
                                                        CheckCircleIcon { class: "w-3 h-3".to_string() }
                                                        "Verified"
                                                    }
                                                }
                                            }
                                            div { class: "flex items-center gap-2 text-[11px] text-muted-foreground flex-wrap",
                                                if show_game_column {
                                                    span { class: "font-medium text-foreground/80 truncate max-w-[160px]", "{row.best_score.game_name}" }
                                                }
                                                if let Some(ref mode) = row.best_score.mode {
                                                    span { class: "px-1.5 py-0.2 rounded bg-muted/70", "{mode}" }
                                                }
                                                if let Some(ref lvl) = row.best_score.level {
                                                    span { "Lv {lvl}" }
                                                }
                                                span { "{rel}" }
                                                span { class: "opacity-60 font-mono", "k{proto_label}" }
                                            }
                                        }
                                    }
                                    div { class: "text-right shrink-0",
                                        div { class: "text-sm sm:text-base font-mono font-bold text-foreground",
                                            "{row.best_score.score_display}"
                                        }
                                        if row.submission_count > 1 {
                                            div { class: "text-[10px] text-muted-foreground",
                                                "{row.submission_count} runs"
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
}
