//! Bottom-anchored chronological chat timeline with scroll-up pagination,
//! floating "Jump to latest" pill, and date divider headers.

use crate::components::icons::{ChevronDownIcon, MessageCircleIcon};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::platform::timestamp::now_secs;
use dioxus::prelude::*;
#[cfg(feature = "web")]
use wasm_bindgen::prelude::*;

#[cfg(feature = "web")]
#[wasm_bindgen(inline_js = r#"
export function nbChatScrollToBottom(elementId, smooth) {
    const el = document.getElementById(elementId);
    if (!el) return false;
    if (smooth) {
        el.scrollTo({ top: el.scrollHeight, behavior: 'smooth' });
    } else {
        el.scrollTop = el.scrollHeight;
    }
    return true;
}

export function nbChatDistanceFromBottom(elementId) {
    const el = document.getElementById(elementId);
    if (!el) return 0;
    return Math.max(0, el.scrollHeight - el.scrollTop - el.clientHeight);
}

export function nbChatScrollHeight(elementId) {
    const el = document.getElementById(elementId);
    return el ? el.scrollHeight : 0;
}

export function nbChatPreserveScrollOnPrepend(elementId, prevScrollHeight) {
    const el = document.getElementById(elementId);
    if (!el || prevScrollHeight <= 0) return;
    const delta = el.scrollHeight - prevScrollHeight;
    if (delta > 0) {
        el.scrollTop = el.scrollTop + delta;
    }
}
"#)]
extern "C" {
    fn nbChatScrollToBottom(element_id: &str, smooth: bool) -> bool;
    fn nbChatDistanceFromBottom(element_id: &str) -> f64;
    fn nbChatScrollHeight(element_id: &str) -> f64;
    fn nbChatPreserveScrollOnPrepend(element_id: &str, prev_scroll_height: f64);
}

/// Format a unix timestamp (seconds) into a human-friendly chat day divider
/// label ("Today", "Yesterday", or "Mon D, YYYY").
pub fn format_chat_day_label(ts_secs: u64) -> String {
    let today_day = now_secs() / 86_400;
    let msg_day = ts_secs / 86_400;
    if msg_day == today_day {
        return "Today".to_string();
    }
    if msg_day + 1 == today_day {
        return "Yesterday".to_string();
    }
    // Pure civil calendar conversion (Howard Hinnant's algorithm) — zero std::time dependency.
    let z = (msg_day as i64) + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month_name = MONTHS.get((m as usize).saturating_sub(1)).copied().unwrap_or("");
    format!("{month_name} {d}, {year}")
}

/// Centered pill divider separating messages from different calendar days.
#[component]
pub fn ChatDateDivider(label: String) -> Element {
    rsx! {
        div { class: "flex items-center gap-3 py-2 my-1 select-none",
            div { class: "flex-1 h-px bg-border/60" }
            span { class: "px-2.5 py-0.5 rounded-full bg-muted/70 border border-border/50 text-[11px] font-medium text-muted-foreground",
                "{label}"
            }
            div { class: "flex-1 h-px bg-border/60" }
        }
    }
}

