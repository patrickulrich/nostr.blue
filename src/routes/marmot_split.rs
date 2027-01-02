//! Marmot / MLS encrypted messaging vertical (`/marmot/*`) route wrappers and
//! coarse `wasm-split` chunk boundary (chunk #18, `module = "marmot"`).
//!
//! All `/marmot`, `/marmot/new`, `/marmot/:group_id`, `/marmot/:group_id/info`,
//! `/marmot/devices`, and embedded `/dms` Marmot conversation views dispatch
//! through [`MARMOT_LOADER`] so `nostrblue-marmot-ui` stays completely out of
//! `main.wasm`.

use std::sync::Once;

use dioxus::prelude::*;

use crate::components::lazy_vertical::LazyVerticalBoundary;

static MARMOT_CHUNK_INIT: Once = Once::new();

fn ensure_marmot_chunk_initialized() {
    MARMOT_CHUNK_INIT.call_once(|| {
        nostrblue_core::lifecycle::register_marmot_ui_port(std::sync::Arc::new(RootMarmotUiPort));
        nostrblue_marmot_ui::init();
    });
}

#[derive(Clone, PartialEq)]
pub enum MarmotChunkArgs {
    DMs,
    Home,
    New,
    Group { group_id: String },
    GroupInfo { group_id: String },
    Devices,
    EmbeddedChat { group_id: String },
    ActiveCallOverlay,
    LiveWatcher { marmot_vault_ready: bool },
}

fn render_marmot_chunk(args: MarmotChunkArgs) -> Element {
    ensure_marmot_chunk_initialized();
    match args {
        MarmotChunkArgs::DMs => rsx! { crate::routes::dms::DMs {} },
        MarmotChunkArgs::Home => rsx! { nostrblue_marmot_ui::routes::MarmotHome {} },
        MarmotChunkArgs::New => rsx! { nostrblue_marmot_ui::routes::MarmotNew {} },
        MarmotChunkArgs::Group { group_id } => {
            rsx! { nostrblue_marmot_ui::routes::MarmotChat { group_id } }
        }
        MarmotChunkArgs::GroupInfo { group_id } => {
            rsx! { nostrblue_marmot_ui::routes::MarmotInfo { group_id } }
        }
        MarmotChunkArgs::Devices => rsx! { nostrblue_marmot_ui::routes::MarmotDevices {} },
        MarmotChunkArgs::EmbeddedChat { group_id } => {
            rsx! { nostrblue_marmot_ui::routes::MarmotChatEmbedded { group_id } }
        }
        MarmotChunkArgs::ActiveCallOverlay => {
            rsx! { crate::components::ActiveCallOverlay {} }
        }
        MarmotChunkArgs::LiveWatcher { marmot_vault_ready } => {
            rsx! { MarmotLiveWatcher { marmot_vault_ready } }
        }
    }
}

crate::define_vertical_loader!(
    pub static MARMOT_LOADER: MarmotChunkArgs,
    module = "marmot",
    entry = render_marmot_chunk
);

#[component]
pub fn DMs() -> Element {
    rsx! {
        crate::components::PrivacyLockGate {
            scope: crate::stores::privacy_lock::LockScope::Messages,
            label: Some("Messages".to_string()),
            LazyVerticalBoundary {
                loader: MARMOT_LOADER,
                args: MarmotChunkArgs::DMs,
                label: "Messages".to_string(),
            }
        }
    }
}

#[component]
pub fn MarmotHome() -> Element {
    rsx! {
        crate::components::PrivacyLockGate {
            scope: crate::stores::privacy_lock::LockScope::Messages,
            label: Some("Messages".to_string()),
            LazyVerticalBoundary {
                loader: MARMOT_LOADER,
                args: MarmotChunkArgs::Home,
                label: "Marmot".to_string(),
            }
        }
    }
}

#[component]
pub fn MarmotNew() -> Element {
    rsx! {
        crate::components::PrivacyLockGate {
            scope: crate::stores::privacy_lock::LockScope::Messages,
            label: Some("Messages".to_string()),
            LazyVerticalBoundary {
                loader: MARMOT_LOADER,
                args: MarmotChunkArgs::New,
                label: "New Encrypted Chat".to_string(),
            }
        }
    }
}

#[component]
pub fn MarmotGroup(group_id: String) -> Element {
    rsx! {
        crate::components::PrivacyLockGate {
            scope: crate::stores::privacy_lock::LockScope::Messages,
            label: Some("Messages".to_string()),
            LazyVerticalBoundary {
                loader: MARMOT_LOADER,
                args: MarmotChunkArgs::Group { group_id },
                label: "Encrypted Chat".to_string(),
            }
        }
    }
}

#[component]
pub fn MarmotGroupInfo(group_id: String) -> Element {
    rsx! {
        crate::components::PrivacyLockGate {
            scope: crate::stores::privacy_lock::LockScope::Messages,
            label: Some("Messages".to_string()),
            LazyVerticalBoundary {
                loader: MARMOT_LOADER,
                args: MarmotChunkArgs::GroupInfo { group_id },
                label: "Group Info".to_string(),
            }
        }
    }
}

#[component]
pub fn MarmotDevices() -> Element {
    rsx! {
        crate::components::PrivacyLockGate {
            scope: crate::stores::privacy_lock::LockScope::Messages,
            label: Some("Messages".to_string()),
            LazyVerticalBoundary {
                loader: MARMOT_LOADER,
                args: MarmotChunkArgs::Devices,
                label: "Marmot Devices".to_string(),
            }
        }
    }
}

#[component]
pub fn MarmotChatEmbedded(group_id: String) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: MARMOT_LOADER,
            args: MarmotChunkArgs::EmbeddedChat { group_id },
            label: "Encrypted Chat".to_string(),
            compact: true,
        }
    }
}

