use crate::components::{
    ClientInitializing, LoadMoreNotice, NewItemsNotice, ZapGoalCard, ZapModal,
};
use crate::hooks::{
    calculate_multi_hash, use_new_feed_items_typed, use_paginated_feed, use_unsaved_changes,
    FeedPage, LiveSubscriptionFilter, Paint,
};
use crate::routes::Route;
use crate::stores::nostr_client::{self, get_client};
use crate::stores::profiles;
use crate::stores::zap_goals_store::{
    self, fetch_global_goals, fetch_goal_progress_batch, fetch_goals_for_authors,
    fetch_project_goals, publish_zap_goal_tracked, ZapGoal, ZapGoalProgress, ZapGoalsFeedType,
};
use chrono::{Local, TimeZone, Utc};
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostr::key::PublicKey;
use std::collections::HashSet;
use url::Url;
use crate::hooks::use_stale_guard::use_stale_guard;

const PAGE_SIZE: usize = 20;
const PROJECT_PIN_LIMIT: usize = 6;

fn sort_progress(items: &mut [ZapGoalProgress]) {
    items.sort_by(|left, right| {
        right
            .goal
            .is_project_goal
            .cmp(&left.goal.is_project_goal)
            .then_with(|| {
                left.goal
                    .closed_at
                    .unwrap_or(u64::MAX)
                    .cmp(&right.goal.closed_at.unwrap_or(u64::MAX))
            })
            .then_with(|| right.goal.created_at.cmp(&left.goal.created_at))
    });
}

async fn fetch_feed_page(
    feed_type: ZapGoalsFeedType,
    until: Option<u64>,
) -> Result<(Vec<ZapGoal>, Option<String>), String> {
    match feed_type {
        ZapGoalsFeedType::Following => {
            let Some(pubkey) = crate::stores::auth_store::get_pubkey() else {
                return Ok((
                    Vec::new(),
                    Some("Sign in to browse zap goals from people you follow.".to_string()),
                ));
            };

            let contacts = nostr_client::fetch_contacts(pubkey).await?;
            let authors: Vec<PublicKey> = contacts
                .into_iter()
                .filter_map(|contact| PublicKey::parse(&contact).ok())
                .collect();
            if authors.is_empty() {
                return Ok((
                    Vec::new(),
                    Some(
                        "Your following feed is empty. Follow a few people or switch to Global."
                            .to_string(),
                    ),
                ));
            }

            let goals = fetch_goals_for_authors(authors, PAGE_SIZE, until).await?;
            let message = if goals.is_empty() {
                Some("People you follow have not published active zap goals yet.".to_string())
            } else {
                None
            };
            Ok((goals, message))
        }
        ZapGoalsFeedType::Global => {
            let goals = fetch_global_goals(PAGE_SIZE, until).await?;
            let message = if goals.is_empty() {
                Some("No active zap goals found on your current relays.".to_string())
            } else {
                None
            };
            Ok((goals, message))
        }
    }
}

