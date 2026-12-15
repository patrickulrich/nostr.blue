//! Shows, as toasts, what work running outside any component leaves behind.
//!
//! All background queues (`ui::notices::USER_NOTICES`,
//! `mostro::MOSTRO_BACKGROUND_TOASTS`, `publish_queue::PUBLISH_NOTICES`)
//! converge here into one typed [`UserNotice`] rendering pipeline.

use crate::stores::ui::notices::{self, NoticeLevel, UserNotice};
#[cfg(feature = "mostro")]
use crate::stores::mostro;
use crate::stores::publish_queue;
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions, Toasts};
use std::time::Duration;

/// How long a background notice stays up.
const NOTICE_SECONDS: u64 = 8;

fn render_user_notice(toast: &Toasts, notice: UserNotice) {
    match notice {
        UserNotice::PublishFailed { label, error } => toast.error(
            format!("{label} failed to publish"),
            ToastOptions::new()
                .description(format!(
                    "{error} — it stays in the publish queue for a manual retry"
                ))
                .duration(Duration::from_secs(NOTICE_SECONDS)),
        ),
        UserNotice::OfflineChangesRebased { count } => toast.warning(
            format!(
                "{count} offline change{} did not stick",
                if count == 1 { "" } else { "s" }
            ),
            ToastOptions::new()
                .description(
                    "A newer version of that list was published from another \
                     device; please make the change again.",
                )
                .duration(Duration::from_secs(NOTICE_SECONDS)),
        ),
        UserNotice::UndeliveredOnLogout { count } => toast.warning(
            format!(
                "{count} unsent item{} kept",
                if count == 1 { "" } else { "s" }
            ),
            ToastOptions::new()
                .description(
                    "They could not be delivered before you signed out and will be \
                     sent next time you're online.",
                )
                .duration(Duration::from_secs(6)),
        ),
        UserNotice::CacheRecovery { error, degraded } => {
            if degraded {
                toast.warning(
                    "Local cache recovery paused".to_string(),
                    ToastOptions::new()
                        .description(format!(
                            "{error}. Automatic rebuilds kept failing — publishing \
                             continues, and the local caches will be rebuilt on the \
                             next app restart."
                        ))
                        .duration(Duration::from_secs(30)),
                );
            } else {
                let action = if cfg!(target_arch = "wasm32") {
                    "Reloading to rebuild the local caches…"
                } else {
                    "The local caches will be rebuilt on the next app restart."
                };
                toast.warning(
                    "Local cache corrupted — rebuilding".to_string(),
                    ToastOptions::new()
                        .description(format!("{error}. {action}"))
                        .duration(Duration::from_secs(3)),
                );
            }
        }
        UserNotice::TradeAlert { title, body } => toast.warning(
            title,
            ToastOptions::new()
                .description(body)
                .duration(Duration::from_secs(NOTICE_SECONDS)),
        ),
        UserNotice::AccountSwitched { label } => toast.success(
            "Switched account".to_string(),
            ToastOptions::new()
                .description(label)
                .duration(Duration::from_secs(3)),
        ),
        UserNotice::ScheduledPublished { count } => toast.success(
            format!(
                "Published {count} scheduled post{}",
                if count == 1 { "" } else { "s" }
            ),
            ToastOptions::new().duration(Duration::from_secs(4)),
        ),
        UserNotice::General { level, title, body } => {
            let opts = ToastOptions::new()
                .description(body)
                .duration(Duration::from_secs(NOTICE_SECONDS));
            match level {
                NoticeLevel::Info => toast.info(title, opts),
                NoticeLevel::Success => toast.success(title, opts),
                NoticeLevel::Warning => toast.warning(title, opts),
                NoticeLevel::Error => toast.error(title, opts),
            }
        }
    }
}

#[component]
pub fn GlobalToastDrainer() -> Element {
    use_effect(move || {
        if notices::USER_NOTICES.read().is_empty() {
            return;
        }
        let toast = consume_toast();
        for notice in notices::drain_notices() {
            render_user_notice(&toast, notice);
        }
    });

    #[cfg(feature = "mostro")]
    use_effect(move || {
        if mostro::MOSTRO_BACKGROUND_TOASTS.read().is_empty() {
            return;
        }
        let toast = consume_toast();
        for (title, body) in mostro::drain_background_toasts() {
            render_user_notice(&toast, UserNotice::TradeAlert { title, body });
        }
    });

    use_effect(move || {
        if publish_queue::PUBLISH_NOTICES.read().is_empty() {
            return;
        }
        let toast = consume_toast();
        for notice in publish_queue::drain_notices() {
            use publish_queue::PublishNotice::*;
            let unified = match notice {
                Failed { label, error } => UserNotice::PublishFailed { label, error },
                Rebased { count } => UserNotice::OfflineChangesRebased { count },
                Undelivered { count } => UserNotice::UndeliveredOnLogout { count },
                CacheRecovery { error } => UserNotice::CacheRecovery {
                    error,
                    degraded: false,
                },
                #[cfg(target_arch = "wasm32")]
                CacheRecoveryDegraded { error } => UserNotice::CacheRecovery {
                    error,
                    degraded: true,
                },
            };
            render_user_notice(&toast, unified);
        }
    });

    rsx! {}
}
