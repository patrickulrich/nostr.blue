//! `/games/view/:naddr` — Game Detail Page.
//!
//! Renders the game hero, developer `AuthorHeader`, 1-click **"Play in App"** (or
//! external web launch), 1-click **"Pin to Fast Pass"**, NIP-89 Endorse (`kind 31989`),
//! Zap Developer (`ZapModal`), contextual Ask AI, per-game verified `LeaderboardTable`,
//! `kind 34259` star ratings (`RatingMark::Games`), and NIP-22 `kind 1111` comments.

use nostrblue_protocol::CompactSortExt;
use std::time::Duration;

use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr_sdk::prelude::{
    Event as NostrEvent, EventBuilder, Filter, FromBech32, Kind, Nip19Coordinate, PublicKey,
    SingleLetterTag, Tag,
};
use nostrblue_protocol::games::{
    canonical_game_identifier, find_gamestr_game, parse_game_listing, GameListing, GamePlayTarget,
    KIND_GAME_LISTING,
};
use nostrblue_protocol::nsite::parse_address_param;
use nostrblue_protocol::ratings::RatingMark;

use super::hub::PinGameFastPassButton;
use super::leaderboard_table::LeaderboardTable;
use crate::components::icons::{
    ArrowLeftIcon, CheckIcon, CopyIcon, ExternalLinkIcon, GamepadIcon, PlayIcon, SparklesIcon,
    SpinnerIcon, StarIcon, ZapIcon,
};
use crate::components::ratings::{EntityRatingSummary, EntityRatingsList};
use crate::components::{AuthorHeader, ResilientImage, ZapModal};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::stores::games::{
    endorse_game, fetch_games_catalog, fetch_scores_for_game, get_endorsement_count,
    get_game_listing, get_scores_for_game, list_all_game_listings,
};
use crate::stores::nostr_client::{self, HAS_SIGNER};
use crate::stores::nsite::fetch_manifest;
use crate::stores::profiles;
use crate::stores::publish_queue::enqueue_builder_to_relays_and_outbox;
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::relay::specialty::urls::GAMES_GAMESTR;
use crate::utils::format::{format_npub_short, format_relative_time_or};

fn resolve_listing_from_param(param: &str) -> Option<GameListing> {
    if let Some(direct) = get_game_listing(param) {
        return Some(direct);
    }
    let canonical = canonical_game_identifier(param.strip_prefix("gamestr:").unwrap_or(param));
    let gamestr_key = format!("gamestr:{canonical}");
    if let Some(direct) = get_game_listing(&gamestr_key) {
        return Some(direct);
    }
    if let Ok(coord) = Nip19Coordinate::from_bech32(param) {
        let key = format!(
            "{}:{}:{}",
            coord.coordinate.kind.as_u16(),
            coord.coordinate.public_key.to_hex(),
            coord.coordinate.identifier
        );
        if let Some(found) = get_game_listing(&key) {
            return Some(found);
        }
    }
    if let Some(found) = list_all_game_listings().into_iter().find(|g| {
        g.naddr.eq_ignore_ascii_case(param)
            || g.coordinate.eq_ignore_ascii_case(param)
            || g.coordinate.eq_ignore_ascii_case(&gamestr_key)
            || g.d_tag.eq_ignore_ascii_case(param)
            || g.d_tag.eq_ignore_ascii_case(&canonical)
            || g.nsite_address.as_deref() == Some(param)
    }) {
        return Some(found);
    }
    find_gamestr_game(&canonical).map(GameListing::from_gamestr_entry)
}

