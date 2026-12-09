//! Shows, as toasts, what work running outside any component leaves behind.
//!
//! The Mostro trade monitor and the publish queue's processor run in tasks
//! of their own, where no toast can be shown; each pushes into a queue
//! (`mostro::MOSTRO_BACKGROUND_TOASTS`, `publish_queue::PUBLISH_NOTICES`).
//! This component, mounted at the app root next to the toast provider,
//! shows each entry when its queue changes.

use crate::stores::{mostro, publish_queue};
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use std::time::Duration;

/// How long a background notice stays up.
const NOTICE_SECONDS: u64 = 8;

#[component]
pub fn GlobalToastDrainer() -> Element {
    // Each effect reads its queue inside the closure: an effect re-runs only
    // when a signal read *inside* it changes, and the queue's length read
    // beforehand (outside) would register no dependency.
    use_effect(move || {
        if mostro::MOSTRO_BACKGROUND_TOASTS.read().is_empty() {
            return;
        }
        let toast = consume_toast();
        for (title, body) in mostro::drain_background_toasts() {
            toast.warning(
                title,
                ToastOptions::new()
                    .description(body)
                    .duration(Duration::from_secs(NOTICE_SECONDS)),
            );
        }
    });

    use_effect(move || {
        if publish_queue::PUBLISH_NOTICES.read().is_empty() {
            return;
        }
        let toast = consume_toast();
        for notice in publish_queue::drain_notices() {
            use publish_queue::PublishNotice::*;
            match notice {
                Failed { label, error } => toast.error(
                    format!("{label} failed to publish"),
                    ToastOptions::new()
                        .description(format!(
                            "{error} — it stays in the publish queue for a manual retry"
                        ))
                        .duration(Duration::from_secs(NOTICE_SECONDS)),
                ),
                Rebased { count } => toast.warning(
                    format!("{count} offline change{} did not stick", if count == 1 { "" } else { "s" }),
                    ToastOptions::new()
                        .description(
                            "A newer version of that list was published from another \
                             device; please make the change again.",
                        )
                        .duration(Duration::from_secs(NOTICE_SECONDS)),
                ),
                Undelivered { count } => toast.warning(
                    format!("{count} unsent item{} kept", if count == 1 { "" } else { "s" }),
                    ToastOptions::new()
                        .description(
                            "They could not be delivered before you signed out and will be \
                             sent next time you're online.",
                        )
                        .duration(Duration::from_secs(6)),
                ),
                CacheRecovery { error } => {
                    // The reload happens on wasm only (`processor.rs` sets the
                    // flag and reloads there); on native the caches are rebuilt
                    // by the next launch's boot probe, so that is what it says.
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
                #[cfg(target_arch = "wasm32")]
                CacheRecoveryDegraded { error } => {
                    // Reload recovery ran out of tries: say so and stay up,
                    // rather than reload the app again and again.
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
                }
            }
        }
    });

    rsx! {}
}
