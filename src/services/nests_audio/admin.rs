use dioxus::prelude::ReadableExt;

pub async fn publish_admin_command(
    room_coordinate: &str,
    target_pubkey: &str,
    action: &str,
    room_relays: &[String],
) -> Result<(), String> {
    if !*crate::stores::nostr_client::HAS_SIGNER.peek() {
        return Err("Sign in required to send room moderation commands".to_string());
    }
    crate::stores::auth_store::get_pubkey().ok_or("Not authenticated")?;
    let tags = crate::utils::nips::nip53::build_admin_command_tags(
        room_coordinate,
        target_pubkey,
        action,
    );
    // EGG-07: the verb lives in the `["action", …]` tag; `content` is empty.
    let builder =
        nostr::event::EventBuilder::new(nostr::event::Kind::Custom(4312), "").tags(tags);
    crate::stores::publish_queue::enqueue_builder_to_relays_and_outbox(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("nest-admin".to_string()),
        room_relays,
    )
    .await?;
    Ok(())
}