#[component]
pub fn GameDetail(naddr: String) -> Element {
    let toast = consume_toast();
    let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
    let has_signer = *HAS_SIGNER.read();

    let mut listing_sig = use_signal(|| resolve_listing_from_param(&naddr));
    let mut loading = use_signal(|| listing_sig.peek().is_none());
    let mut show_zap_modal = use_signal(|| false);
    let mut endorsing = use_signal(|| false);
    let mut copied = use_signal(|| false);

    let mut comments = use_signal(Vec::<NostrEvent>::new);
    let mut comment_draft = use_signal(String::new);
    let mut posting_comment = use_signal(|| false);

    let guard = use_stale_guard();

    // Load game listing, scores, and NIP-22 comments
    let naddr_for_effect = naddr.clone();
    use_effect(use_reactive(
        (&client_initialized, &naddr_for_effect),
        move |(ready, param)| {
            if !ready {
                return;
            }
            let stamp = guard.bump();
            spawn(async move {
                let mut found = resolve_listing_from_param(&param);

                // Fetch directly from network if not cached yet
                if found.is_none() {
                    if let Ok(coord) = Nip19Coordinate::from_bech32(&param) {
                        let f = Filter::new()
                            .kind(coord.coordinate.kind)
                            .author(coord.coordinate.public_key)
                            .identifier(coord.coordinate.identifier.clone())
                            .limit(1);
                        if let Ok(evs) =
                            nostr_client::fetch(f, nostr_client::FetchProfile::Fast).await
                            && let Some(ev) = evs.first()
                            && let Some(parsed) = parse_game_listing(ev)
                        {
                            found = Some(parsed);
                        }
                    } else if let Ok(target) = parse_address_param(&param)
                        && let Ok(manifest) = fetch_manifest(&target).await
                        && let Some(parsed) = GameListing::from_game_nsite(&manifest)
                    {
                        found = Some(parsed);
                    }
                    if found.is_none() {
                        let _ = fetch_games_catalog().await;
                        found = resolve_listing_from_param(&param);
                    }
                }

                if guard.is_stale(stamp) {
                    return;
                }
                listing_sig.set(found.clone());
                loading.set(false);

                if let Some(ref game) = found {
                    let _ = fetch_scores_for_game(game).await;
                    // Fetch NIP-22 `kind 1111` comments targeting this game coordinate
                    let f_upper = Filter::new()
                        .kind(Kind::Custom(1111))
                        .custom_tag(SingleLetterTag::from_char('A').expect("valid tag"), &game.coordinate)
                        .limit(50);
                    let f_lower = Filter::new()
                        .kind(Kind::Custom(1111))
                        .custom_tag(SingleLetterTag::from_char('a').expect("valid tag"), &game.coordinate)
                        .limit(50);
                    if let Some(client) = nostr_client::get_client()
                        && let Ok(mut evs) = nostr_client::fetch_with_client(
                            &client,
                            nostr_client::FetchTarget::Auto(vec![f_upper, f_lower]),
                            nostr_client::FetchProfile::Fast,
                        )
                        .await
                        && !guard.is_stale(stamp)
                    {
                        evs.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
                        evs.dedup_by_key(|e| e.id);
                        comments.set(evs);
                    }
                }
            });
        },
    ));

    let listing_opt = listing_sig.read().clone();

    rsx! {
        div { class: "min-h-screen bg-background pb-24 lg:pb-12",
            // Unified 52px frosted sticky header
            header { class: "sticky top-0 z-30 bg-background/85 backdrop-blur-md border-b border-border/60 pt-safe-top lg:pt-0",
                div { class: "max-w-5xl mx-auto h-[52px] px-3 sm:px-4 flex items-center gap-2.5",
                    Link {
                        to: Route::GamesHub {},
                        class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition shrink-0",
                        title: "Back to Games",
                        ArrowLeftIcon { class: "w-4 h-4".to_string() }
                    }
                    h1 { class: "text-sm sm:text-base font-bold text-foreground truncate flex-1",
                        {listing_opt.as_ref().map(|g| g.name.clone()).unwrap_or_else(|| "Game Details".to_string())}
                    }
                    button {
                        r#type: "button",
                        title: "Copy Nostr address",
                        class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer shrink-0",
                        onclick: {
                            let to_copy = listing_opt
                                .as_ref()
                                .map(|g| g.naddr.clone())
                                .unwrap_or_else(|| naddr.clone());
                            move |_| {
                                let val = to_copy.clone();
                                spawn(async move {
                                    if crate::platform::clipboard::copy_to_clipboard(&val).await.is_ok() {
                                        copied.set(true);
                                        crate::platform::timer::sleep_ms(1600).await;
                                        copied.set(false);
                                    }
                                });
                            }
                        },
                        if *copied.read() {
                            CheckIcon { class: "w-3.5 h-3.5 text-emerald-500".to_string() }
                            "Copied"
                        } else {
                            CopyIcon { class: "w-3.5 h-3.5".to_string() }
                            "Share"
                        }
                    }
                }
            }

            main { class: "max-w-5xl mx-auto px-3 sm:px-4 pt-5 space-y-6",
                if *loading.read() {
                    div { class: "flex justify-center py-16",
                        SpinnerIcon { class: "w-7 h-7 animate-spin text-primary".to_string() }
                    }
                } else if let Some(ref game) = listing_opt {
                    {
                        let has_valid_dev_pubkey =
                            PublicKey::from_hex(&game.developer_pubkey).is_ok();
                        let dev_profile = if has_valid_dev_pubkey {
                            profiles::get_cached_profile_tracked(&game.developer_pubkey)
                        } else {
                            None
                        };
                        let dev_name = dev_profile
                            .as_ref()
                            .map(|p| p.get_display_name())
                            .or_else(|| game.developer_label.clone())
                            .unwrap_or_else(|| {
                                if has_valid_dev_pubkey {
                                    format_npub_short(&game.developer_pubkey)
                                } else {
                                    "Community Game".to_string()
                                }
                            });
                        let dev_pic = dev_profile.as_ref().and_then(|p| p.picture.clone());
                        let dev_lud16 = dev_profile.as_ref().and_then(|p| p.lud16.clone());
                        let dev_lud06 = dev_profile.as_ref().and_then(|p| p.lud06.clone());
                        let endorsements = get_endorsement_count(&game.coordinate);
                        let scores = get_scores_for_game(&game.coordinate);
                        let play_target = game.play_target();
                        let cover = game.banner.clone().or_else(|| game.picture.clone());
                        let game_for_endorse = game.clone();
                        let game_for_comment = game.clone();
                        #[cfg(feature = "ai_chat")]
                        let game_for_ai = game.clone();

                        rsx! {
                            // Hero Card
                            section { class: "rounded-2xl border border-border bg-card overflow-hidden",
                                if let Some(ref banner_url) = cover {
                                    div { class: "h-48 sm:h-60 bg-muted overflow-hidden",
                                        ResilientImage {
                                            url: banner_url.clone(),
                                            alt: game.name.clone(),
                                            class: "w-full h-full object-cover".to_string(),
                                        }
                                    }
                                } else {
                                    div { class: "h-32 bg-gradient-to-r from-violet-500/15 via-card to-cyan-500/15 flex items-center justify-center",
                                        GamepadIcon { class: "w-12 h-12 text-muted-foreground/45".to_string() }
                                    }
                                }

                                div { class: "p-5 space-y-4",
                                    div { class: "flex flex-col sm:flex-row sm:items-start justify-between gap-4",
                                        div { class: "space-y-2 min-w-0",
                                            div { class: "flex items-center gap-2 flex-wrap",
                                                h2 { class: "text-xl sm:text-2xl font-bold text-foreground", "{game.name}" }
                                                if game.nsite_address.is_some() {
                                                    span { class: "inline-flex items-center gap-1 px-2.5 py-0.5 rounded-full text-[11px] font-semibold bg-cyan-500/15 text-cyan-600 dark:text-cyan-400",
                                                        SparklesIcon { class: "w-3 h-3".to_string() }
                                                        "In-App Napplet"
                                                    }
                                                }
                                            }
                                            if has_valid_dev_pubkey {
                                                AuthorHeader {
                                                    pubkey: game.developer_pubkey.clone(),
                                                    name: dev_name.clone(),
                                                    picture: dev_pic.clone(),
                                                    avatar_class: "w-7 h-7 rounded-full".to_string(),
                                                    subtitle: Some(rsx! {
                                                        span { class: "text-[11px] text-muted-foreground", "Developer" }
                                                    }),
                                                }
                                            } else if let Some(ref dev_label) = game.developer_label {
                                                p { class: "text-xs text-muted-foreground",
                                                    "Developer: {dev_label}"
                                                }
                                            }
                                            if let Some(ref about) = game.about {
                                                p { class: "text-sm text-muted-foreground leading-relaxed max-w-2xl",
                                                    "{about}"
                                                }
                                            }
                                            if !game.genres.is_empty() {
                                                div { class: "flex items-center gap-1.5 flex-wrap pt-1",
                                                    for g in &game.genres {
                                                        span {
                                                            key: "dgenre-{g}",
                                                            class: "px-2.5 py-0.5 rounded-full text-xs font-medium bg-muted text-muted-foreground",
                                                            "{g}"
                                                        }
                                                    }
                                                }
                                            }
                                        }

                                        // Primary Launch + Pin Actions
                                        div { class: "flex flex-wrap items-center gap-2 shrink-0",
                                            match play_target {
                                                Some(GamePlayTarget::InAppNsite(addr)) => rsx! {
                                                    Link {
                                                        to: Route::SiteBrowser { address: addr.clone() },
                                                        class: "inline-flex items-center gap-2 px-4 py-2 rounded-xl bg-primary text-primary-foreground text-sm font-semibold hover:bg-primary/90 transition",
                                                        PlayIcon { class: "w-4 h-4".to_string() }
                                                        "Play in App"
                                                    }
                                                    PinGameFastPassButton { nsite_address: addr }
                                                },
                                                Some(GamePlayTarget::ExternalWeb(url)) => rsx! {
                                                    a {
                                                        href: "{url}",
                                                        target: "_blank",
                                                        rel: "noopener noreferrer",
                                                        class: "inline-flex items-center gap-2 px-4 py-2 rounded-xl bg-primary text-primary-foreground text-sm font-semibold hover:bg-primary/90 transition",
                                                        ExternalLinkIcon { class: "w-4 h-4".to_string() }
                                                        "Play Game"
                                                    }
                                                },
                                                _ => rsx! {},
                                            }
                                        }
                                    }

                                    // Secondary actions row: Endorse, Zap Developer, Ask AI, Star Ratings
                                    div { class: "pt-3 border-t border-border/60 flex flex-wrap items-center justify-between gap-3",
                                        div { class: "flex flex-wrap items-center gap-2",
                                            button {
                                                r#type: "button",
                                                disabled: !has_signer || *endorsing.read(),
                                                class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground disabled:opacity-50 transition cursor-pointer",
                                                onclick: move |_| {
                                                    let target_game = game_for_endorse.clone();
                                                    endorsing.set(true);
                                                    spawn(async move {
                                                        match endorse_game(&target_game).await {
                                                            Ok(()) => {
                                                                toast.success(
                                                                    format!("Endorsed {}", target_game.name),
                                                                    ToastOptions::new().duration(Duration::from_secs(2)),
                                                                );
                                                            }
                                                            Err(e) => {
                                                                toast.error(
                                                                    format!("Endorsement failed: {e}"),
                                                                    ToastOptions::new().duration(Duration::from_secs(3)),
                                                                );
                                                            }
                                                        }
                                                        endorsing.set(false);
                                                    });
                                                },
                                                StarIcon { class: "w-3.5 h-3.5 text-amber-500".to_string() }
                                                "Endorse ({endorsements})"
                                            }

                                            if has_valid_dev_pubkey {
                                                button {
                                                    r#type: "button",
                                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-amber-500/30 bg-amber-500/10 text-amber-600 dark:text-amber-400 hover:bg-amber-500/15 text-xs font-semibold transition cursor-pointer",
                                                    onclick: move |_| show_zap_modal.set(true),
                                                    ZapIcon { class: "w-3.5 h-3.5".to_string() }
                                                    "Zap Developer"
                                                }
                                            }

                                            {
                                                #[cfg(feature = "ai_chat")]
                                                {
                                                    rsx! {
                                                        button {
                                                            r#type: "button",
                                                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                                            onclick: move |_| {
                                                                let g = game_for_ai.clone();
                                                                crate::stores::ui::ai_chat_seed_store::open_quick_ai(
                                                                    crate::stores::ui::ai_chat_seed_store::AiContextPayload {
                                                                        kind: crate::stores::ui::ai_chat_seed_store::AiContextKind::Game,
                                                                        title: g.name.clone(),
                                                                        subtitle: Some(g.genres.join(", ")),
                                                                        excerpt: g.about.clone().unwrap_or_default(),
                                                                        system_context: format!(
                                                                            "Nostr game listing: {} (genres: {}, coordinate: {}). About: {}",
                                                                            g.name,
                                                                            g.genres.join(", "),
                                                                            g.coordinate,
                                                                            g.about.as_deref().unwrap_or("No description")
                                                                        ),
                                                                        source_route: Some(Route::GameDetail { naddr: g.naddr.clone() }),
                                                                        suggested_prompts: vec![
                                                                            crate::stores::ui::ai_chat_seed_store::AiQuickPrompt::new(
                                                                                "Tips & Strategy",
                                                                                "Share strategy tips and high-score techniques for this type of game.",
                                                                            ),
                                                                            crate::stores::ui::ai_chat_seed_store::AiQuickPrompt::new(
                                                                                "Similar Nostr Games",
                                                                                "What similar indie or arcade games match these genres?",
                                                                            ),
                                                                        ],
                                                                        auto_prompt: None,
                                                                    },
                                                                );
                                                            },
                                                            SparklesIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                                                            "Ask AI"
                                                        }
                                                    }
                                                }
                                                #[cfg(not(feature = "ai_chat"))]
                                                {
                                                    rsx! {}
                                                }
                                            }
                                        }

                                        EntityRatingSummary {
                                            mark: RatingMark::Games,
                                            target: game.coordinate.clone(),
                                            target_title: Some(game.name.clone()),
                                            target_event_id: (!game.event_id.is_empty()).then(|| game.event_id.clone()),
                                            target_kind: Some(KIND_GAME_LISTING),
                                            target_author_pubkey: has_valid_dev_pubkey.then(|| game.developer_pubkey.clone()),
                                        }
                                    }
                                }
                            }

                            // Per-Game Verified Leaderboard
                            LeaderboardTable {
                                scores,
                                show_game_column: false,
                                max_rows: 50,
                                direction: game.score_direction,
                            }

                            // Ratings & Reviews (`kind 34259`)
                            section { class: "rounded-2xl border border-border bg-card p-5 space-y-3",
                                h3 { class: "text-sm font-semibold text-foreground", "Player Ratings & Reviews" }
                                EntityRatingsList {
                                    mark: RatingMark::Games,
                                    target: game.coordinate.clone(),
                                }
                            }

                            // Community Comments (NIP-22 `kind 1111`)
                            section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                                h3 { class: "text-sm font-semibold text-foreground",
                                    "Community Comments ({comments.read().len()})"
                                }

                                if has_signer {
                                    div { class: "space-y-2",
                                        textarea {
                                            rows: 2,
                                            value: "{comment_draft}",
                                            oninput: move |e| comment_draft.set(e.value()),
                                            placeholder: "Share tips, high-score strategies, or feedback...",
                                            class: "w-full rounded-xl border border-border bg-background px-3 py-2 text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40 resize-none",
                                        }
                                        div { class: "flex justify-end",
                                            button {
                                                r#type: "button",
                                                disabled: comment_draft.read().trim().is_empty() || *posting_comment.read(),
                                                class: "px-3.5 py-1.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                                                onclick: move |_| {
                                                    let body = comment_draft.read().trim().to_string();
                                                    if body.is_empty() {
                                                        return;
                                                    }
                                                    let g = game_for_comment.clone();
                                                    posting_comment.set(true);
                                                    spawn(async move {
                                                        let kind_str = KIND_GAME_LISTING.to_string();
                                                        let mut tags = vec![
                                                            Tag::custom("A", vec![g.coordinate.clone()]),
                                                            Tag::custom("a", vec![g.coordinate.clone()]),
                                                            Tag::custom("K", vec![kind_str.clone()]),
                                                            Tag::custom("k", vec![kind_str]),
                                                        ];
                                                        if PublicKey::from_hex(&g.developer_pubkey).is_ok() {
                                                            tags.push(Tag::custom("P", vec![g.developer_pubkey.clone()]));
                                                            tags.push(Tag::custom("p", vec![g.developer_pubkey.clone()]));
                                                        }
                                                        let builder = EventBuilder::new(Kind::Custom(1111), body).tags(tags);
                                                        match enqueue_builder_to_relays_and_outbox(
                                                            builder,
                                                            QueueEventType::Other("GameComment".to_string()),
                                                            &[GAMES_GAMESTR.to_string()],
                                                        )
                                                        .await
                                                        {
                                                            Ok(ev) => {
                                                                comment_draft.set(String::new());
                                                                let mut next = comments.peek().clone();
                                                                next.insert(0, ev);
                                                                comments.set(next);
                                                            }
                                                            Err(e) => {
                                                                toast.error(
                                                                    format!("Comment failed: {e}"),
                                                                    ToastOptions::new().duration(Duration::from_secs(3)),
                                                                );
                                                            }
                                                        }
                                                        posting_comment.set(false);
                                                    });
                                                },
                                                if *posting_comment.read() { "Posting..." } else { "Post Comment" }
                                            }
                                        }
                                    }
                                }

                                if comments.read().is_empty() {
                                    p { class: "text-xs text-muted-foreground", "No comments yet." }
                                } else {
                                    div { class: "space-y-3",
                                        for c in comments.read().iter() {
                                            {
                                                let author_hex = c.pubkey.to_hex();
                                                let prof = profiles::get_cached_profile_tracked(&author_hex);
                                                let author_name = prof
                                                    .as_ref()
                                                    .map(|p| p.get_display_name())
                                                    .unwrap_or_else(|| format_npub_short(&author_hex));
                                                let author_pic = prof.and_then(|p| p.picture);
                                                let rel = format_relative_time_or(c.created_at.as_secs(), "just now");
                                                rsx! {
                                                    div {
                                                        key: "gcomment-{c.id}",
                                                        class: "p-3.5 rounded-xl border border-border/70 bg-background/60 space-y-2",
                                                        AuthorHeader {
                                                            pubkey: author_hex,
                                                            name: author_name,
                                                            picture: author_pic,
                                                            avatar_class: "w-7 h-7 rounded-full".to_string(),
                                                            subtitle: Some(rsx! {
                                                                span { class: "text-[11px] text-muted-foreground", "{rel}" }
                                                            }),
                                                        }
                                                        p { class: "text-sm text-foreground/90 whitespace-pre-wrap break-words",
                                                            "{c.content}"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            if *show_zap_modal.read() && has_valid_dev_pubkey {
                                ZapModal {
                                    recipient_pubkey: game.developer_pubkey.clone(),
                                    recipient_name: dev_name,
                                    lud16: dev_lud16,
                                    lud06: dev_lud06,
                                    event_id: (!game.event_id.is_empty()).then(|| game.event_id.clone()),
                                    on_close: move |_| show_zap_modal.set(false),
                                }
                            }
                        }
                    }
                } else {
                    div { class: "rounded-2xl border border-border bg-card p-10 text-center space-y-3",
                        GamepadIcon { class: "w-9 h-9 text-muted-foreground/50 mx-auto".to_string() }
                        h2 { class: "text-base font-semibold text-foreground", "Game not found" }
                        p { class: "text-xs text-muted-foreground",
                            "Could not find a NIP-89 game listing or NIP-5D game napplet for this address."
                        }
                        Link {
                            to: Route::GamesHub {},
                            class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold",
                            "Back to Games Directory"
                        }
                    }
                }
            }
        }
    }
}
