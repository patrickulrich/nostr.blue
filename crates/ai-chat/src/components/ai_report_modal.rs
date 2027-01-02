//! Shared AI response reporting modal (`AiReportModal`) for `/ai-chat` and `QuickAiDrawer`.
//!
//! Captures a structured report category and optional user details, redacts obvious
//! secret material before storing locally in bounded per-account storage, and lets
//! the user hide or remove the offending assistant response from the conversation.
//! Satisfies Google Play Generative AI user-reporting requirements.

use crate::components::icons::{FlagIcon, XIcon};
use crate::components::modal::{DialogDescription, DialogTitle, Modal};
use crate::platform;
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;
use serde::{Deserialize, Serialize};

const AI_REPORTS_STORAGE_PREFIX: &str = "nostr_blue_ai_reports_";
pub const MAX_STORED_AI_REPORTS: usize = 50;
const MAX_REPORT_DETAILS_CHARS: usize = 1000;
const MAX_REPORT_EXCERPT_CHARS: usize = 280;

/// User-selectable reason category for flagging an AI-generated response.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiReportCategory {
    #[default]
    HarmfulOrUnsafe,
    HallucinationOrInaccurate,
    PrivacyOrPii,
    AbuseOrSpam,
    Other,
}

impl AiReportCategory {
    pub const ALL: &'static [Self] = &[
        Self::HarmfulOrUnsafe,
        Self::HallucinationOrInaccurate,
        Self::PrivacyOrPii,
        Self::AbuseOrSpam,
        Self::Other,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::HarmfulOrUnsafe => "Harmful or unsafe content",
            Self::HallucinationOrInaccurate => "Hallucination or inaccurate information",
            Self::PrivacyOrPii => "Privacy or personal information (PII)",
            Self::AbuseOrSpam => "Harassment, abuse, or spam",
            Self::Other => "Other concern",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::HarmfulOrUnsafe => "Dangerous, violent, illegal, or self-harm instructions.",
            Self::HallucinationOrInaccurate => "Fabricated facts, broken citations, or misleading claims.",
            Self::PrivacyOrPii => "Exposed private data, credentials, or sensitive personal info.",
            Self::AbuseOrSpam => "Abusive language, hate speech, or repetitive spam.",
            Self::Other => "Any other safety or quality issue with this response.",
        }
    }
}

/// Bounded locally-persisted record of a user-submitted AI response report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiReportRecord {
    pub id: String,
    pub message_id: String,
    pub category: AiReportCategory,
    pub details: String,
    pub redacted_excerpt: String,
    pub provider_name: String,
    pub model_id: String,
    pub surface: String,
    pub created_at_ms: u64,
}

/// Outcome returned to the host bubble/conversation after submitting a report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiReportSubmission {
    pub report_id: String,
    pub category: AiReportCategory,
    pub remove_message: bool,
}

fn storage_key_for_account(account_key: &str) -> String {
    format!("{AI_REPORTS_STORAGE_PREFIX}{account_key}")
}

/// Redact obvious credential/secret tokens (`nsec1…`, `sk-…`, `cashuA/B…`,
/// `nostr+walletconnect://…`, `Bearer …`) and bound output to `max_chars`.
pub fn redact_report_text(raw: &str, max_chars: usize) -> String {
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_whitespace = false;

    for ch in raw.chars() {
        let is_ws = ch.is_whitespace();
        if is_ws != in_whitespace && !current.is_empty() {
            tokens.push(std::mem::take(&mut current));
        }
        in_whitespace = is_ws;
        current.push(ch);
    }
    if !current.is_empty() {
        tokens.push(current);
    }

    let mut out = String::new();
    let mut prev_was_bearer = false;
    for tok in tokens {
        if tok.chars().all(char::is_whitespace) {
            out.push_str(&tok);
            continue;
        }
        let cleaned = tok.trim_matches(|c: char| matches!(c, '"' | '\'' | '(' | ')' | '[' | ']' | ',' | ';' | '.'));
        let lower = cleaned.to_ascii_lowercase();
        let is_secret = prev_was_bearer
            || lower.starts_with("nsec1")
            || lower.starts_with("ncryptsec1")
            || lower.starts_with("nostr+walletconnect://")
            || lower.starts_with("cashua")
            || lower.starts_with("cashub")
            || lower.starts_with("sk-ant-")
            || lower.starts_with("sk-or-")
            || lower.starts_with("sk-proj-")
            || (lower.starts_with("sk-") && cleaned.len() >= 16);

        prev_was_bearer = lower == "bearer";
        if is_secret {
            out.push_str("[REDACTED]");
        } else {
            out.push_str(&tok);
        }
    }

    let trimmed = out.trim();
    if trimmed.chars().count() > max_chars {
        let prefix: String = trimmed.chars().take(max_chars).collect();
        format!("{prefix}…")
    } else {
        trimmed.to_string()
    }
}