#[component]
pub fn ActiveCallOverlayLazy() -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: MARMOT_LOADER,
            args: MarmotChunkArgs::ActiveCallOverlay,
            label: "Active Call".to_string(),
            compact: true,
        }
    }
}

/// Zero-DOM silent lazy loader for [`MarmotLiveWatcher`] inside the deferred
/// `marmot` split chunk. Never renders a loading indicator and only fetches the
/// Marmot split chunk when the signed-in user has explicitly opted into Marmot.
#[component]
pub fn MarmotLiveWatcherLazy(marmot_vault_ready: bool) -> Element {
    #[cfg(not(all(target_arch = "wasm32", feature = "wasm_split")))]
    {
        MARMOT_LOADER
            .try_call(MarmotChunkArgs::LiveWatcher { marmot_vault_ready })
            .unwrap_or_else(|| rsx! {})
    }
    #[cfg(all(target_arch = "wasm32", feature = "wasm_split"))]
    {
        let mut loaded = use_signal(|| MARMOT_LOADER.is_loaded());
        let stale = crate::hooks::use_stale_guard();
        use_effect(move || {
            if *loaded.peek() {
                return;
            }
            let stamp = stale.bump();
            spawn(async move {
                if MARMOT_LOADER.load().await && !stale.is_stale(stamp) {
                    loaded.set(true);
                }
            });
        });
        if *loaded.read() {
            MARMOT_LOADER
                .try_call(MarmotChunkArgs::LiveWatcher { marmot_vault_ready })
                .unwrap_or_else(|| rsx! {})
        } else {
            rsx! {}
        }
    }
}

use nostrblue_core::lifecycle;

/// Run a non-idempotent Marmot MLS / Blossom mutation on Dioxus's root scope so
/// component unmount or route navigation never cancels an in-flight MLS commit,
/// Welcome delivery, or Blossom upload mid-flight (Dioxus 0.7 component `spawn`
/// drops futures on scope teardown).
fn run_unmount_safe<T, F>(
    name: &'static str,
    fut: F,
) -> lifecycle::LocalBoxFuture<'static, Result<T, String>>
where
    T: 'static,
    F: std::future::Future<Output = Result<T, String>> + 'static,
{
    let (tx, rx) = futures::channel::oneshot::channel();
    crate::platform::spawn::spawn_forever_catch_unwind(name, async move {
        let res = fut.await;
        let _ = tx.send(res);
    });
    Box::pin(async move {
        rx.await
            .unwrap_or_else(|_| Err("Marmot task terminated unexpectedly".to_string()))
    })
}

struct RootMarmotUiPort;

