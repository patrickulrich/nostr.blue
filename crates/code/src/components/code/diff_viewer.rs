//! Unified & Side-by-Side Diff Viewer Component
//!
//! Powered by `nostrblue_protocol::code_diff::parse_unified_diff` and
//! `nostrblue_protocol::code_highlight` for strict hunk parsing (supporting
//! `git format-patch`, plain unified diffs, renames, quoted paths, and trailers),
//! per-line syntax highlighting, collapsible files/hunks, and inline commenting
//! on both added/context (`"new"`) and deleted (`"old"`) lines.
use std::collections::{HashMap, HashSet};

use crate::components::icons;
use crate::components::UserAvatar;
use crate::services::git_hosting::pull_requests::LineComment;
use crate::utils::format::format_npub_short;
use crate::utils::format_relative_time_or;
use dioxus::prelude::*;
use nostrblue_protocol::code_diff::{
    is_unified_diff, parse_unified_diff, DiffLineKind, ParsedDiffLine,
};
use nostrblue_protocol::code_highlight::{highlight_line, HighlightedSpan, Language};

#[derive(Clone, Copy, PartialEq, Eq)]
enum DiffViewMode {
    Unified,
    SideBySide,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum DiffSide {
    Old,
    New,
}

impl DiffSide {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Old => "old",
            Self::New => "new",
        }
    }
}

struct SideBySideRow {
    left_num: Option<usize>,
    left_content: Option<String>,
    left_kind: SideKind,
    right_num: Option<usize>,
    right_content: Option<String>,
    right_kind: SideKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SideKind {
    Context,
    Remove,
    Add,
    Empty,
}

fn build_side_by_side_rows(lines: &[ParsedDiffLine]) -> Vec<SideBySideRow> {
    let mut rows = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        match lines[i].kind {
            DiffLineKind::Context => {
                rows.push(SideBySideRow {
                    left_num: lines[i].old_num,
                    left_content: Some(lines[i].content.clone()),
                    left_kind: SideKind::Context,
                    right_num: lines[i].new_num,
                    right_content: Some(lines[i].content.clone()),
                    right_kind: SideKind::Context,
                });
                i += 1;
            }
            DiffLineKind::Remove => {
                let rem_start = i;
                while i < lines.len() && lines[i].kind == DiffLineKind::Remove {
                    i += 1;
                }
                let removes = &lines[rem_start..i];
                let add_start = i;
                while i < lines.len() && lines[i].kind == DiffLineKind::Add {
                    i += 1;
                }
                let adds = &lines[add_start..i];
                let max_len = removes.len().max(adds.len());
                for j in 0..max_len {
                    let left = removes.get(j);
                    let right = adds.get(j);
                    rows.push(SideBySideRow {
                        left_num: left.and_then(|l| l.old_num),
                        left_content: left.map(|l| l.content.clone()),
                        left_kind: if left.is_some() {
                            SideKind::Remove
                        } else {
                            SideKind::Empty
                        },
                        right_num: right.and_then(|l| l.new_num),
                        right_content: right.map(|l| l.content.clone()),
                        right_kind: if right.is_some() {
                            SideKind::Add
                        } else {
                            SideKind::Empty
                        },
                    });
                }
            }
            DiffLineKind::Add => {
                rows.push(SideBySideRow {
                    left_num: None,
                    left_content: None,
                    left_kind: SideKind::Empty,
                    right_num: lines[i].new_num,
                    right_content: Some(lines[i].content.clone()),
                    right_kind: SideKind::Add,
                });
                i += 1;
            }
            DiffLineKind::Info => {
                rows.push(SideBySideRow {
                    left_num: None,
                    left_content: Some(lines[i].content.clone()),
                    left_kind: SideKind::Context,
                    right_num: None,
                    right_content: None,
                    right_kind: SideKind::Empty,
                });
                i += 1;
            }
        }
    }
    rows
}

fn build_line_comment_map(
    comments: &[LineComment],
) -> HashMap<(String, usize, DiffSide), Vec<LineComment>> {
    let mut map: HashMap<(String, usize, DiffSide), Vec<LineComment>> = HashMap::new();
    for c in comments {
        let side = match c.side.as_deref() {
            Some("old") => DiffSide::Old,
            _ => DiffSide::New,
        };
        map.entry((c.file_path.clone(), c.line_number, side))
            .or_default()
            .push(c.clone());
    }
    map
}

