//! What Mostro needs done while the app is open, whatever page is showing.

use crate::stores::mostro;
use dioxus::prelude::*;
use std::time::Duration;

/// How often to look for what arrived while the app was in the background.
const POLL_INTERVAL: Duration = Duration::from_secs(60);

/// Every minute: fetch what happened to the active trades while the app was
/// in the background (a push notification wakes the device; the service
/// worker shows the system notification; this brings the trades up to date
/// whether or not the user comes back), and publish the notification history
/// when a burst of pushes marked it dirty — one publish per burst.
#[component]
pub fn MostroBackgroundUpkeep() -> Element {
    use_future(move || async move {
        loop {
            crate::platform::timer::sleep(POLL_INTERVAL).await;
            if !mostro::trade_store::active_trades().is_empty() {
                mostro::client::backfill_active_trades().await;
            }
            if mostro::notification_store::is_dirty() {
                if let Err(e) = mostro::notification_store::publish().await {
                    log::debug!("Mostro notifications publish failed (non-fatal): {e}");
                }
            }
        }
    });
    rsx! {}
}