impl lifecycle::MarmotUiPort for RootMarmotUiPort {
    fn enable_marmot_and_setup(&self) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_enable_and_setup", async move {
            crate::stores::social::marmot_store::enable_marmot_and_setup().await
        })
    }

    fn finish_marmot_setup(&self) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_finish_setup", async move {
            crate::stores::social::marmot_store::finish_marmot_setup().await
        })
    }

    fn ensure_initialized(&self) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        Box::pin(async { crate::stores::social::marmot_store::ensure_initialized_async().await })
    }

    fn publish_own_key_package(&self) -> lifecycle::LocalBoxFuture<'static, Result<String, String>> {
        run_unmount_safe("marmot_ui_publish_kp", async {
            crate::stores::social::marmot_store::ensure_key_package_published().await
        })
    }

    fn rotate_key_package(&self) -> lifecycle::LocalBoxFuture<'static, Result<String, String>> {
        run_unmount_safe("marmot_ui_rotate_kp", async {
            crate::stores::social::marmot_store::rotate_key_package().await
        })
    }

    fn sync_welcomes_and_messages(
        &self,
    ) -> lifecycle::LocalBoxFuture<'static, Result<usize, String>> {
        Box::pin(async { crate::stores::social::marmot_store::sync_welcomes_and_messages().await })
    }

    fn fetch_peer_kp_status(
        &self,
        pubkey_hex: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<lifecycle::MarmotPeerKpStatus, String>> {
        Box::pin(async move {
            crate::stores::social::marmot_store::fetch_peer_kp_status(&pubkey_hex).await
        })
    }

    fn create_group(
        &self,
        name: String,
        description: String,
        member_pubkeys: Vec<String>,
        relays: Vec<String>,
        disappearing_secs: Option<u64>,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotGroupSummary, String>,
    > {
        run_unmount_safe("marmot_ui_create_group", async move {
            crate::stores::social::marmot_store::create_group_with_options(
                name,
                description,
                relays,
                Vec::new(),
                member_pubkeys,
                None,
                disappearing_secs,
            )
            .await
        })
    }

    fn accept_welcome(
        &self,
        wrap_event_id: String,
        allow_untrusted_hosts: bool,
    ) -> lifecycle::LocalBoxFuture<'static, Result<lifecycle::MarmotAcceptWelcomeOutcome, String>>
    {
        run_unmount_safe("marmot_ui_accept_welcome", async move {
            crate::stores::social::marmot_store::accept_welcome_with_consent(
                &wrap_event_id,
                allow_untrusted_hosts,
            )
            .await
        })
    }

    fn dismiss_welcome(
        &self,
        wrap_event_id: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        Box::pin(async move {
            crate::stores::social::marmot_store::dismiss_welcome(&wrap_event_id);
            Ok(())
        })
    }

    fn accept_pending_group_invitation(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotGroupSummary, String>,
    > {
        run_unmount_safe("marmot_ui_accept_pending_group", async move {
            crate::stores::social::marmot_store::accept_pending_group_invitation(&group_id).await
        })
    }

    fn decline_pending_group_invitation(
        &self,
        group_id: String,
        confirm_admin_step_down: bool,
    ) -> lifecycle::LocalBoxFuture<'static, Result<lifecycle::MarmotDeclineInviteOutcome, String>>
    {
        run_unmount_safe("marmot_ui_decline_pending_group", async move {
            crate::stores::social::marmot_store::decline_pending_group_invitation_with_options(
                &group_id,
                confirm_admin_step_down,
            )
            .await
        })
    }

    fn decline_pending_group_invitation_local(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_decline_pending_group_local", async move {
            crate::stores::social::marmot_store::decline_pending_group_invitation_local(&group_id)
                .await
        })
    }

    fn add_members(
        &self,
        group_id: String,
        member_pubkeys: Vec<String>,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotGroupSummary, String>,
    > {
        run_unmount_safe("marmot_ui_add_members", async move {
            for pk in member_pubkeys {
                let trimmed = pk.trim();
                if !trimmed.is_empty() {
                    crate::stores::social::marmot_store::invite_member(&group_id, trimmed).await?;
                }
            }
            crate::stores::social::marmot_store::MARMOT_GROUPS
                .peek()
                .iter()
                .find(|g| g.mls_group_id_hex == group_id)
                .cloned()
                .ok_or_else(|| "MLS group summary unavailable after adding members".to_string())
        })
    }

    fn remove_member(
        &self,
        group_id: String,
        member_pubkey: String,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotGroupSummary, String>,
    > {
        run_unmount_safe("marmot_ui_remove_member", async move {
            crate::stores::social::marmot_store::remove_member(&group_id, &member_pubkey).await
        })
    }

    fn update_group_metadata(
        &self,
        group_id: String,
        name: Option<String>,
        description: Option<String>,
        relays: Option<Vec<String>>,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotGroupSummary, String>,
    > {
        run_unmount_safe("marmot_ui_update_metadata", async move {
            crate::stores::social::marmot_store::update_group_metadata(
                &group_id,
                name,
                description,
                relays,
                None,
                false,
            )
            .await
        })
    }

    fn update_group_blossom_endpoints(
        &self,
        group_id: String,
        endpoints: Vec<String>,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotGroupSummary, String>,
    > {
        run_unmount_safe("marmot_ui_update_blossom", async move {
            crate::stores::social::marmot_store::update_group_blossom_endpoints(
                &group_id, endpoints,
            )
            .await
        })
    }

    fn set_admin_pubkeys(
        &self,
        group_id: String,
        admin_pubkeys: Vec<String>,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotGroupSummary, String>,
    > {
        run_unmount_safe("marmot_ui_set_admins", async move {
            crate::stores::social::marmot_store::update_group_metadata(
                &group_id,
                None,
                None,
                None,
                Some(admin_pubkeys),
                false,
            )
            .await
        })
    }

    fn set_disappearing_timer(
        &self,
        group_id: String,
        retention_secs: u64,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotGroupSummary, String>,
    > {
        run_unmount_safe("marmot_ui_set_timer", async move {
            crate::stores::social::marmot_store::update_group_settings(
                &group_id,
                None,
                None,
                None,
                None,
                Some(retention_secs),
                None,
                None,
                None,
                None,
                false,
            )
            .await
        })
    }

    fn rotate_group_keys(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotGroupSummary, String>,
    > {
        run_unmount_safe("marmot_ui_rotate_keys", async move {
            let _ = crate::stores::social::marmot_store::rotate_group_keys(&group_id).await?;
            crate::stores::social::marmot_store::MARMOT_GROUPS
                .peek()
                .iter()
                .find(|g| g.mls_group_id_hex == group_id)
                .cloned()
                .ok_or_else(|| "MLS group summary unavailable after key rotation".to_string())
        })
    }

    fn upgrade_group_capabilities(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotGroupSummary, String>,
    > {
        run_unmount_safe("marmot_ui_upgrade_caps", async move {
            crate::stores::social::marmot_store::upgrade_group_capabilities(&group_id).await
        })
    }

    fn get_reinit_readiness(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotReinitReadiness, String>,
    > {
        Box::pin(async move {
            crate::stores::social::marmot_store::get_reinit_readiness(&group_id).await
        })
    }

    fn request_reinit_key_packages(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_req_reinit_kps", async move {
            crate::stores::social::marmot_store::request_reinit_key_packages(&group_id).await
        })
    }

    fn upgrade_group_to_post_quantum(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<String, String>> {
        run_unmount_safe("marmot_ui_upgrade_pq", async move {
            crate::stores::social::marmot_store::upgrade_group_to_post_quantum(&group_id).await
        })
    }

    fn sync_own_devices_into_chat(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotGroupSummary, String>,
    > {
        run_unmount_safe("marmot_ui_sync_devices", async move {
            crate::stores::social::marmot_store::sync_own_devices_into_chat(&group_id).await
        })
    }

    fn retry_group_hydration(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_retry_hydration", async move {
            crate::stores::social::marmot_store::retry_group_hydration(&group_id).await
        })
    }

    fn retry_group_rejoin(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<lifecycle::MarmotGroupRejoinStatus, String>> {
        run_unmount_safe("marmot_ui_retry_rejoin", async move {
            crate::stores::social::marmot_store::retry_group_rejoin(&group_id).await
        })
    }

    fn dismiss_group_alert(&self, group_id: &str, index: usize) {
        crate::stores::social::marmot_store::dismiss_group_alert(group_id, index);
    }

    fn dismiss_history_notice(&self, group_id: &str) {
        crate::stores::social::marmot_store::dismiss_history_notice(group_id);
    }

    fn retry_pending_send(
        &self,
        group_id: String,
        send_id: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_retry_send", async move {
            crate::stores::social::marmot_store::retry_pending_send(&group_id, &send_id).await
        })
    }

    fn discard_pending_send(&self, group_id: &str, send_id: &str) {
        crate::stores::social::marmot_store::discard_pending_send(group_id, send_id);
    }

    fn leave_group(&self, group_id: String) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_leave_group", async move {
            crate::stores::social::marmot_store::leave_group(&group_id).await
        })
    }

    fn disband_group(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_disband_group", async move {
            crate::stores::social::marmot_store::update_group_metadata(
                &group_id, None, None, None, None, true,
            )
            .await
            .map(|_| ())
        })
    }

    fn delete_solo_group(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_delete_solo", async move {
            crate::stores::social::marmot_store::reset_group_local_state(&group_id).await
        })
    }

    fn send_group_message(
        &self,
        group_id: String,
        content: String,
        reply_to: Option<String>,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::DecryptedMarmotMessage, String>,
    > {
        run_unmount_safe("marmot_ui_send_msg", async move {
            let trimmed = content.trim();
            if trimmed.is_empty() {
                return Err("Message cannot be empty".to_string());
            }
            if let Some(tid) = reply_to.filter(|s| !s.trim().is_empty()) {
                let tags = nostrblue_protocol::marmot_types::build_marmot_reply_tags(&tid);
                crate::stores::social::marmot_store::send_app_event(
                    &group_id,
                    nostrblue_protocol::marmot_types::KIND_INNER_CHAT_RUMOR,
                    trimmed,
                    tags,
                )
                .await
            } else {
                crate::stores::social::marmot_store::send_message(&group_id, trimmed).await
            }
        })
    }

    fn send_group_rumor(
        &self,
        group_id: String,
        kind: u16,
        content: String,
        tags: Vec<Vec<String>>,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::DecryptedMarmotMessage, String>,
    > {
        run_unmount_safe("marmot_ui_send_rumor", async move {
            crate::stores::social::marmot_store::send_app_event(&group_id, kind, &content, tags)
                .await
        })
    }

    fn send_group_reaction(
        &self,
        group_id: String,
        target_id: String,
        emoji: String,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::DecryptedMarmotMessage, String>,
    > {
        run_unmount_safe("marmot_ui_send_reaction", async move {
            crate::stores::social::marmot_store::send_app_event(
                &group_id,
                nostrblue_protocol::marmot_types::KIND_INNER_REACTION,
                &emoji,
                vec![vec!["e".to_string(), target_id]],
            )
            .await
        })
    }

    fn send_group_custom_reaction(
        &self,
        group_id: String,
        target_id: String,
        shortcode: String,
        emoji_url: String,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::DecryptedMarmotMessage, String>,
    > {
        run_unmount_safe("marmot_ui_send_custom_reaction", async move {
            crate::stores::social::marmot_store::send_group_custom_reaction(
                &group_id,
                &target_id,
                &shortcode,
                &emoji_url,
            )
            .await
        })
    }

    fn send_group_message_edit(
        &self,
        group_id: String,
        target_id: String,
        new_content: String,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::DecryptedMarmotMessage, String>,
    > {
        run_unmount_safe("marmot_ui_send_edit", async move {
            crate::stores::social::marmot_store::send_app_event(
                &group_id,
                nostrblue_protocol::marmot_types::KIND_INNER_EDIT,
                &new_content,
                vec![vec!["e".to_string(), target_id]],
            )
            .await
        })
    }

    fn send_group_message_delete(
        &self,
        group_id: String,
        target_id: String,
        reason: Option<String>,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::DecryptedMarmotMessage, String>,
    > {
        run_unmount_safe("marmot_ui_send_delete", async move {
            crate::stores::social::marmot_store::send_app_event(
                &group_id,
                nostrblue_protocol::marmot_types::KIND_INNER_DELETE,
                reason.as_deref().unwrap_or(""),
                vec![vec!["e".to_string(), target_id]],
            )
            .await
        })
    }

    fn delete_group_message_local(
        &self,
        group_id: String,
        target_id: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_delete_local", async move {
            crate::stores::social::marmot_store::delete_group_message_local(&group_id, &target_id)
                .await
        })
    }

    fn load_older_group_messages(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<usize, String>> {
        run_unmount_safe("marmot_ui_load_older", async move {
            crate::stores::social::marmot_store::load_older_group_messages(&group_id).await
        })
    }

    fn send_group_media(
        &self,
        group_id: String,
        bytes: Vec<u8>,
        mime_type: String,
        filename: String,
        caption: String,
        reply_to: Option<String>,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::DecryptedMarmotMessage, String>,
    > {
        run_unmount_safe("marmot_ui_send_media", async move {
            crate::stores::social::marmot_store::send_group_media(
                &group_id, bytes, filename, mime_type, caption, reply_to,
            )
            .await
        })
    }

    fn send_group_media_batch(
        &self,
        group_id: String,
        items: Vec<(Vec<u8>, String, String)>,
        caption: String,
        reply_to: Option<String>,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::DecryptedMarmotMessage, String>,
    > {
        run_unmount_safe("marmot_ui_send_media_batch", async move {
            crate::stores::social::marmot_store::send_group_media_batch(
                &group_id, items, caption, reply_to,
            )
            .await
        })
    }

    fn fetch_and_decrypt_group_media(
        &self,
        group_id: String,
        attachment: nostrblue_protocol::marmot_media::MarmotMediaAttachment,
    ) -> lifecycle::LocalBoxFuture<'static, Result<Vec<u8>, String>> {
        Box::pin(async move {
            crate::stores::social::marmot_store::fetch_and_decrypt_group_media_bytes(
                &group_id,
                &attachment,
            )
            .await
        })
    }

    fn upload_and_set_group_avatar(
        &self,
        group_id: String,
        bytes: Vec<u8>,
        mime_type: String,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotGroupSummary, String>,
    > {
        run_unmount_safe("marmot_ui_set_avatar", async move {
            crate::stores::social::marmot_store::upload_and_set_group_avatar(
                &group_id, bytes, mime_type,
            )
            .await
        })
    }

    fn clear_group_avatar(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotGroupSummary, String>,
    > {
        run_unmount_safe("marmot_ui_clear_avatar", async move {
            crate::stores::social::marmot_store::clear_group_avatar(&group_id).await
        })
    }

    fn fetch_and_decrypt_group_avatar(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<Option<lifecycle::DecryptedGroupAvatar>, String>> {
        Box::pin(async move {
            crate::stores::social::marmot_store::fetch_and_decrypt_group_avatar_bytes(&group_id)
                .await
        })
    }

    fn get_group_diagnostics(
        &self,
        group_id: String,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotDiagnosticsSnapshot, String>,
    > {
        Box::pin(async move {
            crate::stores::social::marmot_store::get_group_diagnostics(&group_id).await
        })
    }

    fn check_own_key_package_health(
        &self,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotOwnedKeyPackageHealth, String>,
    > {
        Box::pin(async {
            crate::stores::social::marmot_store::check_own_key_package_health().await
        })
    }

    fn list_linked_devices(
        &self,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<Vec<nostrblue_protocol::marmot_types::MarmotLinkedDeviceInfo>, String>,
    > {
        Box::pin(async {
            crate::stores::social::marmot_store::list_linked_devices().await
        })
    }

    fn update_linked_device_entry(
        &self,
        device_group_id: String,
        slot_id: String,
        label: String,
        add_to_all_chats: bool,
        bring_history: bool,
        keep_while_inactive: bool,
    ) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_update_device", async move {
            crate::stores::social::marmot_store::update_linked_device_entry(
                &device_group_id,
                &slot_id,
                label,
                add_to_all_chats,
                bring_history,
                keep_while_inactive,
            )
            .await
        })
    }

    fn unlink_device(
        &self,
        device_group_id: String,
        slot_id: String,
    ) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_unlink_device", async move {
            crate::stores::social::marmot_store::unlink_device(&device_group_id, &slot_id).await
        })
    }

    fn list_peer_pq_key_alerts(
        &self,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<Vec<nostrblue_protocol::marmot_types::MarmotPeerPqKeyAlert>, String>,
    > {
        Box::pin(async {
            crate::stores::social::marmot_store::list_peer_pq_key_alerts().await
        })
    }

    fn confirm_peer_pq_key(
        &self,
        account_id_hex: String,
        observed_pq_key_hash_hex: Option<String>,
    ) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_confirm_pq_key", async move {
            crate::stores::social::marmot_store::confirm_peer_pq_key(
                &account_id_hex,
                observed_pq_key_hash_hex,
            )
            .await
        })
    }

    fn dismiss_peer_pq_key_alert(
        &self,
        account_id_hex: String,
        observed_pq_key_hash_hex: Option<String>,
    ) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_dismiss_pq_alert", async move {
            crate::stores::social::marmot_store::dismiss_peer_pq_key_alert(
                &account_id_hex,
                observed_pq_key_hash_hex,
            )
            .await
        })
    }

    fn group_relay_health(
        &self,
        relays: &[String],
    ) -> Vec<nostrblue_protocol::marmot_types::MarmotRelayHealthStatus> {
        let health = crate::stores::relay::health::RELAY_HEALTH.read();
        relays
            .iter()
            .map(|raw_url| {
                let normalized = raw_url.trim().trim_end_matches('/');
                let entry = health
                    .relays
                    .get(raw_url)
                    .or_else(|| health.relays.get(normalized))
                    .or_else(|| health.relays.get(&format!("{normalized}/")))
                    .or_else(|| {
                        let canonical = crate::stores::nostr_client::resolve_effective_relay_urls(
                            std::slice::from_ref(raw_url),
                        );
                        canonical.first().and_then(|c| {
                            let c_str = c.as_str();
                            let c_trim = c_str.trim_end_matches('/');
                            health
                                .relays
                                .get(c_str)
                                .or_else(|| health.relays.get(c_trim))
                                .or_else(|| health.relays.get(&format!("{c_trim}/")))
                        })
                    });
                match entry {
                    Some(e) => nostrblue_protocol::marmot_types::MarmotRelayHealthStatus {
                        url: raw_url.clone(),
                        connected: e.connected,
                        consecutive_failures: e.consecutive_failures,
                        quarantine_count: e.quarantine_count,
                    },
                    None => nostrblue_protocol::marmot_types::MarmotRelayHealthStatus {
                        url: raw_url.clone(),
                        connected: false,
                        consecutive_failures: 0,
                        quarantine_count: 0,
                    },
                }
            })
            .collect()
    }

    fn pairing_start_new_device(
        &self,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<Option<nostrblue_protocol::marmot_types::MarmotPairingStatus>, String>,
    > {
        run_unmount_safe("marmot_ui_pairing_start", async {
            crate::stores::social::marmot_store::pairing_start_new_device_flow().await
        })
    }

    fn pairing_answer_existing_device(
        &self,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<Option<nostrblue_protocol::marmot_types::MarmotPairingStatus>, String>,
    > {
        run_unmount_safe("marmot_ui_pairing_answer", async {
            crate::stores::social::marmot_store::pairing_answer_existing_device_flow().await
        })
    }

    fn pairing_confirm_sas(
        &self,
        device_group_id_hex: Option<String>,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<Option<nostrblue_protocol::marmot_types::MarmotPairingStatus>, String>,
    > {
        run_unmount_safe("marmot_ui_pairing_confirm", async move {
            crate::stores::social::marmot_store::pairing_confirm_sas_flow(device_group_id_hex).await
        })
    }

    fn pairing_confirm_sas_with_options(
        &self,
        device_group_id_hex: Option<String>,
        options: lifecycle::MarmotPairingApprovalOptions,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<Option<nostrblue_protocol::marmot_types::MarmotPairingStatus>, String>,
    > {
        run_unmount_safe("marmot_ui_pairing_confirm_opts", async move {
            crate::stores::social::marmot_store::pairing_confirm_sas_with_options_flow(
                device_group_id_hex,
                options,
            )
            .await
        })
    }

    fn pairing_report_sas_mismatch(
        &self,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<Option<nostrblue_protocol::marmot_types::MarmotPairingStatus>, String>,
    > {
        run_unmount_safe("marmot_ui_pairing_mismatch", async move {
            crate::stores::social::marmot_store::pairing_report_sas_mismatch_flow().await
        })
    }

    fn pairing_cancel(&self) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_pairing_cancel", async {
            let (_, outbound_kind, outbound_content) =
                crate::stores::social::marmot_store::pairing_cancel().await?;
            if let (Some(kind), Some(content)) = (outbound_kind, outbound_content) {
                let _ = crate::stores::social::marmot_store::publish_pairing_message_to_self(
                    kind, content,
                )
                .await;
            }
            Ok(())
        })
    }

    fn check_sign_in_alerts(
        &self,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotSignInAlertsSnapshot, String>,
    > {
        run_unmount_safe("marmot_ui_check_sign_ins", async {
            crate::stores::social::marmot_store::check_sign_in_alerts().await
        })
    }

    fn respond_to_unrecognized_sign_in(
        &self,
        slot_id_hex: String,
        action: String,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotSignInAlertsSnapshot, String>,
    > {
        run_unmount_safe("marmot_ui_respond_sign_in", async move {
            crate::stores::social::marmot_store::respond_to_unrecognized_sign_in(
                &slot_id_hex,
                &action,
            )
            .await
        })
    }

    fn dismiss_compromise_warning(&self) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_dismiss_compromise", async {
            crate::stores::social::marmot_store::dismiss_compromise_warning().await
        })
    }

    fn get_device_security_summary(
        &self,
    ) -> lifecycle::LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotDeviceSecuritySummary, String>,
    > {
        run_unmount_safe("marmot_ui_device_security", async {
            crate::stores::social::marmot_store::get_device_security_summary().await
        })
    }

    fn reset_device_group_for_repair(
        &self,
    ) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        run_unmount_safe("marmot_ui_reset_dg", async {
            crate::stores::social::marmot_store::reset_device_group_for_repair().await
        })
    }

    fn mark_group_read(&self, group_id: &str) {
        crate::stores::dms::mark_mls_group_read(group_id);
    }

    fn mark_all_groups_read(&self) {
        let gids: Vec<String> = crate::stores::social::marmot_store::MARMOT_GROUPS
            .peek()
            .iter()
            .filter(|g| !g.is_device_group && !g.pending_confirmation)
            .map(|g| g.mls_group_id_hex.clone())
            .collect();
        for gid in gids {
            crate::stores::dms::mark_mls_group_read(&gid);
        }
    }

    fn group_unread_count(&self, group_id: &str) -> u32 {
        crate::stores::dms::mls_group_unread_count(group_id) as u32
    }

    fn group_last_read_ts(&self, group_id: &str) -> u64 {
        use crate::stores::entity_store::EntityStoreExt;
        let rk = crate::stores::dms::mls_read_key(group_id);
        crate::stores::dms::DM_LAST_READ
            .resolve()
            .peek_entry(&rk)
            .unwrap_or(0)
    }

    fn room_notification_mode(
        &self,
        room_key: &str,
    ) -> nostrblue_protocol::messaging_types::ChatNotificationMode {
        crate::stores::dms::room_notification_mode(room_key)
    }

    fn set_room_notification_mode(
        &self,
        room_key: &str,
        mode: nostrblue_protocol::messaging_types::ChatNotificationMode,
    ) {
        crate::stores::dms::set_room_notification_mode(room_key, mode);
    }

    fn is_room_pinned(&self, room_key: &str) -> bool {
        crate::stores::dms::is_room_pinned(room_key)
    }

    fn toggle_pin_room(&self, room_key: &str) {
        crate::stores::dms::toggle_pin_room(room_key);
    }

    fn is_room_archived(&self, room_key: &str) -> bool {
        crate::stores::dms::is_room_archived(room_key)
    }

    fn toggle_archive_room(&self, room_key: &str) {
        crate::stores::dms::toggle_archive_room(room_key);
    }

    fn get_draft_peek(&self, room_key: &str) -> String {
        crate::stores::dms::get_dm_draft_peek(room_key)
    }

    fn set_draft(&self, room_key: &str, text: String) {
        crate::stores::dms::set_dm_draft(room_key, text);
    }

    fn default_disappearing_secs(&self) -> u64 {
        crate::stores::dms::marmot_default_disappearing_secs()
    }

    fn link_previews_enabled(&self) -> bool {
        crate::stores::dms::marmot_link_previews_enabled()
    }

    fn auto_decrypt_known_media(&self) -> bool {
        crate::stores::dms::auto_decrypt_known_media_enabled()
    }
}

