use crate::components::icons::{
    AlertTriangleIcon, CheckIcon, ClockIcon, CodeBracketIcon, CpuIcon, FileIcon, FileTextIcon,
    GlobeIcon, MapPinIcon, RefreshIcon, SendIcon, SpinnerIcon, TagIcon, TrashIcon, UploadIcon,
    XIcon,
};
use crate::components::toast::show_queued_toast;
use crate::components::composer::{format_future_countdown, format_schedule_local_short};
use crate::components::{
    BlossomServerSelect, ComposerBody, ComposerCard, ComposerDraftBadge, ComposerSegmentedControl,
    ComposerShell, ComposerWidth, DraftDiscardModal, ScheduleTarget, SegmentedOption,
};
use crate::feeds::cache as feed_cache;
use crate::hooks::use_composer_editor::{
    restore_draft_or_empty, use_composer_editor, ComposerConfig, UseComposerEditor,
};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::hooks::{calculate_multi_hash, use_unsaved_changes, PickedFile};
use crate::routes::Route;
use crate::stores::content::{draft_store, note_draft_store};
use crate::stores::create_menu_store::CreateAction;
use crate::stores::media::{blossom_store, imeta};
use crate::stores::{
    auth_store,
    nostr_client::{publish_note_tracked, PublishOptions, HAS_SIGNER},
    publish_queue,
    relay,
};
use crate::utils::format::format_bytes;
use crate::utils::repost::FeedItem;
use crate::utils::time::format_relative_time_ex;
use dioxus::prelude::*;
use nostr::event::Tag;
use nostr::types::Timestamp;
use nostrblue_core::stores::pow_queue::{
    self, PowJobStatus, POW_QUEUE_JOBS,
};
use nostrblue_ui::toast::consume_toast;
use std::sync::Arc;

const POW_DIFFICULTY_PRESETS: &[u8] = &[0, 12, 16, 20, 24];
const GEOHASH_PRECISIONS: &[(usize, &str)] = &[
    (4, "4 · ~39 km"),
    (5, "5 · ~4.9 km"),
    (6, "6 · ~1.2 km"),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ExpirationPreset {
    #[default]
    None,
    OneHour,
    OneDay,
    SevenDays,
    ThirtyDays,
    Custom,
}

impl ExpirationPreset {
    const ALL: &'static [Self] = &[
        Self::None,
        Self::OneHour,
        Self::OneDay,
        Self::SevenDays,
        Self::ThirtyDays,
        Self::Custom,
    ];

    fn as_key(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::OneHour => "1h",
            Self::OneDay => "24h",
            Self::SevenDays => "7d",
            Self::ThirtyDays => "30d",
            Self::Custom => "custom",
        }
    }

    fn from_key(key: &str) -> Self {
        match key {
            "1h" => Self::OneHour,
            "24h" => Self::OneDay,
            "7d" => Self::SevenDays,
            "30d" => Self::ThirtyDays,
            "custom" => Self::Custom,
            _ => Self::None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::OneHour => "1 hour",
            Self::OneDay => "24 hours",
            Self::SevenDays => "7 days",
            Self::ThirtyDays => "30 days",
            Self::Custom => "Custom",
        }
    }

    fn short_badge(self, custom_hours: &str) -> Option<String> {
        match self {
            Self::None => None,
            Self::OneHour => Some("Expires 1h".to_string()),
            Self::OneDay => Some("Expires 24h".to_string()),
            Self::SevenDays => Some("Expires 7d".to_string()),
            Self::ThirtyDays => Some("Expires 30d".to_string()),
            Self::Custom => {
                let hrs = custom_hours.trim();
                if hrs.is_empty() {
                    Some("Expires custom".to_string())
                } else {
                    Some(format!("Expires {hrs}h"))
                }
            }
        }
    }

    fn resolve_expiration_ts(self, now_secs: u64, custom_hours: &str) -> Result<Option<u64>, &'static str> {
        match self {
            Self::None => Ok(None),
            Self::OneHour => Ok(Some(now_secs.saturating_add(3_600))),
            Self::OneDay => Ok(Some(now_secs.saturating_add(86_400))),
            Self::SevenDays => Ok(Some(now_secs.saturating_add(7 * 86_400))),
            Self::ThirtyDays => Ok(Some(now_secs.saturating_add(30 * 86_400))),
            Self::Custom => {
                let hours = custom_hours
                    .trim()
                    .parse::<u64>()
                    .map_err(|_| "Custom expiration must be a whole number of hours (1–8760)")?;
                if !(1..=8_760).contains(&hours) {
                    return Err("Custom expiration must be between 1 and 8760 hours");
                }
                Ok(Some(now_secs.saturating_add(hours.saturating_mul(3_600))))
            }
        }
    }
}

fn build_power_tool_tags(
    subject: &str,
    expiration_preset: ExpirationPreset,
    expiration_custom_hours: &str,
    geohash_raw: &str,
    geohash_precision: usize,
    now_secs: u64,
) -> Result<Vec<Vec<String>>, String> {
    let mut tags: Vec<Vec<String>> = Vec::new();

    let subj = subject.trim();
    if !subj.is_empty() {
        let tag = Tag::custom("subject", [subj.to_string()]);
        tags.push(tag.as_slice().to_vec());
    }

    if let Some(exp_ts) = expiration_preset
        .resolve_expiration_ts(now_secs, expiration_custom_hours)
        .map_err(str::to_string)?
    {
        let tag = Tag::expiration(Timestamp::from(exp_ts));
        tags.push(tag.as_slice().to_vec());
    }

    let geo_clean: String = geohash_raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .take(geohash_precision.clamp(4, 6))
        .collect();
    if !geo_clean.is_empty() {
        let geo_tags = nostrblue_protocol::nip68::geohash_prefix_tags(&geo_clean);
        if geo_tags.is_empty() {
            return Err(
                "Invalid geohash (use base32 characters 0–9 and b–z excluding a, i, l, o)"
                    .to_string(),
            );
        }
        for t in geo_tags {
            tags.push(t.as_slice().to_vec());
        }
    }

    Ok(tags)
}

fn clear_active_cloud_draft_async(draft_id: Option<String>) {
    if let Some(id) = draft_id
        && !id.is_empty()
    {
        crate::platform::spawn::spawn_forever_catch_unwind("clear_cloud_note_draft", async move {
            let _ = draft_store::delete_note_draft_nip37(&id).await;
        });
    }
}

