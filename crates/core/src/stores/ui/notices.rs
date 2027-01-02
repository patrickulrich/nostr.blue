//! Unified typed background user notices rendered by [`GlobalToastDrainer`].
//!
//! Replaces ad-hoc English string tuples across background tasks (publish
//! queue, trade monitors, account switching, scheduled posts) with one
//! exhaustive typed enum.

use dioxus::prelude::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum NoticeLevel {
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum UserNotice {
    PublishFailed { label: String, error: String },
    OfflineChangesRebased { count: usize },
    UndeliveredOnLogout { count: usize },
    CacheRecovery { error: String, degraded: bool },
    TradeAlert { title: String, body: String },
    AccountSwitched { label: String },
    ScheduledPublished { count: usize },
    General { level: NoticeLevel, title: String, body: String },
}

pub static USER_NOTICES: GlobalSignal<Vec<UserNotice>> = Signal::global(Vec::new);

/// Queue a typed [`UserNotice`] for display by the root toast drainer.
pub fn push_notice(notice: UserNotice) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let mut queue = USER_NOTICES.write();
    if queue.len() >= 64 {
        queue.remove(0);
    }
    queue.push(notice);
}

/// Drain all queued [`UserNotice`] entries.
pub fn drain_notices() -> Vec<UserNotice> {
    if dioxus::core::Runtime::try_current().is_none() {
        return Vec::new();
    }
    std::mem::take(&mut *USER_NOTICES.write())
}