/// Isolated live Marmot MLS `kind 445` watcher extracted out of [`AppWatchers`]
/// so `MARMOT_GROUPS` reactivity never triggers full-shell watcher re-renders.
/// Strictly gated on `HAS_SIGNER` + `USER_RELAYS_APPLIED` + `use_stale_guard()`.
#[component]
fn MarmotLiveWatcher(marmot_vault_ready: bool) -> Element {
    let client_init = *crate::stores::nostr_client::CLIENT_INITIALIZED.read();
    let has_signer = *crate::stores::nostr_client::HAS_SIGNER.read();
    let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
    let auth_state = crate::stores::auth_store::AUTH_STATE.read();
    let is_auth = auth_state.is_authenticated;
    let active_auth_pk = auth_state.pubkey.clone();
    drop(auth_state);
    let ready = client_init && has_signer && relays_applied && is_auth && marmot_vault_ready;

    // Run startup Marmot readiness check + initial Welcome/message catch-up
    // inside the deferred Marmot chunk so `AppWatchers` (`main.wasm`) never
    // pulls Marmot sync/maintenance engines into the initial Web bundle.
    let dm_metadata_key = crate::stores::relay::USER_RELAY_METADATA
        .read()
        .as_ref()
        .map(|m| m.dm_relays.join(","))
        .unwrap_or_default();
    let startup_guard = crate::hooks::use_stale_guard();
    use_effect(use_reactive(
        (
            &client_init,
            &is_auth,
            &has_signer,
            &relays_applied,
            &dm_metadata_key,
            &active_auth_pk,
        ),
        move |(c_init, auth, signer, relays_ok, _dm_meta, _pk)| {
            let stamp = startup_guard.bump();
            if !c_init || !auth || !signer || !relays_ok {
                return;
            }
            let session_gen = crate::stores::auth_store::session_generation();
            spawn(async move {
                let readiness =
                    crate::stores::social::marmot_store::check_marmot_startup_readiness(true)
                        .await;
                if startup_guard.is_stale(stamp)
                    || !crate::stores::auth_store::session_current(session_gen)
                    || !readiness.vault_initialized
                {
                    return;
                }
                if let Some(client) = crate::stores::nostr_client::get_client() {
                    let _ =
                        crate::stores::relay::specialty::ensure_dm_relays_connected(&client).await;
                }
                if startup_guard.is_stale(stamp)
                    || !crate::stores::auth_store::session_current(session_gen)
                {
                    return;
                }
                let _ = crate::stores::social::marmot_store::sync_welcomes_and_messages().await;
            });
        },
    ));

    let client_gen = crate::stores::nostr_client::client_generation();
    let mls_live_since = crate::hooks::use_pinned_since_with_lookback(
        (active_auth_pk, client_gen),
        24 * 60 * 60,
    );
    let per_relay_mls_routes = if ready {
        crate::stores::social::marmot_store::active_subscription_targets_by_relay()
    } else {
        Vec::new()
    };
    let raw_mls_relays: Vec<String> = per_relay_mls_routes
        .iter()
        .map(|(url, _)| url.clone())
        .collect();
    let mut bg_mls_relays: Signal<Vec<nostr::types::url::RelayUrl>> = use_signal(Vec::new);
    let mut retained_mls_relays: Signal<Vec<String>> = use_signal(Vec::new);
    let connect_guard = crate::hooks::use_stale_guard();
    let retention_guard = crate::hooks::use_stale_guard();
    let monitor_guard = crate::hooks::use_stale_guard();
    let in_background = *crate::stores::subscription_coordinator::APP_IN_BACKGROUND.read();
    let mut was_in_background: Signal<bool> = use_signal(|| false);

    // P1-8: Synchronously release retained Marmot group relays on unmount so
    // `coverage::cleanup_gossip_relays` never leaks refcounts.
    use_drop(move || {
        let held = retained_mls_relays.peek().clone();
        if !held.is_empty() {
            crate::stores::relay::room_relays::release_view_relays(&held);
        }
    });

    // P1-8: Retain active Marmot group relays via `room_relays::retain_view_relays`
    // (diffed on changes) so dormant-relay sweeps never evict live `kind 445` relays.
    use_effect(use_reactive((&ready, &raw_mls_relays), move |(is_ready, target_urls)| {
        let next_retained: Vec<String> = if is_ready {
            crate::stores::nostr_client::resolve_effective_relay_urls(&target_urls)
                .into_iter()
                .map(|u| u.to_string())
                .collect()
        } else {
            Vec::new()
        };
        let prev = retained_mls_relays.peek().clone();
        if prev != next_retained {
            let prev_set: std::collections::HashSet<&str> =
                prev.iter().map(String::as_str).collect();
            let next_set: std::collections::HashSet<&str> =
                next_retained.iter().map(String::as_str).collect();
            let added: Vec<String> = next_retained
                .iter()
                .filter(|u| !prev_set.contains(u.as_str()))
                .cloned()
                .collect();
            let removed: Vec<String> = prev
                .iter()
                .filter(|u| !next_set.contains(u.as_str()))
                .cloned()
                .collect();
            if !added.is_empty() {
                crate::stores::relay::room_relays::retain_view_relays(&added);
            }
            if !removed.is_empty() {
                crate::stores::relay::room_relays::release_view_relays(&removed);
            }
            retained_mls_relays.set(next_retained);
        }
    }));

    // Reactive reconnect catch-up: subscribe to `nostr_client::subscribe_monitor()`
    // so any Marmot group relay returning to `Connected` (or broadcast lag) triggers
    // a targeted debounced catch-up sync for affected groups.
    use_effect(use_reactive((&ready, &client_gen), move |(is_ready, _gen)| {
        let stamp = monitor_guard.bump();
        if !is_ready {
            return;
        }
        let Some(mut rx) = crate::stores::nostr_client::subscribe_monitor() else {
            return;
        };
        let session_gen = crate::stores::auth_store::session_generation();
        spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(nostr_sdk::monitor::MonitorNotification::StatusChanged {
                        relay_url,
                        status: nostr_sdk::relay::RelayStatus::Connected,
                    }) => {
                        if monitor_guard.is_stale(stamp)
                            || !crate::stores::auth_store::session_current(session_gen)
                        {
                            break;
                        }
                        let url_str = relay_url.to_string();
                        let tracked = retained_mls_relays.peek().iter().any(|r| {
                            r.trim_end_matches('/').eq_ignore_ascii_case(
                                url_str.trim_end_matches('/'),
                            )
                        });
                        if tracked {
                            crate::platform::timer::sleep_ms(1_500).await;
                            if !monitor_guard.is_stale(stamp)
                                && crate::stores::auth_store::session_current(session_gen)
                            {
                                let _ = crate::stores::social::marmot_store::sync_group_messages_for_relay(
                                    Some(url_str),
                                )
                                .await;
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        if monitor_guard.is_stale(stamp)
                            || !crate::stores::auth_store::session_current(session_gen)
                        {
                            break;
                        }
                        let _ = crate::stores::social::marmot_store::sync_group_messages_for_relay(
                            None,
                        )
                        .await;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }));

    // Event-driven & visibility-aware maintenance + tail-fanout loop:
    // wakes immediately on `wake_marmot_maintenance()` (or every 60s), pauses
    // non-urgent sweeps while `APP_IN_BACKGROUND` is true, and triggers
    // immediate foreground catch-up on resume.
    use_effect(use_reactive((&ready, &in_background), move |(is_ready, bg)| {
        let stamp = retention_guard.bump();
        let resumed_from_bg = *was_in_background.peek() && !bg;
        if *was_in_background.peek() != bg {
            was_in_background.set(bg);
        }
        if !is_ready || bg {
            return;
        }
        let session_gen = crate::stores::auth_store::session_generation();
        let wake = crate::stores::social::marmot_store::maintenance_wake_notify();
        spawn(async move {
            let mut immediate_pass = resumed_from_bg;
            loop {
                let forced = if immediate_pass {
                    immediate_pass = false;
                    true
                } else {
                    let sleep_fut = crate::platform::timer::sleep_ms(60_000);
                    let wake_fut = wake.notified();
                    tokio::select! {
                        _ = sleep_fut => false,
                        _ = wake_fut => true,
                    }
                };
                if retention_guard.is_stale(stamp)
                    || !crate::stores::auth_store::session_current(session_gen)
                    || *crate::stores::subscription_coordinator::APP_IN_BACKGROUND.peek()
                {
                    break;
                }
                let _ = crate::stores::social::marmot_store::sweep_expired_messages().await;
                let _ = crate::stores::dms::sweep_expired_messages();
                crate::stores::social::marmot_store::flush_pending_outbound_fanouts(session_gen)
                    .await;
                crate::stores::social::marmot_store::run_maintenance_pass_if_due(
                    session_gen,
                    forced,
                )
                .await;
            }
        });
    }));

    use_effect(use_reactive(
        (&ready, &raw_mls_relays),
        move |(is_ready, target_urls)| {
            if !is_ready || target_urls.is_empty() {
                if !bg_mls_relays.peek().is_empty() {
                    bg_mls_relays.set(Vec::new());
                }
                return;
            }
            let session_gen = crate::stores::auth_store::session_generation();
            let stamp = connect_guard.bump();
            spawn(async move {
                let Some(client) = crate::stores::nostr_client::get_client() else {
                    return;
                };
                for r in &target_urls {
                    let upgraded = crate::utils::relay::upgrade_to_secure_relay_url(r);
                    if crate::stores::relay::coverage::is_connectable_public_relay_url(&upgraded) {
                        crate::services::admission_policy::record_relay_purpose(
                            &upgraded,
                            crate::services::admission_policy::AuthRelayPurpose::MarmotGroup,
                        );
                    }
                }
                let mut next = crate::stores::relay::coverage::ensure_gossip_relays_connected(
                    &client,
                    &target_urls,
                )
                .await;
                if connect_guard.is_stale(stamp)
                    || !crate::stores::auth_store::session_current(session_gen)
                {
                    return;
                }
                next.sort();
                next.dedup();
                if *bg_mls_relays.peek() != next {
                    bg_mls_relays.set(next);
                }
            });
        },
    ));

    let connected_mls_set: std::collections::HashSet<nostr::types::url::RelayUrl> =
        bg_mls_relays.read().iter().cloned().collect();
    let bg_mls_targets: Vec<(String, Vec<nostr::filter::Filter>)> = if ready {
        // Canonicalize every group relay through `resolve_effective_relay_urls`
        // (honoring ws→wss upgrades, E2E override, `.onion` proxy gate, and
        // blocklist) before matching against `connected_mls_set`.
        let mut canonical_routes: std::collections::BTreeMap<
            nostr::types::url::RelayUrl,
            std::collections::BTreeSet<String>,
        > = std::collections::BTreeMap::new();
        for (relay_url, h_tags) in per_relay_mls_routes {
            if h_tags.is_empty() {
                continue;
            }
            for canonical in crate::stores::nostr_client::resolve_effective_relay_urls(&[relay_url])
            {
                if connected_mls_set.contains(&canonical) {
                    canonical_routes
                        .entry(canonical)
                        .or_default()
                        .extend(h_tags.iter().cloned());
                }
            }
        }
        canonical_routes
            .into_iter()
            .map(|(canonical_url, h_set)| {
                let h_tags: Vec<String> = h_set.into_iter().collect();
                let filters: Vec<nostr::filter::Filter> = h_tags
                    .chunks(crate::stores::social::marmot_store::GROUP_BATCH_ROUTES)
                    .map(|chunk| {
                        nostr::filter::Filter::new()
                            .kind(nostr::event::Kind::MlsGroupMessage)
                            .custom_tags(
                                nostr::filter::SingleLetterTag::LOWERCASE_H,
                                chunk.to_vec(),
                            )
                            .since(mls_live_since)
                    })
                    .collect();
                (canonical_url.to_string(), filters)
            })
            .collect()
    } else {
        Vec::new()
    };

    crate::hooks::use_relay_subscription_targets_holder(
        "marmot_groups",
        bg_mls_targets,
        None,
        move |event: &nostr::event::Event| {
            crate::stores::social::marmot_store::process_live_group_event(event.clone());
        },
    );

    rsx! {}
}
