//! Isolated O(1) follow-authored NIP-56 report banner for any feed card.

use crate::components::icons::AlertTriangleIcon;
use dioxus::prelude::*;

#[component]
pub fn NoteFollowReportBanner(event_id: String) -> Element {
    let warn_enabled = {
        use crate::stores::settings_store::AppSettingsStoreExt;
        *crate::stores::settings_store::SETTINGS
            .resolve()
            .warn_follow_reports()
            .read()
    };
    if !warn_enabled {
        return rsx! {};
    }
    let follow_reports = crate::stores::social::wot_store::follow_reports_for_event(&event_id);
    if follow_reports.is_empty() {
        return rsx! {};
    }
    let reason = follow_reports[0].report_type.clone();
    let count = follow_reports.len();
    rsx! {
        div {
            class: "mb-2 rounded-lg border border-destructive/40 bg-destructive/10 px-2.5 py-1.5 text-xs text-destructive flex items-center gap-1.5",
            AlertTriangleIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
            span {
                if count == 1 {
                    "Reported by 1 account you follow ({reason})"
                } else {
                    "Reported by {count} accounts you follow ({reason})"
                }
            }
        }
    }
}