/// Non-blocking live PoW mining queue status bar with hash rate, ETA, Cancel,
/// and instant "Send without PoW" override.
#[component]
fn PowQueueBar() -> Element {
    let jobs = POW_QUEUE_JOBS.read();
    if jobs.is_empty() {
        return rsx! {};
    }
    let snapshot: Vec<pow_queue::PowJobSnapshot> = jobs.iter().take(4).cloned().collect();
    drop(jobs);

    rsx! {
        div { class: "mt-2.5 space-y-1.5",
            for job in snapshot {
                {
                    let job_id_bypass = job.id.clone();
                    let job_id_cancel = job.id.clone();
                    let job_id_dismiss = job.id.clone();
                    let rate = pow_queue::format_hash_rate(job.hashes_per_sec);
                    let eta = pow_queue::format_eta(job.eta_secs);
                    rsx! {
                        div {
                            key: "pow-job-{job.id}",
                            class: "flex flex-wrap items-center justify-between gap-2 px-3 py-2 rounded-xl border border-border bg-card/90 text-xs",
                            div { class: "flex items-center gap-2 min-w-0 flex-1",
                                match &job.status {
                                    PowJobStatus::Mining => rsx! {
                                        SpinnerIcon { class: "w-3.5 h-3.5 text-primary animate-spin shrink-0".to_string() }
                                        div { class: "min-w-0",
                                            p { class: "font-medium text-foreground truncate",
                                                "Mining {job.target_difficulty}-bit PoW · {job.label}"
                                            }
                                            p { class: "text-[11px] text-muted-foreground tabular-nums",
                                                "{job.hashes_computed} hashes · {rate} · ETA {eta}"
                                            }
                                        }
                                    },
                                    PowJobStatus::Signing => rsx! {
                                        SpinnerIcon { class: "w-3.5 h-3.5 text-primary animate-spin shrink-0".to_string() }
                                        span { class: "font-medium text-foreground truncate",
                                            "Signing {job.target_difficulty}-bit mined note…"
                                        }
                                    },
                                    PowJobStatus::Published { .. } => rsx! {
                                        CheckIcon { class: "w-3.5 h-3.5 text-emerald-500 shrink-0".to_string() }
                                        span { class: "font-medium text-foreground truncate",
                                            "Published with {job.target_difficulty}-bit PoW · {job.label}"
                                        }
                                    },
                                    PowJobStatus::PublishedWithoutPow { .. } => rsx! {
                                        CheckIcon { class: "w-3.5 h-3.5 text-emerald-500 shrink-0".to_string() }
                                        span { class: "font-medium text-foreground truncate",
                                            "Sent without PoW · {job.label}"
                                        }
                                    },
                                    PowJobStatus::Cancelled => rsx! {
                                        XIcon { class: "w-3.5 h-3.5 text-muted-foreground shrink-0".to_string() }
                                        span { class: "text-muted-foreground truncate",
                                            "PoW cancelled · {job.label}"
                                        }
                                    },
                                    PowJobStatus::Failed(err) => rsx! {
                                        AlertTriangleIcon { class: "w-3.5 h-3.5 text-destructive shrink-0".to_string() }
                                        span { class: "text-destructive truncate",
                                            "PoW failed: {err}"
                                        }
                                    },
                                }
                            }

                            div { class: "flex items-center gap-1.5 shrink-0",
                                if job.status == PowJobStatus::Mining {
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg bg-primary/12 text-primary hover:bg-primary/20 font-medium transition cursor-pointer",
                                        onclick: move |_| pow_queue::send_without_pow(&job_id_bypass),
                                        SendIcon { class: "w-3 h-3".to_string() }
                                        "Send without PoW"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-2 py-1 rounded-lg bg-destructive/10 text-destructive hover:bg-destructive/20 font-medium transition cursor-pointer",
                                        onclick: move |_| pow_queue::cancel_job(&job_id_cancel),
                                        "Cancel"
                                    }
                                } else if !job.status.is_active() {
                                    button {
                                        r#type: "button",
                                        aria_label: "Dismiss PoW status",
                                        class: "p-1 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                        onclick: move |_| pow_queue::dismiss_job(&job_id_dismiss),
                                        XIcon { class: "w-3.5 h-3.5".to_string() }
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

#[derive(Clone, Copy, PartialEq)]
struct PowerToolsState {
    subject_input: Signal<String>,
    expiration_preset: Signal<ExpirationPreset>,
    expiration_custom_hours: Signal<String>,
    geohash_input: Signal<String>,
    geohash_precision: Signal<usize>,
    geohash_loading: Signal<bool>,
    geohash_error: Signal<Option<String>>,
    pow_difficulty: Signal<u8>,
    show_power_tools: Signal<bool>,
    active_cloud_draft_id: Signal<Option<String>>,
}

impl PowerToolsState {
    fn reset(self) -> Option<String> {
        let mut subject_input = self.subject_input;
        let mut expiration_preset = self.expiration_preset;
        let mut expiration_custom_hours = self.expiration_custom_hours;
        let mut geohash_input = self.geohash_input;
        let mut geohash_error = self.geohash_error;
        let mut show_power_tools = self.show_power_tools;
        let mut active_cloud_draft_id = self.active_cloud_draft_id;

        subject_input.set(String::new());
        expiration_preset.set(ExpirationPreset::None);
        expiration_custom_hours.set("48".to_string());
        geohash_input.set(String::new());
        geohash_error.set(None);
        show_power_tools.set(false);
        let prev_cloud_id = active_cloud_draft_id.peek().clone();
        active_cloud_draft_id.set(None);
        if let Some(pk) = auth_store::get_pubkey() {
            note_draft_store::clear_note_power_tools(&pk, "root");
        }
        prev_cloud_id
    }
}

/// Collapsible Composer Power Tools bar + NIP-37 Encrypted Drafts picker shared
/// by both Inline and FullPage `NoteComposer` modes.
#[component]
fn ComposerPowerToolsPanel(
    editor: UseComposerEditor,
    has_signer: bool,
    power_tools: PowerToolsState,
    mut show_drafts_drawer: Signal<bool>,
    mut cloud_drafts: Signal<Vec<draft_store::CloudNoteDraft>>,
    drafts_loading: Signal<bool>,
    drafts_saving: Signal<bool>,
    drafts_error: Signal<Option<String>>,
    on_refresh_drafts: EventHandler<()>,
    on_save_cloud_draft: EventHandler<()>,
) -> Element {
    let geo_guard = use_stale_guard();
    let toast = consume_toast();

    let mut subject_input = power_tools.subject_input;
    let mut expiration_preset = power_tools.expiration_preset;
    let mut expiration_custom_hours = power_tools.expiration_custom_hours;
    let mut geohash_input = power_tools.geohash_input;
    let mut geohash_precision = power_tools.geohash_precision;
    let mut geohash_loading = power_tools.geohash_loading;
    let mut geohash_error = power_tools.geohash_error;
    let mut pow_difficulty = power_tools.pow_difficulty;
    let mut show_power_tools = power_tools.show_power_tools;
    let mut active_cloud_draft_id = power_tools.active_cloud_draft_id;

    let subj_val = subject_input.read().clone();
    let subj_trimmed = subj_val.trim().to_string();
    let exp_preset = *expiration_preset.read();
    let exp_custom = expiration_custom_hours.read().clone();
    let geo_val = geohash_input.read().clone();
    let geo_prec = *geohash_precision.read();
    let geo_badge: String = geo_val
        .trim()
        .to_ascii_lowercase()
        .chars()
        .take(geo_prec.clamp(4, 6))
        .collect();
    let pow_bits = *pow_difficulty.read();

    let mut active_count = 0usize;
    if !subj_val.trim().is_empty() {
        active_count += 1;
    }
    if exp_preset != ExpirationPreset::None {
        active_count += 1;
    }
    if !geo_val.trim().is_empty() {
        active_count += 1;
    }
    if pow_bits > 0 {
        active_count += 1;
    }

    let can_save_draft = has_signer
        && !*drafts_saving.read()
        && (!editor.content.read().trim().is_empty() || !subj_val.trim().is_empty());
    let loaded_drafts_count = cloud_drafts.read().len();

    let on_detect_location = use_callback(move |_: ()| {
        if *geohash_loading.peek() {
            return;
        }
        let stamp = geo_guard.bump();
        let prec = (*geohash_precision.peek()).clamp(4, 6);
        geohash_loading.set(true);
        geohash_error.set(None);
        spawn(async move {
            match crate::platform::geolocation::get_current_position().await {
                Ok((lat, lon)) => {
                    if geo_guard.is_stale(stamp) {
                        return;
                    }
                    match geohash::encode(geohash::Coord { x: lon, y: lat }, prec) {
                        Ok(hash) => {
                            geohash_input.set(hash);
                            geohash_error.set(None);
                        }
                        Err(e) => {
                            geohash_error.set(Some(format!("Geohash encode failed: {e}")));
                        }
                    }
                }
                Err(e) => {
                    if !geo_guard.is_stale(stamp) {
                        geohash_error.set(Some(e));
                    }
                }
            }
            if !geo_guard.is_stale(stamp) {
                geohash_loading.set(false);
            }
        });
    });

    rsx! {
        div { class: "mt-2.5 space-y-2",
            // Compact power tools & encrypted drafts action strip
            div { class: "flex flex-wrap items-center gap-1.5",
                button {
                    r#type: "button",
                    class: if *show_power_tools.read() || active_count > 0 {
                        "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-primary/12 text-primary border border-primary/25 transition cursor-pointer"
                    } else {
                        "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/60 transition cursor-pointer"
                    },
                    onclick: move |_| {
                        let cur = *show_power_tools.peek();
                        show_power_tools.set(!cur);
                    },
                    TagIcon { class: "w-3.5 h-3.5".to_string() }
                    if active_count > 0 {
                        "Tools ({active_count})"
                    } else {
                        "Tools"
                    }
                }

                if has_signer {
                    button {
                        r#type: "button",
                        class: if *show_drafts_drawer.read() {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-accent text-foreground border border-border transition cursor-pointer"
                        } else {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/60 transition cursor-pointer"
                        },
                        onclick: move |_| {
                            let cur = *show_drafts_drawer.peek();
                            let next = !cur;
                            show_drafts_drawer.set(next);
                            if next {
                                on_refresh_drafts.call(());
                            }
                        },
                        FileTextIcon { class: "w-3.5 h-3.5".to_string() }
                        if loaded_drafts_count > 0 {
                            "Drafts ({loaded_drafts_count})"
                        } else {
                            "Drafts"
                        }
                    }

                    if can_save_draft {
                        button {
                            r#type: "button",
                            disabled: *drafts_saving.read(),
                            class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/60 transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| on_save_cloud_draft.call(()),
                            if *drafts_saving.read() {
                                SpinnerIcon { class: "w-3 h-3 animate-spin".to_string() }
                                "Saving…"
                            } else {
                                "Save Draft"
                            }
                        }
                    }
                }

                // Active summary pills visible even when panel is collapsed
                if !subj_trimmed.is_empty() {
                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] bg-muted text-foreground border border-border/60 max-w-[180px] truncate",
                        "Subj: {subj_trimmed}"
                    }
                }
                if let Some(exp_badge) = exp_preset.short_badge(&exp_custom) {
                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] bg-amber-500/12 text-amber-600 dark:text-amber-400 border border-amber-500/25",
                        ClockIcon { class: "w-3 h-3".to_string() }
                        "{exp_badge}"
                    }
                }
                if !geo_badge.is_empty() {
                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-mono bg-emerald-500/12 text-emerald-700 dark:text-emerald-400 border border-emerald-500/25",
                        MapPinIcon { class: "w-3 h-3".to_string() }
                        "{geo_badge}"
                    }
                }
                if pow_bits > 0 {
                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-mono bg-primary/12 text-primary border border-primary/25",
                        CpuIcon { class: "w-3 h-3".to_string() }
                        "PoW {pow_bits}b"
                    }
                }
            }

            // Collapsible Power Tools drawer (NIP-14 Subject, NIP-40 Expiration, Geohash, NIP-13 PoW)
            if *show_power_tools.read() {
                div { class: "p-3.5 rounded-2xl border border-border bg-card/90 space-y-3.5 text-xs",
                    // 1. NIP-14 Subject
                    div { class: "space-y-1",
                        label { class: "block text-[11px] font-semibold uppercase tracking-wide text-muted-foreground",
                            "Subject (NIP-14)"
                        }
                        div { class: "flex items-center gap-1.5",
                            input {
                                r#type: "text",
                                maxlength: "140",
                                value: "{subj_val}",
                                placeholder: "Optional subject / title for this note…",
                                class: "flex-1 px-2.5 py-1.5 rounded-xl bg-background border border-border text-xs text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                oninput: move |e| subject_input.set(e.value()),
                            }
                            if !subj_val.is_empty() {
                                button {
                                    r#type: "button",
                                    aria_label: "Clear subject",
                                    class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent cursor-pointer",
                                    onclick: move |_| subject_input.set(String::new()),
                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                        }
                    }

                    // 2. NIP-40 Expiration
                    div { class: "space-y-1.5",
                        span { class: "block text-[11px] font-semibold uppercase tracking-wide text-muted-foreground",
                            "Expiration (NIP-40)"
                        }
                        div { class: "flex flex-wrap items-center gap-1.5",
                            for preset in ExpirationPreset::ALL {
                                {
                                    let p = *preset;
                                    let selected = exp_preset == p;
                                    rsx! {
                                        button {
                                            key: "exp-{p.as_key()}",
                                            r#type: "button",
                                            class: if selected {
                                                "px-2.5 py-1 rounded-full text-[11px] font-semibold bg-primary text-primary-foreground transition cursor-pointer"
                                            } else {
                                                "px-2.5 py-1 rounded-full text-[11px] font-medium bg-muted/70 text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                                            },
                                            onclick: move |_| expiration_preset.set(p),
                                            "{p.label()}"
                                        }
                                    }
                                }
                            }
                        }
                        if exp_preset == ExpirationPreset::Custom {
                            div { class: "flex items-center gap-2 pt-1",
                                input {
                                    r#type: "number",
                                    min: "1",
                                    max: "8760",
                                    value: "{exp_custom}",
                                    placeholder: "Hours (e.g. 48)",
                                    class: "w-32 px-2.5 py-1 rounded-xl bg-background border border-border text-xs text-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                    oninput: move |e| expiration_custom_hours.set(e.value()),
                                }
                                span { class: "text-[11px] text-muted-foreground", "hours from publish (1–8760)" }
                            }
                        }
                    }

                    // 3. Geohash (`g`) coarse location picker
                    div { class: "space-y-1.5",
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "text-[11px] font-semibold uppercase tracking-wide text-muted-foreground",
                                "Location Geohash (`g`)"
                            }
                            button {
                                r#type: "button",
                                disabled: *geohash_loading.read(),
                                class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-medium bg-muted/70 hover:bg-accent text-foreground transition cursor-pointer disabled:opacity-50",
                                onclick: move |_| on_detect_location.call(()),
                                if *geohash_loading.read() {
                                    SpinnerIcon { class: "w-3 h-3 animate-spin".to_string() }
                                    "Locating…"
                                } else {
                                    MapPinIcon { class: "w-3 h-3".to_string() }
                                    "Detect coarse location"
                                }
                            }
                        }
                        div { class: "flex flex-wrap items-center gap-1.5",
                            input {
                                r#type: "text",
                                maxlength: "6",
                                value: "{geo_val}",
                                placeholder: "e.g. u4pru (4–6 base32 chars)",
                                class: "w-44 px-2.5 py-1.5 rounded-xl bg-background border border-border text-xs font-mono text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                oninput: move |e| {
                                    geohash_error.set(None);
                                    geohash_input.set(e.value().to_ascii_lowercase());
                                },
                            }
                            for (prec, lbl) in GEOHASH_PRECISIONS {
                                {
                                    let p = *prec;
                                    let selected = geo_prec == p;
                                    rsx! {
                                        button {
                                            key: "geo-prec-{p}",
                                            r#type: "button",
                                            class: if selected {
                                                "px-2 py-1 rounded-full text-[11px] font-semibold bg-primary text-primary-foreground transition cursor-pointer"
                                            } else {
                                                "px-2 py-1 rounded-full text-[11px] font-medium bg-muted/70 text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                geohash_precision.set(p);
                                                let existing = geohash_input.peek().trim().to_string();
                                                if existing.len() > p {
                                                    geohash_input.set(existing.chars().take(p).collect());
                                                }
                                            },
                                            "{lbl}"
                                        }
                                    }
                                }
                            }
                            if !geo_val.is_empty() {
                                button {
                                    r#type: "button",
                                    aria_label: "Clear geohash",
                                    class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent cursor-pointer",
                                    onclick: move |_| {
                                        geohash_input.set(String::new());
                                        geohash_error.set(None);
                                    },
                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                        }
                        if let Some(ref gerr) = *geohash_error.read() {
                            p { class: "text-[11px] text-destructive", "{gerr}" }
                        }
                    }

                    // 4. NIP-13 Proof-of-Work difficulty selector
                    div { class: "space-y-1.5",
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "text-[11px] font-semibold uppercase tracking-wide text-muted-foreground",
                                "Proof-of-Work (NIP-13)"
                            }
                            span { class: "text-[11px] text-muted-foreground",
                                "Non-blocking background queue"
                            }
                        }
                        div { class: "flex flex-wrap items-center gap-1.5",
                            for bits in POW_DIFFICULTY_PRESETS {
                                {
                                    let b = *bits;
                                    let selected = pow_bits == b;
                                    rsx! {
                                        button {
                                            key: "pow-opt-{b}",
                                            r#type: "button",
                                            class: if selected {
                                                "px-2.5 py-1 rounded-full text-[11px] font-semibold bg-primary text-primary-foreground transition cursor-pointer"
                                            } else {
                                                "px-2.5 py-1 rounded-full text-[11px] font-medium bg-muted/70 text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                                            },
                                            onclick: move |_| pow_difficulty.set(b),
                                            if b == 0 {
                                                "Off"
                                            } else {
                                                "{b} bits"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Collapsible NIP-37 Encrypted Relay Drafts picker
            if *show_drafts_drawer.read() && has_signer {
                div { class: "p-3.5 rounded-2xl border border-border bg-card/90 space-y-2.5 text-xs",
                    div { class: "flex items-center justify-between gap-2",
                        div {
                            span { class: "font-semibold text-foreground", "Encrypted Relay Drafts" }
                            span { class: "ml-1.5 text-[11px] text-muted-foreground", "NIP-37 · synced across devices" }
                        }
                        div { class: "flex items-center gap-1.5",
                            button {
                                r#type: "button",
                                disabled: *drafts_loading.read(),
                                title: "Refresh encrypted drafts",
                                class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer disabled:opacity-50",
                                onclick: move |_| on_refresh_drafts.call(()),
                                RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                            if can_save_draft {
                                button {
                                    r#type: "button",
                                    disabled: *drafts_saving.read(),
                                    class: "px-2.5 py-1 rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 text-[11px] font-semibold transition cursor-pointer disabled:opacity-50",
                                    onclick: move |_| on_save_cloud_draft.call(()),
                                    if *drafts_saving.read() {
                                        "Saving…"
                                    } else {
                                        "Save Current"
                                    }
                                }
                            }
                        }
                    }

                    if let Some(ref derr) = *drafts_error.read() {
                        p { class: "text-[11px] text-destructive", "{derr}" }
                    }

                    if *drafts_loading.read() {
                        div { class: "flex items-center gap-2 py-2 text-muted-foreground",
                            SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                            "Loading encrypted drafts…"
                        }
                    } else if cloud_drafts.read().is_empty() {
                        p { class: "text-[11px] text-muted-foreground py-1",
                            "No encrypted note drafts saved yet. Click Save Draft to sync your note privately via NIP-37."
                        }
                    } else {
                        div { class: "divide-y divide-border/50 max-h-52 overflow-y-auto scrollbar-styled",
                            for draft_item in cloud_drafts.read().clone() {
                                {
                                    let restore_draft = draft_item.clone();
                                    let delete_id = draft_item.id.clone();
                                    let is_active =
                                        active_cloud_draft_id.read().as_deref() == Some(draft_item.id.as_str());
                                    let preview: String = draft_item
                                        .content
                                        .trim()
                                        .chars()
                                        .take(100)
                                        .collect();
                                    let updated_ago = format_relative_time_ex(
                                        Timestamp::from(draft_item.updated_at),
                                        true,
                                        true,
                                    );
                                    rsx! {
                                        div {
                                            key: "cloud-draft-{draft_item.id}",
                                            class: "py-2 flex items-start justify-between gap-2",
                                            div { class: "min-w-0 flex-1 space-y-0.5",
                                                if let Some(ref subj) = draft_item.subject {
                                                    p { class: "font-semibold text-foreground truncate", "{subj}" }
                                                }
                                                p { class: "text-foreground/90 truncate",
                                                    if preview.is_empty() { "(empty body)" } else { "{preview}" }
                                                }
                                                div { class: "flex flex-wrap items-center gap-1.5 text-[11px] text-muted-foreground",
                                                    span { "{updated_ago}" }
                                                    if is_active {
                                                        span { class: "text-primary font-medium", "· Active" }
                                                    }
                                                    if let Some(ref g) = draft_item.geohash {
                                                        span { class: "font-mono", "· geo:{g}" }
                                                    }
                                                    if draft_item.pow_difficulty > 0 {
                                                        span { class: "font-mono", "· PoW {draft_item.pow_difficulty}b" }
                                                    }
                                                }
                                            }
                                            div { class: "flex items-center gap-1 shrink-0",
                                                button {
                                                    r#type: "button",
                                                    class: "px-2.5 py-1 rounded-lg bg-primary/12 text-primary hover:bg-primary/20 font-medium transition cursor-pointer",
                                                    onclick: move |_| {
                                                        let d = restore_draft.clone();
                                                        let mut content_sig = editor.content;
                                                        let mut mentions_sig = editor.mentions;
                                                        let mut cursor_sig = editor.cursor_position;
                                                        let mut is_sens_sig = editor.is_sensitive;
                                                        let mut sens_reason_sig = editor.sensitive_reason;
                                                        let mut is_prot_sig = editor.is_protected;
                                                        let ta_id = (*editor.textarea_id.peek()).clone();
                                                        let body = d.content.clone();
                                                        content_sig.set(body.clone());
                                                        mentions_sig.set(Vec::new());
                                                        cursor_sig.set(body.len());
                                                        if let Some(ref cw) = d.content_warning {
                                                            is_sens_sig.set(true);
                                                            sens_reason_sig.set(cw.clone());
                                                        } else {
                                                            is_sens_sig.set(false);
                                                            sens_reason_sig.set(String::new());
                                                        }
                                                        is_prot_sig.set(d.is_protected);
                                                        subject_input.set(d.subject.unwrap_or_default());
                                                        if let Some(ref g) = d.geohash {
                                                            geohash_precision.set(g.len().clamp(4, 6));
                                                            geohash_input.set(g.clone());
                                                        } else {
                                                            geohash_input.set(String::new());
                                                        }
                                                        if let Some(exp_ts) = d.expiration_secs {
                                                            let now = crate::platform::timestamp::now_secs();
                                                            let rem_hrs = exp_ts.saturating_sub(now).div_ceil(3_600).clamp(1, 8_760);
                                                            expiration_preset.set(ExpirationPreset::Custom);
                                                            expiration_custom_hours.set(rem_hrs.to_string());
                                                        } else {
                                                            expiration_preset.set(ExpirationPreset::None);
                                                        }
                                                        pow_difficulty.set(d.pow_difficulty);
                                                        active_cloud_draft_id.set(Some(d.id));
                                                        show_drafts_drawer.set(false);
                                                        spawn(async move {
                                                            crate::platform::editor_dom::write_value_and_caret(
                                                                &ta_id,
                                                                &body,
                                                                body.len(),
                                                            )
                                                            .await;
                                                        });
                                                    },
                                                    "Restore"
                                                }
                                                button {
                                                    r#type: "button",
                                                    aria_label: "Delete encrypted draft",
                                                    class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer",
                                                    onclick: move |_| {
                                                        let del = delete_id.clone();
                                                        let toast_api = toast;
                                                        cloud_drafts.write().retain(|x| x.id != del);
                                                        if active_cloud_draft_id.peek().as_deref() == Some(del.as_str()) {
                                                            active_cloud_draft_id.set(None);
                                                        }
                                                        spawn(async move {
                                                            if let Err(e) = draft_store::delete_note_draft_nip37(&del).await {
                                                                toast_api.error(
                                                                    "Failed to delete draft".to_string(),
                                                                    nostrblue_ui::toast::ToastOptions::new()
                                                                        .description(e)
                                                                        .duration(std::time::Duration::from_secs(3)),
                                                                );
                                                            }
                                                        });
                                                    },
                                                    TrashIcon { class: "w-3.5 h-3.5".to_string() }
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
}

#[derive(Clone, Debug, PartialEq)]
struct StagedSharedAttachment {
    id: u64,
    file: std::sync::Arc<PickedFile>,
    preview_url: Option<String>,
}

#[derive(Clone, PartialEq)]
pub enum NoteMode {
    Inline,
    FullPage { quote: Option<String> },
}

#[component]
pub fn NoteComposer(mode: NoteMode) -> Element {
    let navigator = navigator();
    let toast = consume_toast();
    let mut is_focused = use_signal(|| false);
    let mut publish_feedback = use_signal(|| Option::<(bool, String)>::None);
    let feedback_version = use_stale_guard();
    let mut show_discard = use_signal(|| false);
    let mut show_post_options = use_signal(|| false);
    let mut zapraiser_sats_input = use_signal(String::new);
    let mut schedule_target = use_signal(ScheduleTarget::default);
    let mut zap_splits_state: Signal<Vec<(String, u64)>> = use_signal(Vec::new);
    let mut preview_mode = use_signal(|| false);
    let mut show_relay_drawer = use_signal(|| false);
    let mut show_tags_drawer = use_signal(|| false);
    let mut show_scheduled_drawer = use_signal(|| false);
    let mut scheduled_posts = use_signal(crate::stores::content::scheduled_posts::list_scheduled_posts);
    use_effect(move || {
        let _pk = auth_store::AUTH_STATE.read().pubkey.clone();
        let _version = *crate::stores::content::scheduled_posts::SCHEDULED_POSTS_VERSION.read();
        let next = crate::stores::content::scheduled_posts::list_scheduled_posts();
        if next.is_empty() {
            show_scheduled_drawer.set(false);
        }
        scheduled_posts.set(next);
    });
    let mut is_canceling_scheduled = use_signal(|| false);
    let cancel_scheduled_post = use_callback(move |post_id: String| {
        if *is_canceling_scheduled.peek() {
            return;
        }
        is_canceling_scheduled.set(true);
        spawn(async move {
            crate::stores::content::scheduled_posts::cancel_scheduled_post(&post_id).await;
            let updated = crate::stores::content::scheduled_posts::list_scheduled_posts();
            let empty = updated.is_empty();
            scheduled_posts.set(updated);
            if empty {
                show_scheduled_drawer.set(false);
            }
            is_canceling_scheduled.set(false);
        });
    });
    let is_authenticated = use_memo(move || auth_store::AUTH_STATE.read().is_authenticated);
    let has_signer = *HAS_SIGNER.read();

    let is_fullpage_unquoted = matches!(&mode, NoteMode::FullPage { quote: None });
    let shared_seed = use_hook(|| {
        if is_fullpage_unquoted {
            crate::stores::ui::incoming_share::take_note_seed()
        } else {
            None
        }
    });
    let is_shared_session = shared_seed.is_some();
    let (shared_initial_text, shared_initial_files) = match shared_seed {
        Some((t, f)) => (Some(t), f),
        None => (None, Vec::new()),
    };

    let mut staged_shared_files: Signal<Vec<StagedSharedAttachment>> = use_signal(move || {
        shared_initial_files
            .into_iter()
            .enumerate()
            .map(|(idx, file)| {
                let preview_url = if file.mime_type.to_ascii_lowercase().starts_with("image/") {
                    crate::platform::download::create_object_url(&file.bytes, &file.mime_type)
                } else {
                    None
                };
                StagedSharedAttachment {
                    id: (idx as u64) + 1,
                    file: std::sync::Arc::new(file),
                    preview_url,
                }
            })
            .collect()
    });
    let mut uploading_shared = use_signal(|| false);
    let mut shared_upload_error = use_signal(|| Option::<String>::None);
    let shared_blossom_server = use_signal(blossom_store::get_primary_server);

    use_drop(move || {
        for item in staged_shared_files.peek().iter() {
            if let Some(ref u) = item.preview_url {
                crate::platform::download::revoke_object_url(Some(u));
            }
        }
    });

    let (draft_content, draft_mentions) = use_hook(|| restore_draft_or_empty("root"));
    let (initial_content, initial_mentions) = match &mode {
        NoteMode::FullPage { quote: Some(q) } => {
            // Quote sessions never load the persisted root draft and are not
            // persisted themselves (see draft_context below).
            let clean = q.strip_prefix("nostr:").unwrap_or(q);
            (format!("\nnostr:{}", clean), Vec::new())
        }
        NoteMode::FullPage { quote: None } if is_shared_session => (
            shared_initial_text.unwrap_or_default(),
            Vec::new(),
        ),
        _ => (draft_content, draft_mentions),
    };

    // Quote and incoming-share sessions are ephemeral: persisting their content
    // under the "root" draft context would clobber the user's regular draft.
    let quote_present = matches!(&mode, NoteMode::FullPage { quote: Some(_) });
    let is_ephemeral_session = quote_present || is_shared_session;
    let restored_power_tools = use_hook(|| {
        if is_ephemeral_session {
            note_draft_store::NotePowerToolsDraft::default()
        } else {
            auth_store::get_pubkey()
                .and_then(|pk| note_draft_store::read_note_power_tools(&pk, "root"))
                .unwrap_or_default()
        }
    });
    let note_draft_store::NotePowerToolsDraft {
        subject: init_subject,
        geohash: init_geohash,
        geohash_precision: init_geo_prec,
        expiration_preset: init_exp_key,
        expiration_custom_hours: init_exp_custom,
        pow_difficulty: init_pow,
        cloud_draft_id: init_cloud_id,
        ..
    } = restored_power_tools;
    let init_exp_preset = ExpirationPreset::from_key(&init_exp_key);
    let init_show_tools = !init_subject.is_empty()
        || init_exp_preset != ExpirationPreset::None
        || !init_geohash.is_empty();
    let subject_input = use_signal(move || init_subject);
    let expiration_preset = use_signal(move || init_exp_preset);
    let expiration_custom_hours = use_signal(move || {
        if init_exp_custom.is_empty() {
            "48".to_string()
        } else {
            init_exp_custom
        }
    });
    let geohash_input = use_signal(move || init_geohash);
    let geohash_precision = use_signal(move || {
        if (4..=6).contains(&init_geo_prec) {
            init_geo_prec
        } else {
            5usize
        }
    });
    let geohash_loading = use_signal(|| false);
    let geohash_error = use_signal(|| Option::<String>::None);
    let pow_difficulty = use_signal(move || {
        if init_pow > 0 {
            init_pow
        } else {
            publish_queue::signing::default_pow_difficulty()
        }
    });
    let show_power_tools = use_signal(move || init_show_tools);
    let show_drafts_drawer = use_signal(|| false);
    let mut cloud_drafts: Signal<Vec<draft_store::CloudNoteDraft>> = use_signal(Vec::new);
    let mut drafts_loading = use_signal(|| false);
    let mut drafts_saving = use_signal(|| false);
    let mut drafts_error = use_signal(|| Option::<String>::None);
    let mut active_cloud_draft_id = use_signal(move || init_cloud_id);
    let drafts_guard = use_stale_guard();
    let power_tools = PowerToolsState {
        subject_input,
        expiration_preset,
        expiration_custom_hours,
        geohash_input,
        geohash_precision,
        geohash_loading,
        geohash_error,
        pow_difficulty,
        show_power_tools,
        active_cloud_draft_id,
    };

    let editor = use_composer_editor(ComposerConfig {
        draft_context: if is_ephemeral_session {
            None
        } else {
            Some("root".to_string())
        },
        initial_content,
        initial_mentions,
    });
    let content_hash = use_memo(move || {
        let body = editor.content.read();
        let cw = editor.sensitive_reason.read();
        let subj = subject_input.read();
        let geo = geohash_input.read();
        calculate_multi_hash(&[&body, &cw, &subj, &geo])
    });
    let unsaved = use_unsaved_changes(content_hash);

    // Persist local Composer Power Tools fields alongside the root draft.
    use_effect(move || {
        if is_ephemeral_session {
            return;
        }
        let subj = subject_input.read().clone();
        let exp = *expiration_preset.read();
        let exp_custom = expiration_custom_hours.read().clone();
        let geo = geohash_input.read().clone();
        let geo_prec = *geohash_precision.read();
        let pow = *pow_difficulty.read();
        let cloud_id = active_cloud_draft_id.read().clone();
        if let Some(pk) = auth_store::get_pubkey() {
            let is_empty = subj.is_empty()
                && exp == ExpirationPreset::None
                && geo.is_empty()
                && pow == 0
                && cloud_id.is_none();
            if is_empty {
                note_draft_store::clear_note_power_tools(&pk, "root");
            } else {
                note_draft_store::save_note_power_tools(
                    &pk,
                    "root",
                    &note_draft_store::NotePowerToolsDraft {
                        subject: subj,
                        geohash: geo,
                        geohash_precision: geo_prec,
                        expiration_preset: exp.as_key().to_string(),
                        expiration_custom_hours: exp_custom,
                        pow_difficulty: pow,
                        cloud_draft_id: cloud_id,
                        saved_at: crate::platform::timestamp::now_secs(),
                    },
                );
            }
        }
    });

    let refresh_cloud_drafts = use_callback(move |_: ()| {
        if !*HAS_SIGNER.peek() {
            return;
        }
        let stamp = drafts_guard.bump();
        drafts_loading.set(true);
        drafts_error.set(None);
        spawn(async move {
            match draft_store::load_note_drafts_nip37().await {
                Ok(list) => {
                    if !drafts_guard.is_stale(stamp) {
                        cloud_drafts.set(list);
                        drafts_loading.set(false);
                    }
                }
                Err(e) => {
                    if !drafts_guard.is_stale(stamp) {
                        drafts_error.set(Some(e));
                        drafts_loading.set(false);
                    }
                }
            }
        });
    });

    let save_cloud_draft = use_callback(move |_: ()| {
        if !*HAS_SIGNER.peek() || *drafts_saving.peek() {
            return;
        }
        let body = editor.materialized_content();
        let subj = subject_input.peek().trim().to_string();
        if body.trim().is_empty() && subj.is_empty() {
            return;
        }
        let now = crate::platform::timestamp::now_secs();
        let draft_id = active_cloud_draft_id
            .peek()
            .clone()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let exp_custom_val = expiration_custom_hours.peek().clone();
        let exp_secs = (*expiration_preset.peek())
            .resolve_expiration_ts(now, &exp_custom_val)
            .ok()
            .flatten();
        let geo_clean: String = geohash_input
            .peek()
            .trim()
            .to_ascii_lowercase()
            .chars()
            .take((*geohash_precision.peek()).clamp(4, 6))
            .collect();
        let cw = if *editor.is_sensitive.peek() {
            Some(editor.sensitive_reason.peek().clone())
        } else {
            None
        };
        let draft = draft_store::CloudNoteDraft {
            id: draft_id.clone(),
            content: body,
            subject: (!subj.is_empty()).then_some(subj),
            geohash: (!geo_clean.is_empty()).then_some(geo_clean),
            expiration_secs: exp_secs,
            content_warning: cw,
            is_protected: *editor.is_protected.peek(),
            pow_difficulty: *pow_difficulty.peek(),
            updated_at: now,
        };
        drafts_saving.set(true);
        drafts_error.set(None);
        let toast_api = toast;
        spawn(async move {
            match draft_store::save_note_draft_nip37(&draft).await {
                Ok(_) => {
                    active_cloud_draft_id.set(Some(draft_id));
                    let mut list = cloud_drafts.peek().clone();
                    list.retain(|d| d.id != draft.id);
                    list.insert(0, draft);
                    cloud_drafts.set(list);
                    toast_api.success(
                        "Encrypted draft synced (NIP-37)".to_string(),
                        nostrblue_ui::toast::ToastOptions::new()
                            .duration(std::time::Duration::from_secs(2)),
                    );
                }
                Err(e) => {
                    drafts_error.set(Some(e.clone()));
                    toast_api.error(
                        "Failed to sync draft".to_string(),
                        nostrblue_ui::toast::ToastOptions::new()
                            .description(e)
                            .duration(std::time::Duration::from_secs(3)),
                    );
                }
            }
            drafts_saving.set(false);
        });
    });

    let mode_for_publish = mode.clone();
    let handle_publish = use_callback(move |_: ()| {
        // Wire format: pretty @Name labels become nostr:nprofile URIs.
        let content_value = editor.materialized_content();
        if content_value.is_empty() || *editor.is_over_limit.read() {
            return;
        }
        let mut is_publishing = editor.is_publishing;
        is_publishing.set(true);
        publish_feedback.set(None);

        let now_secs = crate::platform::timestamp::now_secs();
        let content_warning = if *editor.is_sensitive.read() {
            let reason = editor.sensitive_reason.read().clone();
            Some(reason).filter(|r| !r.is_empty()).or(Some(String::new()))
        } else {
            None
        };
        let is_protected = *editor.is_protected.read();
        let mut extra_tags: Vec<Vec<String>> = Vec::new();
        if let Ok(target_sats) = zapraiser_sats_input.read().trim().parse::<u64>()
            && target_sats > 0
        {
            extra_tags.push(
                nostrblue_protocol::zap_splits::build_zapraiser_tag(target_sats).to_vec(),
            );
        }
        let configured_splits: Vec<nostrblue_protocol::zap_splits::ZapSplit> = zap_splits_state
            .read()
            .iter()
            .filter(|(_, w)| *w > 0)
            .map(|(pk, w)| nostrblue_protocol::zap_splits::ZapSplit {
                pubkey_hex: pk.clone(),
                relay_hint: None,
                weight: *w,
            })
            .collect();
        for tag in nostrblue_protocol::zap_splits::build_zap_split_tags(&configured_splits) {
            extra_tags.push(tag.to_vec());
        }
        let subj_snap = subject_input.peek().clone();
        let exp_custom_snap = expiration_custom_hours.peek().clone();
        let geo_snap = geohash_input.peek().clone();
        match build_power_tool_tags(
            &subj_snap,
            *expiration_preset.peek(),
            &exp_custom_snap,
            &geo_snap,
            *geohash_precision.peek(),
            now_secs,
        ) {
            Ok(pt_tags) => extra_tags.extend(pt_tags),
            Err(err) => {
                publish_feedback.set(Some((false, err)));
                is_publishing.set(false);
                return;
            }
        }
        let target = *schedule_target.peek();
        let resolved_publish_at = match target.resolve_publish_at(now_secs) {
            Ok(ts) => ts,
            Err(err) => {
                publish_feedback.set(Some((false, err.to_string())));
                is_publishing.set(false);
                return;
            }
        };

        if let Some(publish_at) = resolved_publish_at {
            let mut content = editor.content;
            let mut show_media_uploader = editor.show_media_uploader;
            let nav = navigator;
            let is_fullpage = matches!(mode_for_publish, NoteMode::FullPage { .. });
            let toast_api = toast;
            let scheduled_label = format_schedule_local_short(publish_at);
            spawn(async move {
                match crate::stores::content::scheduled_posts::schedule_post(
                    content_value,
                    extra_tags,
                    content_warning,
                    is_protected,
                    publish_at,
                )
                .await
                {
                    Ok(_) => {
                        toast_api.success(
                            format!("Scheduled for {scheduled_label}"),
                            nostrblue_ui::toast::ToastOptions::new()
                                .duration(std::time::Duration::from_secs(3)),
                        );
                        content.set(String::new());
                        zapraiser_sats_input.set(String::new());
                        zap_splits_state.write().clear();
                        schedule_target.set(ScheduleTarget::Now);
                        show_post_options.set(false);
                        let cleared_cloud = power_tools.reset();
                        clear_active_cloud_draft_async(cleared_cloud);
                        editor.clear_draft();
                        unsaved.reset();
                        scheduled_posts.set(
                            crate::stores::content::scheduled_posts::list_scheduled_posts(),
                        );
                        show_media_uploader.set(false);
                        is_publishing.set(false);
                        if is_fullpage {
                            nav.push(Route::Home {
                                list: String::new(),
                            });
                        }
                    }
                    Err(e) => {
                        publish_feedback.set(Some((false, e)));
                        is_publishing.set(false);
                    }
                }
            });
            return;
        }

        // Fast non-blocking background PoW queue when per-post PoW difficulty > 0.
        let requested_pow = *pow_difficulty.peek();
        if requested_pow > 0 {
            let toast_api = toast;
            let on_pub = Arc::new(move |event: nostr::event::Event| {
                feed_cache::push_optimistic_feed_item(FeedItem::original(event));
            });
            match pow_queue::enqueue_pow_note(
                content_value,
                extra_tags,
                content_warning,
                is_protected,
                requested_pow,
                Some(on_pub),
            ) {
                Ok(_) => {
                    toast_api.success(
                        format!("Mining {requested_pow}-bit PoW in background…"),
                        nostrblue_ui::toast::ToastOptions::new()
                            .duration(std::time::Duration::from_secs(3)),
                    );
                    editor.clear();
                    zapraiser_sats_input.set(String::new());
                    zap_splits_state.write().clear();
                    show_post_options.set(false);
                    let cleared_cloud = power_tools.reset();
                    clear_active_cloud_draft_async(cleared_cloud);
                    editor.clear_draft();
                    unsaved.reset();
                    is_publishing.set(false);
                }
                Err(e) => {
                    publish_feedback.set(Some((false, format!("Failed to start PoW: {e}"))));
                    is_publishing.set(false);
                }
            }
            return;
        }

        match mode_for_publish {
            NoteMode::Inline => {
                let mut content = editor.content;
                let mut show_media_uploader = editor.show_media_uploader;
                let toast_api = toast;
                spawn(async move {
                    match publish_note_tracked(
                        content_value,
                        extra_tags,
                        content_warning.clone(),
                        is_protected,
                    )
                    .await
                    {
                        Ok(result) => {
                            log::info!("Note published: {}", result.event_id);
                            if result.is_success() {
                                if let Some(event) = result.event {
                                    feed_cache::push_optimistic_feed_item(FeedItem::original(
                                        event,
                                    ));
                                }
                                show_queued_toast(toast_api, "Note");
                                content.set(String::new());
                                zapraiser_sats_input.set(String::new());
                                zap_splits_state.write().clear();
                                show_post_options.set(false);
                                let cleared_cloud = power_tools.reset();
                                clear_active_cloud_draft_async(cleared_cloud);
                                editor.clear_draft();
                                unsaved.reset();
                                show_media_uploader.set(false);
                                is_publishing.set(false);
                            } else {
                                feedback_version.bump();
                                let current_version = feedback_version.current();
                                publish_feedback.set(Some((
                                    false,
                                    "Failed to publish note".to_string(),
                                )));
                                is_publishing.set(false);
                                crate::platform::timer::sleep_ms(3000).await;
                                if feedback_version.current() == current_version {
                                    publish_feedback.set(None);
                                }
                            }
                        }
                        Err(e) => {
                            log::error!("Failed to publish note: {}", e);
                            feedback_version.bump();
                            let current_version = feedback_version.current();
                            publish_feedback.set(Some((false, format!("Failed to publish: {e}"))));
                            is_publishing.set(false);
                            crate::platform::timer::sleep_ms(5000).await;
                            if feedback_version.current() == current_version {
                                publish_feedback.set(None);
                            }
                        }
                    }
                });
            }
            NoteMode::FullPage { .. } => {
                let nav = navigator;
                let toast_api = toast;
                spawn(async move {
                    match publish_note_tracked(
                        content_value,
                        extra_tags,
                        content_warning.clone(),
                        is_protected,
                    )
                    .await
                    {
                        Ok(result) => {
                            if result.is_success() {
                                if let Some(event) = result.event {
                                    feed_cache::push_optimistic_feed_item(FeedItem::original(event));
                                }
                                show_queued_toast(toast_api, "Note");
                                editor.clear();
                                zapraiser_sats_input.set(String::new());
                                zap_splits_state.write().clear();
                                show_post_options.set(false);
                                let cleared_cloud = power_tools.reset();
                                clear_active_cloud_draft_async(cleared_cloud);
                                editor.clear_draft();
                                unsaved.reset();
                                nav.push(Route::Home {
                                    list: String::new(),
                                });
                            } else {
                                publish_feedback.set(Some((
                                    false,
                                    "Failed to publish note — your draft was preserved.".to_string(),
                                )));
                            }
                        }
                        Err(e) => {
                            log::error!("Failed to publish note: {}", e);
                            publish_feedback
                                .set(Some((false, format!("Failed to publish: {e}"))));
                        }
                    }
                    is_publishing.set(false);
                });
            }
        }
    });

    let textarea_rows: u32 = match &mode {
        NoteMode::Inline => {
            if *is_focused.read() || *editor.char_count.read() > 0 {
                4
            } else {
                2
            }
        }
        NoteMode::FullPage { .. } => 8,
    };

    let current_schedule = *schedule_target.read();
    let schedule_is_valid = current_schedule
        .resolve_publish_at(crate::platform::timestamp::now_secs())
        .is_ok();
    let publish_label = current_schedule.submit_label("Post");

    match &mode {
        NoteMode::Inline => rsx! {
            div { class: "border-b border-border p-4 bg-background",
                if !*is_authenticated.read() {
                    div { class: "text-center py-6 text-sm text-muted-foreground",
                        p { "Sign in to create posts" }
                    }
                } else if !has_signer {
                    div { class: "text-center py-4 text-xs text-muted-foreground flex items-center justify-center gap-2",
                        span { "Read-only session — connect a signer in Settings to post." }
                        Link {
                            to: Route::Settings {},
                            class: "font-semibold text-blue-500 hover:underline",
                            "Settings"
                        }
                    }
                } else {
                    if let Some((is_success, message)) = publish_feedback.read().clone() {
                        div {
                            role: "alert",
                            class: if is_success {
                                "mb-3 p-3 rounded-xl bg-amber-500/10 border border-amber-500/25 text-amber-600 dark:text-amber-400 text-sm flex items-center gap-2"
                            } else {
                                "mb-3 p-3 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-sm flex items-center gap-2"
                            },
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { class: "flex-1", "{message}" }
                            button {
                                r#type: "button",
                                aria_label: "Dismiss message",
                                class: "p-1 rounded-lg hover:bg-black/5 dark:hover:bg-white/10 transition cursor-pointer",
                                onclick: move |_| publish_feedback.set(None),
                                XIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    }
                    ComposerBody {
                        editor,
                        placeholder: "What's happening?".to_string(),
                        textarea_rows,
                        publish_label: publish_label.clone(),
                        on_publish: handle_publish,
                        on_cancel: move |_| {
                            if !editor.content.read().is_empty() {
                                show_discard.set(true);
                            } else {
                                editor.clear();
                                editor.clear_draft();
                                is_focused.set(false);
                            }
                        },
                        on_focus: move |_| is_focused.set(true),
                        thread_participants: None,
                        show_post_options: Some(show_post_options),
                        zapraiser_sats: Some(zapraiser_sats_input),
                        schedule_target: Some(schedule_target),
                        zap_splits: Some(zap_splits_state),
                    }
                    ComposerPowerToolsPanel {
                        editor,
                        has_signer,
                        power_tools,
                        show_drafts_drawer,
                        cloud_drafts,
                        drafts_loading,
                        drafts_saving,
                        drafts_error,
                        on_refresh_drafts: refresh_cloud_drafts,
                        on_save_cloud_draft: save_cloud_draft,
                    }
                    PowQueueBar {}
                }
            }
            if !scheduled_posts.read().is_empty() {
                {
                    let count = scheduled_posts.read().len();
                    rsx! {
                        div { class: "mt-2 px-1 space-y-2",
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/60 transition cursor-pointer",
                                onclick: move |_| {
                                    let cur = *show_scheduled_drawer.peek();
                                    show_scheduled_drawer.set(!cur);
                                },
                                ClockIcon { class: "w-3.5 h-3.5".to_string() }
                                "Scheduled ({count})"
                            }
                            if *show_scheduled_drawer.read() {
                                div { class: "p-3 rounded-2xl border border-border bg-card space-y-2",
                                    for item in scheduled_posts.read().iter() {
                                        {
                                            let post_id = item.id.clone();
                                            let preview: String = item.content.chars().take(96).collect();
                                            let exact_local = format_schedule_local_short(item.publish_at_secs);
                                            let countdown = format_future_countdown(
                                                item.publish_at_secs,
                                                crate::platform::timestamp::now_secs(),
                                            );
                                            rsx! {
                                                div {
                                                    key: "sched-inline-{item.id}",
                                                    class: "flex items-center justify-between gap-2 text-xs py-1.5 border-b border-border/50 last:border-b-0",
                                                    div { class: "min-w-0",
                                                        p { class: "truncate text-foreground font-medium", "{preview}" }
                                                        p { class: "text-[11px] text-muted-foreground", "Publishes {exact_local} · {countdown}" }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "px-2 py-1 rounded-lg bg-destructive/10 text-destructive hover:bg-destructive/20 transition disabled:opacity-50 shrink-0 cursor-pointer",
                                                        disabled: *is_canceling_scheduled.read(),
                                                        onclick: move |_| cancel_scheduled_post.call(post_id.clone()),
                                                        "Cancel"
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
            if *show_discard.read() {
                DraftDiscardModal {
                    on_save: move |_| {
                        editor.clear();
                        show_discard.set(false);
                        is_focused.set(false);
                    },
                    on_discard: move |_| {
                        editor.clear();
                        editor.clear_draft();
                        let _ = power_tools.reset();
                        show_discard.set(false);
                        is_focused.set(false);
                    },
                    on_continue: move |_| {
                        show_discard.set(false);
                    },
                }
            }
        },
        NoteMode::FullPage { quote } => {
            let mut try_close = move || {
                if !editor.content.read().is_empty() || !staged_shared_files.read().is_empty() {
                    show_discard.set(true);
                } else if navigator.can_go_back() {
                    navigator.go_back();
                } else {
                    navigator.push(Route::Home {
                        list: String::new(),
                    });
                }
            };
            let title = if quote.is_some() {
                "Quote Note".to_string()
            } else if is_shared_session {
                "Share to Note".to_string()
            } else {
                "New Note".to_string()
            };
            let draft_badge = if let Some(badge) = current_schedule.short_badge_label() {
                Some(ComposerDraftBadge::Scheduled(badge))
            } else if !is_ephemeral_session && !editor.content.read().is_empty() {
                Some(ComposerDraftBadge::Saved("Draft saved".to_string()))
            } else {
                None
            };
            let error_banner = publish_feedback
                .read()
                .as_ref()
                .and_then(|(ok, msg)| (!*ok).then(|| msg.clone()));
            let write_relays = relay::nip65::get_write_relays();
            let subj_preview = subject_input.read().clone();
            let exp_custom_preview = expiration_custom_hours.read().clone();
            let geo_preview = geohash_input.read().clone();
            let mut preview_extra = build_power_tool_tags(
                &subj_preview,
                *expiration_preset.read(),
                &exp_custom_preview,
                &geo_preview,
                *geohash_precision.read(),
                crate::platform::timestamp::now_secs(),
            )
            .unwrap_or_default();
            let preview_pow_bits = *pow_difficulty.read();
            if preview_pow_bits > 0 {
                preview_extra.push(vec![
                    "nonce".to_string(),
                    "<mined>".to_string(),
                    preview_pow_bits.to_string(),
                ]);
            }
            let preview_opts = PublishOptions {
                content_warning: if *editor.is_sensitive.read() {
                    Some(editor.sensitive_reason.read().clone())
                } else {
                    None
                },
                is_protected: *editor.is_protected.read(),
                zap_splits: zap_splits_state.read().clone(),
                zapraiser_sats: zapraiser_sats_input
                    .read()
                    .trim()
                    .parse::<u64>()
                    .ok()
                    .filter(|&s| s > 0),
                extra_tags: preview_extra,
                ..Default::default()
            };
            let option_tags = preview_opts.to_raw_tags();

            rsx! {
                ComposerShell {
                    action: Some(CreateAction::Note),
                    title,
                    subtitle: Some("NIP-01 · Kind 1 · Full Nostr toolbar".to_string()),
                    width: ComposerWidth::Compact,
                    back_route: Some(Route::Home { list: String::new() }),
                    on_back: move |_| try_close(),
                    submit_label: publish_label.clone(),
                    submitting_label: if current_schedule.is_scheduled() {
                        "Scheduling…".to_string()
                    } else {
                        "Posting…".to_string()
                    },
                    can_submit: *editor.can_publish.read()
                        && schedule_is_valid
                        && !*uploading_shared.read(),
                    is_submitting: *editor.is_publishing.read(),
                    on_submit: handle_publish,
                    draft_badge,
                    error: error_banner,
                    on_dismiss_error: move |_| publish_feedback.set(None),
                    header_actions: Some(rsx! {
                        ComposerSegmentedControl {
                            compact: true,
                            options: vec![
                                SegmentedOption::new("write", "Write"),
                                SegmentedOption::new("preview", "Preview"),
                            ],
                            value: if *preview_mode.read() { "preview".to_string() } else { "write".to_string() },
                            on_change: move |val: String| preview_mode.set(val == "preview"),
                        }
                    }),

                    ComposerCard {
                        div { class: "flex items-start gap-3",
                            crate::routes::CurrentUserAvatar {
                                class: "w-10 h-10 rounded-full shrink-0 mt-0.5".to_string(),
                            }
                            div { class: "flex-1 min-w-0",
                                ComposerBody {
                                    editor,
                                    placeholder: if quote.is_some() {
                                        "Add your commentary on this post…".to_string()
                                    } else {
                                        "What's on your mind? Type @ to mention, # for tags, or attach Blossom media…".to_string()
                                    },
                                    textarea_rows,
                                    textarea_class: Some(
                                        "w-full min-h-[200px] p-3.5 text-base sm:text-lg bg-background/60 border border-border rounded-2xl resize-y focus:outline-hidden focus:ring-2 focus:ring-blue-500/45 focus:border-blue-500/60 transition"
                                            .to_string(),
                                    ),
                                    publish_label: publish_label.clone(),
                                    on_publish: handle_publish,
                                    thread_participants: None,
                                    show_post_options: Some(show_post_options),
                                    zapraiser_sats: Some(zapraiser_sats_input),
                                    schedule_target: Some(schedule_target),
                                    zap_splits: Some(zap_splits_state),
                                    preview_mode: Some(preview_mode),
                                    hide_submit_button: true,
                                }
                                ComposerPowerToolsPanel {
                                    editor,
                                    has_signer,
                                    power_tools,
                                    show_drafts_drawer,
                                    cloud_drafts,
                                    drafts_loading,
                                    drafts_saving,
                                    drafts_error,
                                    on_refresh_drafts: refresh_cloud_drafts,
                                    on_save_cloud_draft: save_cloud_draft,
                                }
                                PowQueueBar {}
                            }
                        }

                        // Staged shared media tray (explicit Blossom upload + NIP-92 imeta)
                        if !staged_shared_files.read().is_empty() {
                            div { class: "mt-4 pt-3.5 border-t border-border/70 space-y-3",
                                div { class: "flex items-center justify-between gap-2",
                                    div {
                                        p { class: "text-xs font-semibold text-foreground",
                                            "Shared Media ({staged_shared_files.read().len()})"
                                        }
                                        p { class: "text-[11px] text-muted-foreground",
                                            "Files stay local until you upload to Blossom and insert their links."
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        disabled: *uploading_shared.read(),
                                        class: "text-xs font-medium text-muted-foreground hover:text-destructive transition cursor-pointer disabled:opacity-50",
                                        onclick: move |_| {
                                            let old = std::mem::take(&mut *staged_shared_files.write());
                                            for item in old {
                                                if let Some(ref u) = item.preview_url {
                                                    crate::platform::download::revoke_object_url(Some(u));
                                                }
                                            }
                                            shared_upload_error.set(None);
                                        },
                                        "Clear all"
                                    }
                                }

                                div { class: "grid grid-cols-2 sm:grid-cols-3 gap-2",
                                    for (rm_id, file_name, size_lbl, prev_opt) in staged_shared_files
                                        .read()
                                        .iter()
                                        .map(|item| {
                                            (
                                                item.id,
                                                item.file.name.clone(),
                                                format_bytes(item.file.bytes.len()),
                                                item.preview_url.clone(),
                                            )
                                        })
                                        .collect::<Vec<_>>()
                                    {
                                        div {
                                            key: "sh-att-{rm_id}",
                                            class: "relative rounded-xl border border-border bg-muted/30 overflow-hidden flex items-center gap-2 p-2",
                                            if let Some(ref prev) = prev_opt {
                                                img {
                                                    src: "{prev}",
                                                    alt: "{file_name}",
                                                    class: "w-10 h-10 rounded-lg object-cover shrink-0",
                                                }
                                            } else {
                                                div { class: "w-10 h-10 rounded-lg bg-muted flex items-center justify-center text-muted-foreground shrink-0",
                                                    FileIcon { class: "w-4 h-4".to_string() }
                                                }
                                            }
                                            div { class: "min-w-0 flex-1",
                                                p { class: "text-xs font-medium text-foreground truncate", "{file_name}" }
                                                p { class: "text-[11px] text-muted-foreground", "{size_lbl}" }
                                            }
                                            button {
                                                r#type: "button",
                                                aria_label: "Remove shared attachment",
                                                disabled: *uploading_shared.read(),
                                                class: "p-1 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground cursor-pointer shrink-0 disabled:opacity-50",
                                                onclick: move |_| {
                                                    let mut list = staged_shared_files.write();
                                                    if let Some(pos) = list.iter().position(|x| x.id == rm_id) {
                                                        let removed = list.remove(pos);
                                                        if let Some(ref u) = removed.preview_url {
                                                            crate::platform::download::revoke_object_url(Some(u));
                                                        }
                                                    }
                                                },
                                                XIcon { class: "w-3.5 h-3.5".to_string() }
                                            }
                                        }
                                    }
                                }

                                if let Some(ref err) = *shared_upload_error.read() {
                                    div { class: "p-2.5 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-xs flex items-center gap-2",
                                        AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                        span { "{err}" }
                                    }
                                }

                                div { class: "flex flex-col sm:flex-row sm:items-end gap-2.5",
                                    div { class: "flex-1",
                                        BlossomServerSelect {
                                            selected: shared_blossom_server,
                                            label: Some("Blossom server".to_string()),
                                            disabled: *uploading_shared.read(),
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        disabled: *uploading_shared.read() || !has_signer,
                                        class: "inline-flex items-center justify-center gap-1.5 px-4 py-2 rounded-full bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold transition cursor-pointer disabled:opacity-50 shrink-0",
                                        onclick: move |_| {
                                            if *uploading_shared.peek() {
                                                return;
                                            }
                                            let items = staged_shared_files.peek().clone();
                                            if items.is_empty() {
                                                return;
                                            }
                                            let server_url = shared_blossom_server.peek().clone();
                                            uploading_shared.set(true);
                                            shared_upload_error.set(None);
                                            let ed = editor;
                                            spawn(async move {
                                                let explicit_server =
                                                    blossom_store::upload_target_for_selection(&server_url);
                                                let mut failed_msgs: Vec<String> = Vec::new();
                                                for item in items {
                                                    let is_image = item
                                                        .file
                                                        .mime_type
                                                        .to_ascii_lowercase()
                                                        .starts_with("image/");
                                                    let res = if is_image {
                                                        blossom_store::upload_image_with_meta(
                                                            item.file.bytes.clone(),
                                                            item.file.mime_type.clone(),
                                                            85,
                                                            explicit_server.clone(),
                                                        )
                                                        .await
                                                    } else {
                                                        blossom_store::upload_file_with_meta(
                                                            item.file.bytes.clone(),
                                                            item.file.mime_type.clone(),
                                                            explicit_server.clone(),
                                                        )
                                                        .await
                                                    };
                                                    match res {
                                                        Ok(meta) => {
                                                            let url = meta.url.clone();
                                                            imeta::register_attachment(meta.into());
                                                            ed.insert_with_spacing(url);
                                                            let mut list = staged_shared_files.write();
                                                            if let Some(pos) =
                                                                list.iter().position(|x| x.id == item.id)
                                                            {
                                                                let removed = list.remove(pos);
                                                                if let Some(ref u) = removed.preview_url {
                                                                    crate::platform::download::revoke_object_url(Some(u));
                                                                }
                                                            }
                                                        }
                                                        Err(e) => {
                                                            failed_msgs.push(format!(
                                                                "{}: {e}",
                                                                item.file.name
                                                            ));
                                                        }
                                                    }
                                                }
                                                if !failed_msgs.is_empty() {
                                                    shared_upload_error
                                                        .set(Some(failed_msgs.join("; ")));
                                                }
                                                uploading_shared.set(false);
                                            });
                                        },
                                        if *uploading_shared.read() {
                                            SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                                            span { "Uploading…" }
                                        } else {
                                            UploadIcon { class: "w-3.5 h-3.5".to_string() }
                                            span { "Upload to Blossom & Insert" }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Relay transparency & raw tag inspector footer
                    div { class: "space-y-2.5",
                        div { class: "flex flex-wrap items-center justify-between gap-2 px-1",
                            div { class: "flex flex-wrap items-center gap-1.5",
                                button {
                                    r#type: "button",
                                    class: if *show_relay_drawer.read() {
                                        "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-accent text-foreground border border-border transition cursor-pointer"
                                    } else {
                                        "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/60 transition cursor-pointer"
                                    },
                                    onclick: move |_| {
                                        let cur = *show_relay_drawer.peek();
                                        show_relay_drawer.set(!cur);
                                    },
                                    GlobeIcon { class: "w-3.5 h-3.5".to_string() }
                                    "{write_relays.len()} write relays · Outbox gossip"
                                }
                                button {
                                    r#type: "button",
                                    class: if *show_tags_drawer.read() {
                                        "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-accent text-foreground border border-border transition cursor-pointer"
                                    } else {
                                        "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/60 transition cursor-pointer"
                                    },
                                    onclick: move |_| {
                                        let cur = *show_tags_drawer.peek();
                                        show_tags_drawer.set(!cur);
                                    },
                                    CodeBracketIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Inspect tags ({option_tags.len()})"
                                }
                                if !scheduled_posts.read().is_empty() {
                                    button {
                                        r#type: "button",
                                        class: if *show_scheduled_drawer.read() {
                                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-accent text-foreground border border-border transition cursor-pointer"
                                        } else {
                                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/60 transition cursor-pointer"
                                        },
                                        onclick: move |_| {
                                            let cur = *show_scheduled_drawer.peek();
                                            show_scheduled_drawer.set(!cur);
                                        },
                                        ClockIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Scheduled ({scheduled_posts.read().len()})"
                                    }
                                }
                            }
                            span { class: "text-[11px] text-muted-foreground hidden sm:inline",
                                "Ctrl/Cmd + Enter to publish"
                            }
                        }

                        if *show_scheduled_drawer.read() && !scheduled_posts.read().is_empty() {
                            div { class: "p-3.5 rounded-2xl border border-border bg-card space-y-2",
                                div { class: "flex items-center justify-between text-xs",
                                    span { class: "font-semibold text-foreground", "Scheduled Posts" }
                                    span { class: "text-[11px] text-muted-foreground", "Backed up as encrypted NIP-37 drafts" }
                                }
                                for item in scheduled_posts.read().iter() {
                                    {
                                        let post_id = item.id.clone();
                                        let preview: String = item.content.chars().take(120).collect();
                                        let exact_local = format_schedule_local_short(item.publish_at_secs);
                                        let countdown = format_future_countdown(
                                            item.publish_at_secs,
                                            crate::platform::timestamp::now_secs(),
                                        );
                                        rsx! {
                                            div {
                                                key: "sched-full-{item.id}",
                                                class: "flex items-center justify-between gap-3 py-2 border-t border-border/50 text-xs",
                                                div { class: "min-w-0",
                                                    p { class: "truncate text-foreground font-medium", "{preview}" }
                                                    p { class: "text-[11px] text-muted-foreground", "Publishes {exact_local} · {countdown}" }
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "px-2.5 py-1 rounded-lg bg-destructive/10 text-destructive hover:bg-destructive/20 transition disabled:opacity-50 shrink-0 cursor-pointer",
                                                    disabled: *is_canceling_scheduled.read(),
                                                    onclick: move |_| cancel_scheduled_post.call(post_id.clone()),
                                                    "Cancel"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        if *show_relay_drawer.read() {
                            div { class: "p-3.5 rounded-2xl border border-border bg-card space-y-2",
                                div { class: "flex items-center justify-between text-xs",
                                    span { class: "font-semibold text-foreground", "Publishing to Write Relays" }
                                    span { class: "text-[11px] text-muted-foreground", "Mentions propagate via NIP-65 outbox" }
                                }
                                if write_relays.is_empty() {
                                    p { class: "text-xs text-muted-foreground", "No write relays connected yet." }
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
                                                        key: "note-wr-{url}",
                                                        class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-muted/60 border border-border text-[11px] font-mono text-foreground",
                                                        CheckIcon { class: "w-3 h-3 text-emerald-500".to_string() }
                                                        "{host}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        if *show_tags_drawer.read() {
                            div { class: "p-3.5 rounded-2xl border border-border bg-card space-y-2",
                                div { class: "flex items-center justify-between text-xs",
                                    span { class: "font-semibold text-foreground", "Event Tags · Kind 1" }
                                    span { class: "text-[11px] text-muted-foreground font-mono", "Auto: p, q, emoji, imeta" }
                                }
                                if option_tags.is_empty() {
                                    p { class: "text-xs text-muted-foreground",
                                        "No explicit option tags set. Mentions, quotes, custom emojis, and Blossom imeta tags are added automatically on sign."
                                    }
                                } else {
                                    div { class: "space-y-1 max-h-36 overflow-y-auto scrollbar-styled font-mono text-[11px]",
                                        for (i, t) in option_tags.iter().enumerate() {
                                            div {
                                                key: "note-tag-{i}",
                                                class: "px-2.5 py-1 rounded-lg bg-muted/50 border border-border/70 break-all",
                                                {serde_json::to_string(t).unwrap_or_default()}
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if *show_discard.read() {
                    DraftDiscardModal {
                        on_save: move |_| {
                            editor.clear();
                            show_discard.set(false);
                            if navigator.can_go_back() {
                                navigator.go_back();
                            } else {
                                navigator.push(Route::Home {
                                    list: String::new(),
                                });
                            }
                        },
                        on_discard: move |_| {
                            editor.clear();
                            editor.clear_draft();
                            let _ = power_tools.reset();
                            show_discard.set(false);
                            if navigator.can_go_back() {
                                navigator.go_back();
                            } else {
                                navigator.push(Route::Home {
                                    list: String::new(),
                                });
                            }
                        },
                        on_continue: move |_| {
                            show_discard.set(false);
                        },
                    }
                }
            }
        }
    }
}
