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
        let mut tick: u64 = 0;
        loop {
            crate::platform::timer::sleep(POLL_INTERVAL).await;
            tick = tick.wrapping_add(1);
            if !*crate::stores::nostr_client::CLIENT_INITIALIZED.peek()
                || !*crate::stores::nostr_client::HAS_SIGNER.peek()
                || !*crate::stores::ui::online_status::ONLINE_STATUS.peek()
            {
                continue;
            }
            let session = crate::stores::auth_store::session_generation();
            if !mostro::trade_store::monitored_trades_all_daemons().is_empty() {
                mostro::client::backfill_active_trades().await;
            }
            if !crate::stores::auth_store::session_current(session) {
                continue;
            }
            // Every 5 minutes: targeted `#d` relay reconciliation for active
            // trades and open disputes so missed DMs self-heal cleanly.
            if tick.is_multiple_of(5) {
                mostro::reconciliation::reconcile_active_trades_and_disputes_from_relays().await;
            }
            if !crate::stores::auth_store::session_current(session) {
                continue;
            }
            if mostro::notification_store::is_dirty()
                && let Err(e) = mostro::notification_store::publish().await
            {
                log::debug!("Mostro notifications blob sync failed (non-fatal): {e}");
            }
        }
    });
    rsx! {}
}