/// Bottom-anchored chronological chat scroll container.
///
/// Auto-scrolls to the newest message on first load and whenever the reader is
/// within ~140px of the bottom. When scrolled up, displays a floating "Jump to
/// latest" pill instead of hijacking scroll position.
#[component]
pub fn ChatTimeline(
    /// Stable DOM ID for the scrollable container.
    container_id: String,
    /// Scope key (e.g. channel_id or relay|group_id) that resets initial auto-scroll on room change.
    room_key: String,
    /// Current rendered message count (used to trigger bottom stickiness & unseen indicator).
    message_count: usize,
    /// Optional identifier of the newest (bottom-most) message in the timeline.
    /// When provided, prepending earlier pages (`on_load_older`) keeps `tail_key`
    /// unchanged so `unseen_below` is never falsely incremented and scroll offset
    /// stays anchored.
    #[props(default)]
    tail_key: Option<String>,
    /// Whether initial history is still loading.
    #[props(default = false)]
    loading: bool,
    /// Whether older messages are available above the top of the list.
    #[props(default = false)]
    has_more: bool,
    /// Whether older history is currently being fetched.
    #[props(default = false)]
    loading_more: bool,
    /// Callback to fetch an older page of messages.
    #[props(default)]
    on_load_older: Option<EventHandler<()>>,
    /// Empty-state headline when `message_count == 0` and `!loading`.
    #[props(default = "No messages yet".to_string())]
    empty_title: String,
    /// Empty-state helper subtitle.
    #[props(default = "Be the first to start the conversation.".to_string())]
    empty_subtitle: String,
    /// Optional top status / history boundary banner rendered above messages.
    #[props(default)]
    top_banner: Option<Element>,
    /// Chronological message nodes (oldest at top, newest at bottom).
    children: Element,
) -> Element {
    let mut is_first_load = use_signal(|| true);
    let mut show_jump_pill = use_signal(|| false);
    let mut unseen_below = use_signal(|| 0usize);
    let mut prev_count = use_signal(|| 0usize);
    let mut prev_tail_key: Signal<Option<String>> = use_signal(|| tail_key.clone());
    let mut prepend_scroll_height = use_signal(|| 0.0f64);
    let scroll_guard = use_stale_guard();

    let mut last_room_key = use_signal(|| room_key.clone());

    // Reset stickiness on room switch and auto-scroll when room, container ID,
    // message count, or tail_key changes (ensures switching between rooms that
    // happen to have the same message count still scrolls cleanly to latest,
    // while prepending older history preserves scroll offset without bumping
    // `unseen_below`).
    use_effect(use_reactive(
        (&room_key, &container_id, &message_count, &tail_key),
        move |(rk, cid, count, cur_tail)| {
            let room_changed = *last_room_key.peek() != rk;
            if room_changed {
                last_room_key.set(rk);
                is_first_load.set(true);
                show_jump_pill.set(false);
                unseen_below.set(0);
                prev_count.set(0);
                prev_tail_key.set(None);
                prepend_scroll_height.set(0.0);
                let _ = scroll_guard.bump();
            }
            let prev = *prev_count.peek();
            let prev_tail = prev_tail_key.peek().clone();
            prev_count.set(count);
            prev_tail_key.set(cur_tail.clone());
            if count == 0 {
                return;
            }
            // Prepend detection: count grew while newest message (`tail_key`)
            // remained identical to the prior tail (older messages prepended above).
            let is_prepend = !room_changed
                && count > prev
                && cur_tail.is_some()
                && cur_tail == prev_tail;
            let saved_height = *prepend_scroll_height.peek();
            if is_prepend {
                prepend_scroll_height.set(0.0);
                let stamp = scroll_guard.bump();
                spawn(async move {
                    crate::platform::timer::sleep_ms(20).await;
                    if scroll_guard.is_stale(stamp) {
                        return;
                    }
                    if saved_height > 0.0 {
                        preserve_scroll_on_prepend(&cid, saved_height).await;
                    }
                });
                return;
            }
            let stamp = scroll_guard.bump();
            let was_first = *is_first_load.peek();
            spawn(async move {
                crate::platform::timer::sleep_ms(40).await;
                if scroll_guard.is_stale(stamp) {
                    return;
                }
                let dist = measure_distance_from_bottom(&cid).await;
                if was_first || dist <= 140.0 {
                    scroll_to_bottom(&cid, false).await;
                    if !scroll_guard.is_stale(stamp) {
                        is_first_load.set(false);
                        show_jump_pill.set(false);
                        unseen_below.set(0);
                    }
                } else {
                    show_jump_pill.set(true);
                    if count > prev {
                        let delta = count - prev;
                        unseen_below.with_mut(|n| *n = n.saturating_add(delta));
                    }
                }
            });
        },
    ));

    let cid_for_scroll = container_id.clone();
    let cid_for_jump = container_id.clone();

    rsx! {
        div { class: "relative flex-1 min-h-0 flex flex-col",
            div {
                id: "{container_id}",
                class: "flex-1 min-h-0 overflow-y-auto px-3 sm:px-4 py-3 space-y-1 scrollbar-minimal",
                onscroll: move |_| {
                    let cid = cid_for_scroll.clone();
                    spawn(async move {
                        let dist = measure_distance_from_bottom(&cid).await;
                        let away = dist > 180.0;
                        if *show_jump_pill.peek() != away {
                            show_jump_pill.set(away);
                        }
                        if !away && *unseen_below.peek() > 0 {
                            unseen_below.set(0);
                        }
                    });
                },
                if loading && message_count == 0 {
                    div { class: "space-y-3 py-4",
                        for i in 0..6 {
                            div {
                                key: "chat-skel-{i}",
                                class: "flex items-start gap-3 px-2 py-1.5 animate-pulse",
                                div { class: "w-8 h-8 rounded-full bg-muted shrink-0" }
                                div { class: "flex-1 space-y-2",
                                    div { class: "flex items-center gap-2",
                                        div { class: "h-3 w-24 bg-muted rounded" }
                                        div { class: "h-2.5 w-12 bg-muted/70 rounded" }
                                    }
                                    div { class: "h-3.5 w-3/4 bg-muted/80 rounded" }
                                }
                            }
                        }
                    }
                } else if message_count == 0 {
                    div { class: "flex-1 h-full min-h-[240px] flex flex-col items-center justify-center text-center px-4 py-12",
                        div { class: "w-12 h-12 rounded-2xl bg-muted/70 text-muted-foreground flex items-center justify-center mb-3",
                            MessageCircleIcon { class: "w-6 h-6".to_string() }
                        }
                        p { class: "text-sm font-semibold text-foreground", "{empty_title}" }
                        p { class: "text-xs text-muted-foreground mt-1 max-w-xs", "{empty_subtitle}" }
                    }
                } else {
                    if let Some(banner) = top_banner {
                        {banner}
                    }
                    if has_more {
                        div { class: "flex justify-center pb-3 pt-1",
                            if let Some(handler) = on_load_older {
                                {
                                    let cid_pre = container_id.clone();
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            disabled: loading_more,
                                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full border border-border/70 bg-card hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50",
                                            onclick: move |_| {
                                                let cid = cid_pre.clone();
                                                spawn(async move {
                                                    let h = measure_scroll_height(&cid).await;
                                                    prepend_scroll_height.set(h);
                                                    handler.call(());
                                                });
                                            },
                                            if loading_more {
                                                span { class: "inline-block w-3.5 h-3.5 border-2 border-current border-t-transparent rounded-full animate-spin" }
                                                span { "Loading earlier messages…" }
                                            } else {
                                                span { "Load earlier messages" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    {children}
                }
            }

            // Floating "Jump to latest" pill when scrolled up
            if *show_jump_pill.read() && message_count > 0 {
                div { class: "pointer-events-none absolute inset-x-0 bottom-3 flex justify-center z-10",
                    button {
                        r#type: "button",
                        class: "pointer-events-auto inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full bg-card/95 backdrop-blur-md border border-border shadow-lg text-xs font-medium text-foreground hover:bg-accent transition cursor-pointer",
                        onclick: move |_| {
                            let cid = cid_for_jump.clone();
                            show_jump_pill.set(false);
                            unseen_below.set(0);
                            spawn(async move {
                                scroll_to_bottom(&cid, true).await;
                            });
                        },
                        ChevronDownIcon { class: "w-3.5 h-3.5 text-blue-500".to_string() }
                        if *unseen_below.read() > 0 {
                            span { "{unseen_below} new · Jump to latest" }
                        } else {
                            span { "Jump to latest" }
                        }
                    }
                }
            }
        }
    }
}

async fn measure_distance_from_bottom(element_id: &str) -> f64 {
    #[cfg(feature = "web")]
    {
        nbChatDistanceFromBottom(element_id)
    }
    #[cfg(not(feature = "web"))]
    {
        let escaped = serde_json::to_string(element_id).unwrap_or_else(|_| "\"\"".to_string());
        let script = format!(
            "return (() => {{ const el = document.getElementById({escaped}); if (!el) return 0; return Math.max(0, el.scrollHeight - el.scrollTop - el.clientHeight); }})()"
        );
        document::eval(&script)
            .await
            .ok()
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0)
    }
}

async fn scroll_to_bottom(element_id: &str, smooth: bool) {
    #[cfg(feature = "web")]
    {
        let _ = nbChatScrollToBottom(element_id, smooth);
    }
    #[cfg(not(feature = "web"))]
    {
        let escaped = serde_json::to_string(element_id).unwrap_or_else(|_| "\"\"".to_string());
        let script = if smooth {
            format!(
                "(() => {{ const el = document.getElementById({escaped}); if (el) el.scrollTo({{ top: el.scrollHeight, behavior: 'smooth' }}); }})()"
            )
        } else {
            format!(
                "(() => {{ const el = document.getElementById({escaped}); if (el) el.scrollTop = el.scrollHeight; }})()"
            )
        };
        let _ = document::eval(&script).await;
    }
}

async fn measure_scroll_height(element_id: &str) -> f64 {
    #[cfg(feature = "web")]
    {
        nbChatScrollHeight(element_id)
    }
    #[cfg(not(feature = "web"))]
    {
        let escaped = serde_json::to_string(element_id).unwrap_or_else(|_| "\"\"".to_string());
        let script = format!(
            "return (() => {{ const el = document.getElementById({escaped}); return el ? el.scrollHeight : 0; }})()"
        );
        document::eval(&script)
            .await
            .ok()
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0)
    }
}

async fn preserve_scroll_on_prepend(element_id: &str, prev_height: f64) {
    #[cfg(feature = "web")]
    {
        nbChatPreserveScrollOnPrepend(element_id, prev_height);
    }
    #[cfg(not(feature = "web"))]
    {
        let escaped = serde_json::to_string(element_id).unwrap_or_else(|_| "\"\"".to_string());
        let script = format!(
            "(() => {{ const el = document.getElementById({escaped}); if (!el) return; const d = el.scrollHeight - {prev_height}; if (d > 0) el.scrollTop += d; }})()"
        );
        let _ = document::eval(&script).await;
    }
}