#[component]
fn HighlightedLineSpans(lang: Language, text: String) -> Element {
    let spans: Vec<HighlightedSpan> = highlight_line(lang, &text);
    rsx! {
        for (idx, span) in spans.into_iter().enumerate() {
            if span.kind.css_class().is_empty() {
                span { key: "{idx}", "{span.text}" }
            } else {
                span { key: "{idx}", class: "{span.kind.css_class()}", "{span.text}" }
            }
        }
    }
}

/// Diff viewer component supporting Unified & Side-by-Side modes, syntax
/// highlighting, collapsible files/hunks, and inline line comments on both sides.
#[component]
pub fn DiffViewer(
    content: String,
    is_cover_letter: bool,
    #[props(default)] pr_event_id: Option<String>,
    #[props(default)] line_comments: Vec<LineComment>,
    #[props(default)] on_line_comment: Option<EventHandler<(String, usize, String)>>,
    #[props(default)] on_line_comment_with_side: Option<EventHandler<(String, usize, String, String)>>,
) -> Element {
    let mut view_mode = use_signal(|| DiffViewMode::Unified);
    let mut collapsed_files: Signal<HashSet<usize>> = use_signal(HashSet::new);
    let mut collapsed_hunks: Signal<HashMap<(usize, usize), bool>> = use_signal(HashMap::new);
    let mut active_comment_line: Signal<Option<(String, usize, DiffSide)>> = use_signal(|| None);
    let mut comment_text = use_signal(String::new);

    use_effect(use_reactive(&content, move |_| {
        collapsed_files.set(HashSet::new());
        collapsed_hunks.set(HashMap::new());
        active_comment_line.set(None);
        comment_text.set(String::new());
    }));

    let has_commenting =
        pr_event_id.is_some() && (on_line_comment.is_some() || on_line_comment_with_side.is_some());

    let is_diff = !is_cover_letter && is_unified_diff(&content);
    let parsed = use_memo(use_reactive((&is_diff, &content), |(diff, c)| {
        if diff {
            parse_unified_diff(&c)
        } else {
            Default::default()
        }
    }));
    let comment_map = use_memo(use_reactive((&is_diff, &line_comments), |(diff, lc)| {
        if diff {
            build_line_comment_map(&lc)
        } else {
            HashMap::new()
        }
    }));

    if !is_diff {
        return rsx! {
            div { class: "rounded-2xl bg-card border border-border/60 shadow-xs overflow-hidden",
                div { class: "px-4 py-2.5 bg-muted/40 border-b border-border/60",
                    span { class: "text-xs font-medium uppercase tracking-wider text-muted-foreground",
                        if is_cover_letter { "Cover Letter" } else { "Patch Content" }
                    }
                }
                div { class: "p-4",
                    pre { class: "whitespace-pre-wrap text-sm font-mono text-foreground", "{content}" }
                }
            }
        };
    }

    let parsed_ref = parsed.read();
    let files = &parsed_ref.files;
    let total_adds = parsed_ref.total_additions;
    let total_dels = parsed_ref.total_deletions;

    let current_mode = *view_mode.read();
    let comment_map = comment_map.read();

    let unified_colspan = if has_commenting { "5" } else { "4" };

    rsx! {
        div { class: "space-y-4",
            // Summary + View mode segmented toggle
            div { class: "flex flex-wrap items-center justify-between gap-2",
                div { class: "flex items-center gap-3 text-xs text-muted-foreground",
                    span { class: "font-medium text-foreground",
                        "{files.len()} "
                        if files.len() == 1 { "file" } else { "files" }
                        " changed"
                    }
                    span { class: "font-mono text-emerald-700 dark:text-emerald-400 font-medium", "+{total_adds}" }
                    span { class: "font-mono text-red-700 dark:text-red-400 font-medium", "-{total_dels}" }
                }
                div { class: "inline-flex p-0.5 rounded-full bg-muted/70 border border-border/60",
                    button {
                        r#type: "button",
                        class: if current_mode == DiffViewMode::Unified {
                            "px-3 py-1 text-xs rounded-full bg-background text-foreground shadow-2xs font-medium"
                        } else {
                            "px-3 py-1 text-xs rounded-full text-muted-foreground hover:text-foreground transition"
                        },
                        onclick: move |_| {
                            active_comment_line.set(None);
                            comment_text.set(String::new());
                            view_mode.set(DiffViewMode::Unified);
                        },
                        "Unified"
                    }
                    button {
                        r#type: "button",
                        class: if current_mode == DiffViewMode::SideBySide {
                            "px-3 py-1 text-xs rounded-full bg-background text-foreground shadow-2xs font-medium"
                        } else {
                            "px-3 py-1 text-xs rounded-full text-muted-foreground hover:text-foreground transition"
                        },
                        onclick: move |_| {
                            active_comment_line.set(None);
                            comment_text.set(String::new());
                            view_mode.set(DiffViewMode::SideBySide);
                        },
                        "Side by Side"
                    }
                }
            }

            for (section_idx, file) in files.iter().enumerate() {
                {
                    let file_path = file.display_path().to_string();
                    let lang = Language::detect(&file_path);
                    let file_collapsed = collapsed_files.read().contains(&section_idx);
                    rsx! {
                        div {
                            key: "{section_idx}-{file_path}",
                            class: "rounded-2xl bg-card border border-border/60 shadow-xs overflow-hidden",
                            // Collapsible file header
                            button {
                                r#type: "button",
                                class: "w-full px-4 py-2.5 bg-muted/40 border-b border-border/60 flex items-center gap-2 text-left hover:bg-muted/70 transition cursor-pointer",
                                aria_expanded: "{!file_collapsed}",
                                onclick: move |_| {
                                    let mut set = collapsed_files.write();
                                    if !set.remove(&section_idx) {
                                        set.insert(section_idx);
                                    }
                                },
                                if file_collapsed {
                                    icons::ChevronRightIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                                } else {
                                    icons::ChevronDownIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                                }
                                icons::FileSheetIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                                span { class: "text-xs sm:text-sm font-mono font-medium truncate flex-1",
                                    if let (Some(old_p), Some(new_p)) = (&file.old_path, &file.new_path) {
                                        if old_p != new_p && !file.is_new && !file.is_deleted {
                                            "{old_p} → {new_p}"
                                        } else {
                                            "{file_path}"
                                        }
                                    } else {
                                        "{file_path}"
                                    }
                                }
                                if file.is_new {
                                    span { class: "px-1.5 py-0.5 text-[10px] rounded-full bg-emerald-500/15 text-emerald-700 dark:text-emerald-400 font-medium", "Added" }
                                } else if file.is_deleted {
                                    span { class: "px-1.5 py-0.5 text-[10px] rounded-full bg-red-500/15 text-red-700 dark:text-red-400 font-medium", "Deleted" }
                                }
                                span { class: "text-xs font-mono text-emerald-700 dark:text-emerald-400 shrink-0", "+{file.additions}" }
                                span { class: "text-xs font-mono text-red-700 dark:text-red-400 shrink-0", "-{file.deletions}" }
                            }

                            if !file_collapsed {
                                if file.is_binary {
                                    div { class: "px-4 py-6 text-center text-xs text-muted-foreground",
                                        "Binary file changed"
                                    }
                                } else {
                                    div { class: "overflow-x-auto scrollbar-styled",
                                        table {
                                            class: if current_mode == DiffViewMode::SideBySide {
                                                "w-full table-fixed text-xs font-mono leading-5 border-collapse"
                                            } else {
                                                "w-full text-xs font-mono leading-5 border-collapse"
                                            },
                                            tbody {
                                                for (hunk_idx, hunk) in file.hunks.iter().enumerate() {
                                                    {
                                                        let is_collapsed = collapsed_hunks
                                                            .read()
                                                            .get(&(section_idx, hunk_idx))
                                                            .copied()
                                                            .unwrap_or(false);
                                                        let header_text = hunk.header.clone();
                                                        rsx! {
                                                            tr {
                                                                key: "hunk-{hunk_idx}",
                                                                class: "bg-blue-500/10 cursor-pointer hover:bg-blue-500/15 transition",
                                                                tabindex: "0",
                                                                role: "button",
                                                                aria_expanded: "{!is_collapsed}",
                                                                onclick: move |_| {
                                                                    let key = (section_idx, hunk_idx);
                                                                    let mut map = collapsed_hunks.write();
                                                                    let cur = map.get(&key).copied().unwrap_or(false);
                                                                    map.insert(key, !cur);
                                                                },
                                                                onkeydown: move |e: KeyboardEvent| {
                                                                    if matches!(e.key(), Key::Enter) || matches!(e.key(), Key::Character(ref c) if c == " ") {
                                                                        e.prevent_default();
                                                                        let key = (section_idx, hunk_idx);
                                                                        let mut map = collapsed_hunks.write();
                                                                        let cur = map.get(&key).copied().unwrap_or(false);
                                                                        map.insert(key, !cur);
                                                                    }
                                                                },
                                                                td {
                                                                    colspan: if current_mode == DiffViewMode::SideBySide { "4" } else { unified_colspan },
                                                                    class: "px-3 py-1 text-blue-700 dark:text-blue-400 whitespace-pre",
                                                                    div { class: "flex items-center gap-1.5",
                                                                        if is_collapsed {
                                                                            icons::ChevronRightIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                                                        } else {
                                                                            icons::ChevronDownIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                                                        }
                                                                        span { "{header_text}" }
                                                                    }
                                                                }
                                                            }
                                                            if !is_collapsed {
                                                                if current_mode == DiffViewMode::Unified {
                                                                    for (line_idx, diff_line) in hunk.lines.iter().enumerate() {
                                                                        {
                                                                            let (comment_num, comment_side) = match diff_line.kind {
                                                                                DiffLineKind::Remove => (diff_line.old_num, DiffSide::Old),
                                                                                DiffLineKind::Add | DiffLineKind::Context => (diff_line.new_num, DiffSide::New),
                                                                                DiffLineKind::Info => (None, DiffSide::New),
                                                                            };
                                                                            let row_bg = match diff_line.kind {
                                                                                DiffLineKind::Add => "bg-emerald-500/10",
                                                                                DiffLineKind::Remove => "bg-red-500/10",
                                                                                DiffLineKind::Info => "bg-muted/50",
                                                                                DiffLineKind::Context => "",
                                                                            };
                                                                            let existing_comments = comment_num.and_then(|ln| {
                                                                                comment_map.get(&(file_path.clone(), ln, comment_side))
                                                                            });
                                                                            let is_form_open = has_commenting
                                                                                && comment_num.is_some_and(|ln| {
                                                                                    active_comment_line.read().as_ref()
                                                                                        == Some(&(file_path.clone(), ln, comment_side))
                                                                                });
                                                                            let fp_click = file_path.clone();
                                                                            let fp_submit = file_path.clone();
                                                                            rsx! {
                                                                                tr {
                                                                                    key: "u-{hunk_idx}-{line_idx}",
                                                                                    class: "{row_bg} group",
                                                                                    if has_commenting {
                                                                                        td { class: "w-6 text-center select-none border-r border-border/50",
                                                                                            if let Some(ln) = comment_num {
                                                                                                button {
                                                                                                    r#type: "button",
                                                                                                    class: "w-5 h-5 mx-auto rounded hover:bg-primary/15 text-primary opacity-60 sm:opacity-0 sm:group-hover:opacity-100 focus:opacity-100 transition text-xs font-bold flex items-center justify-center cursor-pointer",
                                                                                                    aria_label: "Add comment on line {ln}",
                                                                                                    title: "Add comment on line {ln}",
                                                                                                    onclick: move |e| {
                                                                                                        e.stop_propagation();
                                                                                                        active_comment_line.set(Some((fp_click.clone(), ln, comment_side)));
                                                                                                        comment_text.set(String::new());
                                                                                                    },
                                                                                                    "+"
                                                                                                }
                                                                                            }
                                                                                        }
                                                                                    }
                                                                                    td { class: "w-10 px-2 text-right text-muted-foreground select-none border-r border-border/50",
                                                                                        if let Some(n) = diff_line.old_num { "{n}" }
                                                                                    }
                                                                                    td { class: "w-10 px-2 text-right text-muted-foreground select-none border-r border-border/50",
                                                                                        if let Some(n) = diff_line.new_num { "{n}" }
                                                                                    }
                                                                                    td { class: "w-5 px-1 text-center select-none font-bold",
                                                                                        match diff_line.kind {
                                                                                            DiffLineKind::Add => rsx! { span { class: "text-emerald-700 dark:text-emerald-400", "+" } },
                                                                                            DiffLineKind::Remove => rsx! { span { class: "text-red-700 dark:text-red-400", "-" } },
                                                                                            _ => rsx! { span {} },
                                                                                        }
                                                                                    }
                                                                                    td { class: "px-2 whitespace-pre",
                                                                                        if diff_line.kind == DiffLineKind::Info {
                                                                                            span { class: "text-muted-foreground italic", "{diff_line.content}" }
                                                                                        } else {
                                                                                            HighlightedLineSpans { lang, text: diff_line.content.clone() }
                                                                                        }
                                                                                    }
                                                                                }
                                                                                if let Some(comments) = existing_comments {
                                                                                    for lc in comments.iter() {
                                                                                        tr {
                                                                                            key: "lc-{lc.event_id}",
                                                                                            class: "bg-accent/25",
                                                                                            td { colspan: unified_colspan, class: "px-4 py-2",
                                                                                                InlineLineComment { comment: lc.clone() }
                                                                                            }
                                                                                        }
                                                                                    }
                                                                                }
                                                                                if is_form_open {
                                                                                    if let Some(ln) = comment_num {
                                                                                        tr {
                                                                                            key: "cf-{hunk_idx}-{line_idx}",
                                                                                            class: "bg-accent/20",
                                                                                            td { colspan: unified_colspan, class: "p-3",
                                                                                                InlineCommentComposer {
                                                                                                    comment_text,
                                                                                                    side_label: if comment_side == DiffSide::Old {
                                                                                                        format!("Comment on removed line {ln}")
                                                                                                    } else {
                                                                                                        format!("Comment on line {ln}")
                                                                                                    },
                                                                                                    on_cancel: move |_| {
                                                                                                        active_comment_line.set(None);
                                                                                                        comment_text.set(String::new());
                                                                                                    },
                                                                                                    on_submit: move |_| {
                                                                                                        let text = comment_text.read().clone();
                                                                                                        if !text.trim().is_empty() {
                                                                                                            if let Some(ref handler) = on_line_comment_with_side {
                                                                                                                handler.call((fp_submit.clone(), ln, comment_side.as_str().to_string(), text));
                                                                                                            } else if let Some(ref handler) = on_line_comment {
                                                                                                                handler.call((fp_submit.clone(), ln, text));
                                                                                                            }
                                                                                                            active_comment_line.set(None);
                                                                                                            comment_text.set(String::new());
                                                                                                        }
                                                                                                    },
                                                                                                }
                                                                                            }
                                                                                        }
                                                                                    }
                                                                                }
                                                                            }
                                                                        }
                                                                    }
                                                                } else {
                                                                    // Side-by-side mode
                                                                    for (row_idx, row) in build_side_by_side_rows(&hunk.lines).into_iter().enumerate() {
                                                                        {
                                                                            let fp_left = file_path.clone();
                                                                            let fp_right = file_path.clone();
                                                                            let fp_submit = file_path.clone();
                                                                            let left_comments = row.left_num.and_then(|ln| {
                                                                                (row.left_kind == SideKind::Remove)
                                                                                    .then(|| comment_map.get(&(file_path.clone(), ln, DiffSide::Old)))
                                                                                    .flatten()
                                                                            });
                                                                            let right_comments = row.right_num.and_then(|ln| {
                                                                                comment_map.get(&(file_path.clone(), ln, DiffSide::New))
                                                                            });
                                                                            let active_target = active_comment_line.read().clone();
                                                                            let open_for_row: Option<(usize, DiffSide)> = active_target.and_then(|(f, ln, side)| {
                                                                                if f != file_path {
                                                                                    return None;
                                                                                }
                                                                                match side {
                                                                                    DiffSide::Old if row.left_num == Some(ln) && row.left_kind == SideKind::Remove => Some((ln, side)),
                                                                                    DiffSide::New if row.right_num == Some(ln) => Some((ln, side)),
                                                                                    _ => None,
                                                                                }
                                                                            });
                                                                            rsx! {
                                                                                tr { key: "sbs-{hunk_idx}-{row_idx}", class: "group",
                                                                                    td { class: "w-11 px-2 text-right text-muted-foreground select-none border-r border-border/50 align-top",
                                                                                        if let Some(n) = row.left_num {
                                                                                            if has_commenting && row.left_kind == SideKind::Remove {
                                                                                                button {
                                                                                                    r#type: "button",
                                                                                                    class: "hover:text-primary cursor-pointer",
                                                                                                    title: "Add comment on removed line {n}",
                                                                                                    onclick: move |_| {
                                                                                                        active_comment_line.set(Some((fp_left.clone(), n, DiffSide::Old)));
                                                                                                        comment_text.set(String::new());
                                                                                                    },
                                                                                                    "{n}"
                                                                                                }
                                                                                            } else {
                                                                                                "{n}"
                                                                                            }
                                                                                        }
                                                                                    }
                                                                                    td {
                                                                                        class: match row.left_kind {
                                                                                            SideKind::Remove => "w-[calc(50%-2.75rem)] px-2 whitespace-pre-wrap break-all bg-red-500/10 border-r border-border/50 align-top",
                                                                                            SideKind::Empty => "w-[calc(50%-2.75rem)] px-2 bg-muted/25 border-r border-border/50 align-top",
                                                                                            _ => "w-[calc(50%-2.75rem)] px-2 whitespace-pre-wrap break-all border-r border-border/50 align-top",
                                                                                        },
                                                                                        if let Some(ref text) = row.left_content {
                                                                                            HighlightedLineSpans { lang, text: text.clone() }
                                                                                        }
                                                                                    }
                                                                                    td { class: "w-11 px-2 text-right text-muted-foreground select-none border-r border-border/50 align-top",
                                                                                        if let Some(n) = row.right_num {
                                                                                            if has_commenting {
                                                                                                button {
                                                                                                    r#type: "button",
                                                                                                    class: "hover:text-primary cursor-pointer",
                                                                                                    title: "Add comment on line {n}",
                                                                                                    onclick: move |_| {
                                                                                                        active_comment_line.set(Some((fp_right.clone(), n, DiffSide::New)));
                                                                                                        comment_text.set(String::new());
                                                                                                    },
                                                                                                    "{n}"
                                                                                                }
                                                                                            } else {
                                                                                                "{n}"
                                                                                            }
                                                                                        }
                                                                                    }
                                                                                    td {
                                                                                        class: match row.right_kind {
                                                                                            SideKind::Add => "w-[calc(50%-2.75rem)] px-2 whitespace-pre-wrap break-all bg-emerald-500/10 align-top",
                                                                                            SideKind::Empty => "w-[calc(50%-2.75rem)] px-2 bg-muted/25 align-top",
                                                                                            _ => "w-[calc(50%-2.75rem)] px-2 whitespace-pre-wrap break-all align-top",
                                                                                        },
                                                                                        if let Some(ref text) = row.right_content {
                                                                                            HighlightedLineSpans { lang, text: text.clone() }
                                                                                        }
                                                                                    }
                                                                                }
                                                                                if let Some(comments) = left_comments {
                                                                                    for lc in comments.iter() {
                                                                                        tr { key: "sbs-lc-old-{lc.event_id}", class: "bg-accent/25",
                                                                                            td { colspan: "4", class: "px-4 py-2",
                                                                                                InlineLineComment { comment: lc.clone() }
                                                                                            }
                                                                                        }
                                                                                    }
                                                                                }
                                                                                if let Some(comments) = right_comments {
                                                                                    for lc in comments.iter() {
                                                                                        tr { key: "sbs-lc-new-{lc.event_id}", class: "bg-accent/25",
                                                                                            td { colspan: "4", class: "px-4 py-2",
                                                                                                InlineLineComment { comment: lc.clone() }
                                                                                            }
                                                                                        }
                                                                                    }
                                                                                }
                                                                                if let Some((ln, side)) = open_for_row {
                                                                                    tr { key: "sbs-cf-{hunk_idx}-{row_idx}", class: "bg-accent/20",
                                                                                        td { colspan: "4", class: "p-3",
                                                                                            InlineCommentComposer {
                                                                                                comment_text,
                                                                                                side_label: if side == DiffSide::Old {
                                                                                                    format!("Comment on removed line {ln}")
                                                                                                } else {
                                                                                                    format!("Comment on line {ln}")
                                                                                                },
                                                                                                on_cancel: move |_| {
                                                                                                    active_comment_line.set(None);
                                                                                                    comment_text.set(String::new());
                                                                                                },
                                                                                                on_submit: move |_| {
                                                                                                    let text = comment_text.read().clone();
                                                                                                    if !text.trim().is_empty() {
                                                                                                        if let Some(ref handler) = on_line_comment_with_side {
                                                                                                            handler.call((fp_submit.clone(), ln, side.as_str().to_string(), text));
                                                                                                        } else if let Some(ref handler) = on_line_comment {
                                                                                                            handler.call((fp_submit.clone(), ln, text));
                                                                                                        }
                                                                                                        active_comment_line.set(None);
                                                                                                        comment_text.set(String::new());
                                                                                                    }
                                                                                                },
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

#[component]
fn InlineCommentComposer(
    mut comment_text: Signal<String>,
    side_label: String,
    on_cancel: EventHandler<()>,
    on_submit: EventHandler<()>,
) -> Element {
    rsx! {
        div { class: "space-y-2 font-sans",
            div { class: "text-xs font-medium text-muted-foreground", "{side_label}" }
            textarea {
                class: "w-full px-3 py-2 text-sm bg-background border border-border rounded-xl focus:outline-hidden focus:ring-2 focus:ring-primary/50 resize-y",
                placeholder: "Write a review comment...",
                rows: 3,
                value: "{comment_text}",
                oninput: move |e| comment_text.set(e.value()),
            }
            div { class: "flex justify-end gap-2",
                button {
                    r#type: "button",
                    class: "px-3 py-1.5 text-xs text-muted-foreground hover:text-foreground transition rounded-full cursor-pointer",
                    onclick: move |_| on_cancel.call(()),
                    "Cancel"
                }
                button {
                    r#type: "button",
                    class: "px-3.5 py-1.5 text-xs font-semibold text-white rounded-full bg-gradient-to-br from-blue-500 to-blue-600 hover:from-blue-600 hover:to-blue-700 disabled:opacity-50 transition cursor-pointer",
                    disabled: comment_text.read().trim().is_empty(),
                    onclick: move |_| on_submit.call(()),
                    "Comment"
                }
            }
        }
    }
}

#[component]
fn InlineLineComment(comment: LineComment) -> Element {
    let profile = crate::stores::profiles::get_cached_profile_tracked(&comment.pubkey);
    let author_name = profile
        .as_ref()
        .and_then(|p| p.resolved_name())
        .unwrap_or_else(|| format_npub_short(&comment.pubkey));
    let picture = profile.as_ref().and_then(|p| p.picture.clone());
    rsx! {
        div { class: "p-3 rounded-xl bg-card border border-border/70 font-sans space-y-1.5",
            div { class: "flex items-center justify-between gap-2",
                div { class: "flex items-center gap-2 min-w-0",
                    UserAvatar {
                        picture,
                        name: author_name.clone(),
                        class: "w-5 h-5".to_string(),
                        author_pubkey: Some(comment.pubkey.clone()),
                    }
                    span { class: "text-xs font-semibold text-foreground truncate", "{author_name}" }
                    if comment.side.as_deref() == Some("old") {
                        span { class: "px-1.5 py-0.5 text-[10px] rounded bg-red-500/15 text-red-700 dark:text-red-400", "old line" }
                    }
                }
                span { class: "text-[11px] text-muted-foreground shrink-0",
                    {format_relative_time_or(comment.created_at, "Unknown")}
                }
            }
            p { class: "text-sm text-foreground whitespace-pre-wrap", "{comment.content}" }
        }
    }
}