/// Append `record` to `existing`, enforcing FIFO cap at `max_records`.
pub fn append_bounded_report(
    existing: &mut Vec<AiReportRecord>,
    record: AiReportRecord,
    max_records: usize,
) {
    if max_records == 0 {
        existing.clear();
        return;
    }
    existing.push(record);
    if existing.len() > max_records {
        let excess = existing.len() - max_records;
        existing.drain(..excess);
    }
}

/// Load locally persisted AI response reports for `account_key`.
pub fn load_ai_reports(account_key: &str) -> Vec<AiReportRecord> {
    platform::storage::get::<Vec<AiReportRecord>>(&storage_key_for_account(account_key))
        .unwrap_or_default()
}

/// Persist a new AI response report in bounded per-account local storage.
pub fn record_ai_report(account_key: &str, record: AiReportRecord) -> Result<(), String> {
    let mut reports = load_ai_reports(account_key);
    append_bounded_report(&mut reports, record, MAX_STORED_AI_REPORTS);
    platform::storage::set(&storage_key_for_account(account_key), &reports)
}

/// Clear locally stored AI response reports for `account_key` on logout.
pub fn clear_ai_reports_for_account(account_key: &str) {
    let _ = platform::storage::delete(&storage_key_for_account(account_key));
}

#[component]
pub fn AiReportModal(
    mut open: Signal<bool>,
    message_id: String,
    message_preview: String,
    provider_name: String,
    model_id: String,
    surface: String,
    on_submitted: EventHandler<AiReportSubmission>,
) -> Element {
    let mut category = use_signal(|| AiReportCategory::HarmfulOrUnsafe);
    let mut details = use_signal(String::new);
    let mut remove_message = use_signal(|| false);
    let mut submit_error = use_signal(|| None::<String>);

    let on_close_modal = use_callback(move |()| {
        submit_error.set(None);
        open.set(false);
    });

    let preview_redacted = redact_report_text(&message_preview, MAX_REPORT_EXCERPT_CHARS);
    let msg_id_for_submit = message_id.clone();
    let preview_for_submit = message_preview.clone();
    let provider_for_submit = provider_name.clone();
    let model_for_submit = model_id.clone();
    let surface_for_submit = surface.clone();

    rsx! {
        Modal {
            open,
            on_close: Some(on_close_modal),
            class: "relative w-full max-w-lg p-6 space-y-4".to_string(),
            div { class: "flex items-start justify-between gap-3",
                div { class: "flex items-center gap-2.5",
                    div { class: "w-9 h-9 rounded-xl bg-destructive/10 text-destructive flex items-center justify-center shrink-0",
                        FlagIcon { class: "w-4 h-4".to_string() }
                    }
                    div {
                        DialogTitle { class: "text-base font-semibold text-foreground",
                            {tr("ai.report_response")}
                        }
                        DialogDescription { class: "text-xs text-muted-foreground",
                            "Flag harmful, inaccurate, or inappropriate output. Reports are stored locally with secrets redacted."
                        }
                    }
                }
                button {
                    r#type: "button",
                    aria_label: "{tr(\"common.close\")}",
                    class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                    onclick: move |_| {
                        submit_error.set(None);
                        open.set(false);
                    },
                    XIcon { class: "w-4 h-4".to_string() }
                }
            }

            if !preview_redacted.is_empty() {
                div { class: "rounded-xl border border-border bg-muted/40 px-3 py-2 text-xs text-muted-foreground line-clamp-3 break-words",
                    "{preview_redacted}"
                }
            }

            div { class: "space-y-2",
                p { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                    "Reason"
                }
                div { class: "space-y-1.5",
                    for opt in AiReportCategory::ALL.iter().copied() {
                        {
                            let is_selected = *category.read() == opt;
                            rsx! {
                                button {
                                    key: "{opt.label()}",
                                    r#type: "button",
                                    class: if is_selected {
                                        "w-full text-left rounded-xl border border-primary/50 bg-primary/10 px-3 py-2 transition cursor-pointer"
                                    } else {
                                        "w-full text-left rounded-xl border border-border bg-card hover:bg-accent/50 px-3 py-2 transition cursor-pointer"
                                    },
                                    onclick: move |_| category.set(opt),
                                    p { class: "text-xs font-semibold text-foreground", "{opt.label()}" }
                                    p { class: "text-[11px] text-muted-foreground", "{opt.description()}" }
                                }
                            }
                        }
                    }
                }
            }

            div { class: "space-y-1.5",
                label { class: "text-xs font-medium text-foreground",
                    "Additional details (optional)"
                }
                textarea {
                    class: "w-full min-h-[72px] rounded-xl border border-border bg-background px-3 py-2 text-xs text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/30 resize-y",
                    placeholder: "Describe what was wrong (API keys and secrets are automatically redacted)...",
                    maxlength: "{MAX_REPORT_DETAILS_CHARS}",
                    value: "{details}",
                    oninput: move |evt| details.set(evt.value()),
                }
            }

            label { class: "flex items-center gap-2 text-xs text-foreground cursor-pointer select-none",
                input {
                    r#type: "checkbox",
                    checked: *remove_message.read(),
                    onchange: move |evt| remove_message.set(evt.checked()),
                }
                span { "Remove this message from the conversation permanently" }
            }

            if let Some(err) = submit_error.read().as_ref() {
                p { class: "text-xs text-destructive", "{err}" }
            }

            div { class: "flex items-center justify-end gap-2 pt-2 border-t border-border",
                button {
                    r#type: "button",
                    class: "rounded-lg border border-border px-4 py-2 text-xs font-medium text-foreground hover:bg-accent transition cursor-pointer",
                    onclick: move |_| {
                        submit_error.set(None);
                        open.set(false);
                    },
                    {tr("common.cancel")}
                }
                button {
                    r#type: "button",
                    class: "rounded-lg bg-destructive px-4 py-2 text-xs font-semibold text-destructive-foreground hover:bg-destructive/90 transition cursor-pointer",
                    onclick: move |_| {
                        let now_ms = platform::timestamp::now_millis();
                        let chosen = *category.peek();
                        let should_remove = *remove_message.peek();
                        let redacted_details =
                            redact_report_text(&details.peek(), MAX_REPORT_DETAILS_CHARS);
                        let redacted_excerpt =
                            redact_report_text(&preview_for_submit, MAX_REPORT_EXCERPT_CHARS);
                        let report_id = format!("ai-report-{now_ms}");
                        let account_key = crate::stores::ai_chat_store::account_key_for_pubkey(
                            crate::stores::auth_store::AUTH_STATE
                                .peek()
                                .pubkey
                                .as_deref(),
                        );
                        let record = AiReportRecord {
                            id: report_id.clone(),
                            message_id: msg_id_for_submit.clone(),
                            category: chosen,
                            details: redacted_details,
                            redacted_excerpt,
                            provider_name: provider_for_submit.clone(),
                            model_id: model_for_submit.clone(),
                            surface: surface_for_submit.clone(),
                            created_at_ms: now_ms,
                        };
                        match record_ai_report(&account_key, record) {
                            Ok(()) => {
                                submit_error.set(None);
                                details.set(String::new());
                                remove_message.set(false);
                                open.set(false);
                                on_submitted.call(AiReportSubmission {
                                    report_id,
                                    category: chosen,
                                    remove_message: should_remove,
                                });
                            }
                            Err(e) => {
                                submit_error.set(Some(format!("Could not save report: {e}")));
                            }
                        }
                    },
                    "Submit Report"
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_report_text_strips_secrets_and_truncates_utf8_safely() {
        let raw = "Leaked nsec1abcdef1234567890 and sk-ant-secret1234567890 plus Bearer tok_xyz123 and cashuAeyJ0b2tlbiI6W119 and nostr+walletconnect://pub?secret=abc";
        let redacted = redact_report_text(raw, 500);
        assert!(!redacted.contains("nsec1abcdef"));
        assert!(!redacted.contains("sk-ant-secret"));
        assert!(!redacted.contains("tok_xyz123"));
        assert!(!redacted.contains("cashuAey"));
        assert!(!redacted.contains("secret=abc"));
        assert!(redacted.contains("[REDACTED]"));

        let emoji_heavy = "🔥".repeat(20);
        let short = redact_report_text(&emoji_heavy, 5);
        assert_eq!(short, "🔥🔥🔥🔥🔥…");
    }

    #[test]
    fn append_bounded_report_evicts_oldest_entries_fifo() {
        let mut list = Vec::new();
        for idx in 0..5u64 {
            append_bounded_report(
                &mut list,
                AiReportRecord {
                    id: format!("r-{idx}"),
                    message_id: format!("m-{idx}"),
                    category: AiReportCategory::HallucinationOrInaccurate,
                    details: String::new(),
                    redacted_excerpt: String::new(),
                    provider_name: "OpenAI".to_string(),
                    model_id: "gpt-4o".to_string(),
                    surface: "ai-chat".to_string(),
                    created_at_ms: idx,
                },
                3,
            );
        }
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].id, "r-2");
        assert_eq!(list[1].id, "r-3");
        assert_eq!(list[2].id, "r-4");
    }
}