async fn enrich_progress(goals: Vec<ZapGoal>) -> Result<Vec<ZapGoalProgress>, String> {
    if goals.is_empty() {
        return Ok(Vec::new());
    }

    let author_pubkeys: Vec<String> = goals
        .iter()
        .map(|goal| goal.author_pubkey.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    profiles::prefetch_profiles(author_pubkeys).await;

    let progress = fetch_goal_progress_batch(&goals).await?;
    let contributor_pubkeys: Vec<String> = progress
        .iter()
        .flat_map(|item| {
            item.recent_contributors
                .iter()
                .map(|contributor| contributor.pubkey.clone())
        })
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    profiles::prefetch_profiles(contributor_pubkeys).await;

    Ok(progress)
}

#[component]
pub fn ZapGoalsHome() -> Element {
    let toast = consume_toast();
    let navigator = use_navigator();
    let default_feed = if crate::stores::auth_store::get_pubkey().is_some() {
        ZapGoalsFeedType::Following
    } else {
        ZapGoalsFeedType::Global
    };
    let mut feed_type = use_signal(|| default_feed);
    let mut search_query = use_signal(String::new);
    let empty_message = use_signal(|| None::<String>);
    let mut selected_goal = use_signal(|| None::<ZapGoalProgress>);
    let mut open_goal_request = use_signal(|| 0u32);

    // The goals of the chosen feed, their progress beside them. The first
    // page leads with the pinned project goals; the next starts at the
    // oldest goal of the page before it.
    let current_feed = *feed_type.read();
    let feed = use_paginated_feed(
        current_feed,
        || true,
        move |current: ZapGoalsFeedType, until: Option<u64>, paint: Paint<ZapGoalProgress>| {
            let mut empty_message = empty_message;
            async move {
                let first = until.is_none();
                if first {
                    paint.if_current(|| empty_message.set(None));
                }
                let mut goals = if first {
                    fetch_project_goals(PROJECT_PIN_LIMIT)
                        .await
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                let (page, message) = fetch_feed_page(current, until).await?;
                let next = page
                    .iter()
                    .map(|goal| goal.created_at)
                    .min()
                    .map(|ts| ts.saturating_sub(1));
                let more = page.len() >= PAGE_SIZE;
                goals.extend(page);
                zap_goals_store::dedupe_goals(&mut goals);
                let mut progress = enrich_progress(goals).await?;
                sort_progress(&mut progress);
                if first {
                    paint.if_current(|| empty_message.set(message));
                }
                Ok(FeedPage::ending_at(progress, |_: &ZapGoalProgress| 0, Some(more)).with_next(next))
            }
        },
        |progress: &ZapGoalProgress| progress.goal.event_id.clone(),
    );
    let new_items = use_new_feed_items_typed(
        &feed,
        Some(LiveSubscriptionFilter::Global(
            nostr::filter::Filter::new().kind(nostr::event::Kind::from(9041)),
        )),
        current_feed,
        |progress: &ZapGoalProgress| progress.goal.event_id.clone(),
        |event: &nostr::event::Event| event.id.to_hex(),
        move |event: &nostr::event::Event| {
            event.kind == nostr::event::Kind::from(9041)
                && (*feed_type.peek() == ZapGoalsFeedType::Global
                    || nostr_client::is_following_cached(&event.pubkey.to_hex()))
        },
    );
    let refresh = feed.refresh;
    let retry_load_more = feed.retry_load_more;
    // The list as shown: project goals first, then the open ones, newest first.
    let goals = use_memo(move || {
        let mut shown = feed.items.read().clone();
        sort_progress(&mut shown);
        shown
    });
    let loading = feed.loading;
    let pagination_loading = feed.loading_more;
    let ready = feed.ready;
    let settled = feed.settled;
    let has_more = feed.has_more;
    let error_message = feed.error;
    let load_more_error = feed.load_more_error;
    let sentinel_id = feed.sentinel_id.clone();

    let filtered_goals =
        zap_goals_store::filter_goals_by_query(&goals.read(), &search_query.read());

    let mut open_goal_modal = {
        move |goal: ZapGoalProgress| {
            let goal_clone = goal.clone();
            let request_token = open_goal_request.peek().wrapping_add(1);
            open_goal_request.set(request_token);
            spawn(async move {
                if goal_clone.goal.is_project_goal {
                    if *open_goal_request.peek() != request_token {
                        return;
                    }
                    selected_goal.set(Some(goal_clone));
                    return;
                }

                if let Some(profile) = profiles::get_cached_profile_tracked(&goal_clone.goal.author_pubkey)
                    && (profile.lud16.is_some() || profile.lud06.is_some()) {
                        if *open_goal_request.peek() != request_token {
                            return;
                        }
                        selected_goal.set(Some(goal_clone));
                        return;
                    }

                match profiles::fetch_profile(goal_clone.goal.author_pubkey.clone()).await {
                    Ok(profile) => {
                        if *open_goal_request.peek() != request_token {
                            return;
                        }
                        if profile.lud16.is_some() || profile.lud06.is_some() {
                            selected_goal.set(Some(goal_clone));
                        } else {
                            toast.error(
                                "This author has not configured a Lightning address.".to_string(),
                                ToastOptions::new(),
                            );
                        }
                    }
                    Err(error) => {
                        if *open_goal_request.peek() != request_token {
                            return;
                        }
                        toast.error(
                            format!("Could not load author profile: {error}"),
                            ToastOptions::new(),
                        );
                    }
                }
            });
        }
    };

    rsx! {
        if !*ready.read() {
            ClientInitializing {}
        } else {
            div { class: "min-h-screen",
                div { class: "sticky top-0 z-20 border-b border-border bg-background/90 backdrop-blur-sm",
                    div { class: "mx-auto max-w-5xl px-4 py-4",
                        div { class: "flex flex-wrap items-center justify-between gap-3",
                            div {
                                h1 { class: "flex items-center gap-2 text-2xl font-bold text-foreground",
                                    crate::components::icons::ZapIcon { class: "h-6 w-6 text-sky-500".to_string() }
                                    "Zap Goals"
                                }
                                p { class: "mt-1 text-sm text-muted-foreground",
                                    "Fund people and projects on Nostr with transparent progress tracking."
                                }
                            }
                            div { class: "flex flex-wrap items-center gap-2",
                                button {
                                    class: "rounded-lg border border-border px-3 py-2 text-sm transition hover:bg-accent",
                                    onclick: move |_| {
                                        refresh.call(());
                                    },
                                    "Refresh"
                                }
                                crate::components::FeedTypeDropdown {
                                    selected: *feed_type.read(),
                                    align: crate::components::MenuAlign::Right,
                                    trigger_class: "rounded-lg border border-border bg-background px-3 py-2 text-sm font-medium flex items-center gap-2 hover:bg-accent transition cursor-pointer".to_string(),
                                    options: vec![
                                        crate::components::FeedTypeOption::new(
                                            ZapGoalsFeedType::Following,
                                            ZapGoalsFeedType::Following.label(),
                                        ),
                                        crate::components::FeedTypeOption::new(
                                            ZapGoalsFeedType::Global,
                                            ZapGoalsFeedType::Global.label(),
                                        ),
                                    ],
                                    on_select: move |next: ZapGoalsFeedType| feed_type.set(next),
                                }
                            }
                        }
                        div { class: "mt-3",
                            input {
                                class: "w-full rounded-xl border border-border bg-background px-4 py-2.5 text-sm focus:outline-hidden focus:ring-2 focus:ring-primary",
                                r#type: "text",
                                placeholder: "Search goal summaries, descriptions, or authors...",
                                value: "{search_query}",
                                oninput: move |evt| search_query.set(evt.value()),
                            }
                        }
                    }
                }

                div { class: "mx-auto max-w-5xl px-4 py-6",
                    NewItemsNotice {
                        count: *new_items.count.read(),
                        singular: "zap goal",
                        plural: "zap goals",
                        sticky_top_class: None,
                        on_show: move |_| new_items.show.call(()),
                    }
                    if let Some(error) = error_message.read().as_ref() {
                        div { class: "mb-4 rounded-xl border border-destructive/30 bg-destructive/10 p-4 text-sm text-destructive",
                            "{error}"
                        }
                    }

                    if *loading.read() || (!*settled.read() && error_message.read().is_none() && filtered_goals.is_empty()) {
                        div { class: "space-y-4",
                            for idx in 0..3 {
                                div { key: "goal-skeleton-{idx}", class: "rounded-2xl border border-border bg-card p-4 animate-pulse",
                                    div { class: "mb-4 h-6 w-40 rounded bg-muted" }
                                    div { class: "mb-2 h-4 w-full rounded bg-muted" }
                                    div { class: "mb-2 h-4 w-3/4 rounded bg-muted" }
                                    div { class: "mt-4 h-3 w-full rounded bg-muted" }
                                }
                            }
                        }
                    } else if filtered_goals.is_empty() {
                        div { class: "rounded-2xl border border-dashed border-border bg-card px-6 py-12 text-center",
                            h2 { class: "text-lg font-semibold text-foreground", "No zap goals to show" }
                            p { class: "mt-2 text-sm text-muted-foreground",
                                "{empty_message.read().clone().unwrap_or_else(|| \"Try switching feeds or publish the first goal.\".to_string())}"
                            }
                            if *crate::stores::nostr_client::HAS_SIGNER.read() {
                                button {
                                    class: "mt-5 rounded-lg bg-primary px-4 py-2 text-sm font-medium text-primary-foreground transition hover:bg-primary/90",
                                    onclick: move |_| {
                                        navigator.push(Route::ZapGoalsNew {});
                                    },
                                    "Create your first zap goal"
                                }
                            }
                        }
                    } else {
                        div { class: "space-y-4",
                            for goal in filtered_goals.iter().cloned() {
                                {
                                    let goal_for_click = goal.clone();
                                    rsx! {
                                        ZapGoalCard {
                                            key: "{goal.goal.event_id}",
                                            progress: goal,
                                            on_contribute: move |_| open_goal_modal(goal_for_click.clone()),
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if load_more_error.read().is_some() {
                        LoadMoreNotice {
                            on_retry: move |_| retry_load_more.call(()),
                        }
                    }

                    if *has_more.read() {
                        div {
                            id: "{sentinel_id}",
                            class: "py-8 text-center text-sm text-muted-foreground",
                            if *pagination_loading.read() {
                                "Loading more goals…"
                            }
                        }
                    }
                }

                if let Some(goal) = selected_goal.read().clone() {
                    {
                        let project_profile = profiles::get_cached_profile_tracked(&goal.goal.author_pubkey);
                        let recipient_name = if goal.goal.is_project_goal {
                            "nostr.blue".to_string()
                        } else {
                            project_profile
                                .as_ref()
                                .map(|profile| profile.get_display_name())
                                .unwrap_or_else(|| crate::utils::format::truncate_pubkey(&goal.goal.author_pubkey))
                        };
                        let lud16 = if goal.goal.is_project_goal {
                            Some(zap_goals_store::PROJECT_DONATION_LUD16.to_string())
                        } else {
                            project_profile.as_ref().and_then(|profile| profile.lud16.clone())
                        };
                        let lud06 = if goal.goal.is_project_goal {
                            None
                        } else {
                            project_profile.as_ref().and_then(|profile| profile.lud06.clone())
                        };
                        rsx! {
                            ZapModal {
                                recipient_pubkey: if goal.goal.is_project_goal {
                                    PublicKey::parse(zap_goals_store::PROJECT_DONATION_NPUB)
                                        .expect("PROJECT_DONATION_NPUB must be a valid pubkey")
                                        .to_hex()
                                } else {
                                    goal.goal.author_pubkey.clone()
                                },
                                recipient_name,
                                lud16,
                                lud06,
                                event_id: Some(goal.goal.event_id.clone()),
                                initial_amount: Some(21),
                                relay_hints: Some(goal.goal.relays.clone()),
                                on_close: move |_| {
                                    selected_goal.set(None);
                                    refresh.call(());
                                },
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
pub fn ZapGoalsNew() -> Element {
    let navigator = use_navigator();
    let toast = consume_toast();
    let signed_in = *crate::stores::nostr_client::HAS_SIGNER.read();
    let client_initialized = *crate::stores::nostr_client::CLIENT_INITIALIZED.read();
    let mut amount_sats = use_signal(|| "21000".to_string());
    let mut summary = use_signal(String::new);
    let mut content = use_signal(String::new);
    let mut image = use_signal(String::new);
    let mut goal_url = use_signal(String::new);
    let mut closed_at = use_signal(String::new);
    let mut relays_text = use_signal(String::new);
    let mut relays_prefilled = use_signal(|| false);
    let relays_prefill_generation = use_stale_guard();
    let mut publishing = use_signal(|| false);
    let mut error_message = use_signal(|| None::<String>);
    let content_hash = use_memo(move || {
        calculate_multi_hash(&[
            &amount_sats.read(),
            &summary.read(),
            &content.read(),
            &image.read(),
            &goal_url.read(),
            &closed_at.read(),
            &relays_text.read(),
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);

    use_effect(move || {
        let initialized = *crate::stores::nostr_client::CLIENT_INITIALIZED.read();
        if !initialized || *relays_prefilled.read() {
            return;
        }
        let generation = relays_prefill_generation.bump();
        spawn(async move {
            let relay_lines = if let Some(client) = get_client() {
                client
                    .relays()
                    .await
                    .into_keys()
                    .take(8)
                    .map(|relay| relay.to_string())
                    .collect::<Vec<_>>()
                    .join("\n")
            } else {
                String::new()
            };
            if relays_prefill_generation.current() != generation
                || *relays_prefilled.peek()
                || !relays_text.peek().is_empty()
                || relay_lines.is_empty()
            {
                return;
            }
            let was_clean = !*unsaved.is_dirty.peek();
            relays_text.set(relay_lines);
            relays_prefilled.set(true);
            if was_clean {
                unsaved.mark_saved(*content_hash.read());
            }
        });
    });

    let handle_publish = move |_| {
        let amount_value = amount_sats.read().trim().parse::<u64>();
        let summary_value = summary.read().trim().to_string();
        let content_value = content.read().trim().to_string();
        let image_value = image.read().trim().to_string();
        let url_value = goal_url.read().trim().to_string();
        let closed_at_value = closed_at.read().trim().to_string();
        let relays_value = relays_text.read().clone();

        let amount_value = match amount_value {
            Ok(amount) if amount > 0 => amount,
            _ => {
                error_message.set(Some("Enter a valid target amount in sats.".to_string()));
                return;
            }
        };
        if content_value.is_empty() {
            error_message.set(Some("Add a description for your zap goal.".to_string()));
            return;
        }

        let relays: Vec<String> = relays_value
            .split(|ch: char| ch == '\n' || ch == ',' || ch.is_whitespace())
            .map(str::trim)
            .filter_map(|relay| {
                let parsed = Url::parse(relay).ok()?;
                matches!(parsed.scheme(), "ws" | "wss")
                    .then_some(parsed.host_str().is_some())
                    .filter(|valid| *valid)
                    .map(|_| parsed.to_string())
            })
            .collect();
        if relays.is_empty() {
            error_message.set(Some("Add at least one valid relay URL.".to_string()));
            return;
        }

        let close_timestamp = if closed_at_value.is_empty() {
            None
        } else {
            match chrono::NaiveDateTime::parse_from_str(&closed_at_value, "%Y-%m-%dT%H:%M") {
                Ok(value) => {
                    let Some(local_dt) = Local.from_local_datetime(&value).earliest() else {
                        error_message.set(Some("Use a valid close date/time.".to_string()));
                        return;
                    };
                    let timestamp = local_dt.with_timezone(&Utc).timestamp();
                    if timestamp <= Utc::now().timestamp()
                        || !(0..=253_402_300_799).contains(&timestamp)
                    {
                        error_message.set(Some("Use a valid close date/time.".to_string()));
                        return;
                    }
                    Some(timestamp as u64)
                }
                Err(_) => {
                    error_message.set(Some("Use a valid close date/time.".to_string()));
                    return;
                }
            }
        };

        error_message.set(None);
        publishing.set(true);
        spawn(async move {
            match publish_zap_goal_tracked(
                amount_value,
                if summary_value.is_empty() {
                    None
                } else {
                    Some(summary_value)
                },
                content_value,
                if image_value.is_empty() {
                    None
                } else {
                    Some(image_value)
                },
                close_timestamp,
                relays,
                if url_value.is_empty() {
                    None
                } else {
                    Some(url_value)
                },
            )
            .await
            {
                Ok(result) => {
                    if result.success_count() > 0 {
                        unsaved.mark_saved(*content_hash.peek());
                        toast.success(
                            format!(
                                "Zap goal published to {}/{} relays",
                                result.success_count(),
                                result.total_attempted()
                            ),
                            ToastOptions::new(),
                        );
                        navigator.push(Route::ZapGoalsHome {});
                    } else {
                        toast.error(
                            format!(
                                "Failed to publish to any relays (0/{})",
                                result.total_attempted()
                            ),
                            ToastOptions::new(),
                        );
                        publishing.set(false);
                    }
                }
                Err(error) => {
                    error_message.set(Some(error));
                    publishing.set(false);
                }
            }
        });
    };

    let can_publish = !*publishing.read()
        && amount_sats.read().trim().parse::<u64>().is_ok_and(|v| v > 0)
        && !content.read().trim().is_empty()
        && signed_in
        && client_initialized;

    rsx! {
        crate::components::ComposerShell {
            action: Some(crate::stores::create_menu_store::CreateAction::ZapGoal),
            title: "New Zap Goal".to_string(),
            subtitle: Some("NIP-75 · Kind 9041 · Crowdfunding target".to_string()),
            width: crate::components::ComposerWidth::Standard,
            back_route: Some(Route::ZapGoalsHome {}),
            submit_label: "Publish Goal".to_string(),
            submitting_label: "Publishing…".to_string(),
            can_submit: can_publish,
            is_submitting: *publishing.read(),
            on_submit: handle_publish,
            has_unsaved_changes: *unsaved.is_dirty.read(),
            error: error_message.read().clone(),
            on_dismiss_error: move |_| error_message.set(None),

            crate::components::ComposerCard {
                title: Some("Funding Goal".to_string()),
                div { class: "grid gap-4 md:grid-cols-2",
                    crate::components::ComposerField {
                        label: "Target amount (sats)".to_string(),
                        required: true,
                        div { class: "space-y-2",
                            input {
                                class: "w-full rounded-xl border border-border bg-background px-3.5 py-2.5 text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                r#type: "number",
                                min: "1",
                                value: "{amount_sats}",
                                oninput: move |evt| amount_sats.set(evt.value()),
                            }
                            div { class: "flex flex-wrap gap-1.5",
                                for (sats, lbl) in [
                                    (21_000u64, "21k"),
                                    (100_000, "100k"),
                                    (500_000, "500k"),
                                    (1_000_000, "1M"),
                                ] {
                                    button {
                                        key: "zg-preset-{sats}",
                                        r#type: "button",
                                        class: "px-2.5 py-1 rounded-full text-xs font-medium bg-muted hover:bg-accent border border-border/70 text-foreground transition cursor-pointer",
                                        onclick: move |_| amount_sats.set(sats.to_string()),
                                        "{lbl} sats"
                                    }
                                }
                            }
                        }
                    }
                    crate::components::ComposerField {
                        label: "Summary".to_string(),
                        input {
                            class: "w-full rounded-xl border border-border bg-background px-3.5 py-2.5 text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                            r#type: "text",
                            placeholder: "Monthly development goal",
                            value: "{summary}",
                            oninput: move |evt| summary.set(evt.value()),
                        }
                    }
                }
                crate::components::ComposerField {
                    label: "Description".to_string(),
                    required: true,
                    textarea {
                        class: "min-h-40 w-full rounded-xl border border-border bg-background px-3.5 py-2.5 text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                        placeholder: "Explain what this goal funds and why it matters.",
                        value: "{content}",
                        oninput: move |evt| content.set(evt.value()),
                    }
                }
            }

            crate::components::ComposerCard {
                title: Some("Media, Links & Deadline".to_string()),
                div { class: "grid gap-4 md:grid-cols-2",
                    crate::components::ComposerField {
                        label: "Image URL".to_string(),
                        input {
                            class: "w-full rounded-xl border border-border bg-background px-3.5 py-2.5 text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                            r#type: "url",
                            placeholder: "https://example.com/goal.png",
                            value: "{image}",
                            oninput: move |evt| image.set(evt.value()),
                        }
                    }
                    crate::components::ComposerField {
                        label: "Related URL".to_string(),
                        input {
                            class: "w-full rounded-xl border border-border bg-background px-3.5 py-2.5 text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                            r#type: "url",
                            placeholder: "https://github.com/...",
                            value: "{goal_url}",
                            oninput: move |evt| goal_url.set(evt.value()),
                        }
                    }
                }
                crate::components::ComposerField {
                    label: "Close at (optional)".to_string(),
                    input {
                        class: "w-full rounded-xl border border-border bg-background px-3.5 py-2.5 text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                        r#type: "datetime-local",
                        value: "{closed_at}",
                        oninput: move |evt| closed_at.set(evt.value()),
                    }
                }
            }

            crate::components::ComposerCard {
                title: Some("NIP-75 Zap Tally Relays".to_string()),
                description: Some("Stored in the goal event and queried to aggregate zap receipts.".to_string()),
                textarea {
                    class: "min-h-32 w-full rounded-xl border border-border bg-background px-3.5 py-2.5 font-mono text-xs focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                    placeholder: "One relay per line (wss://…)",
                    value: "{relays_text}",
                    oninput: move |evt| relays_text.set(evt.value()),
                }
            }
        }
    }
}
