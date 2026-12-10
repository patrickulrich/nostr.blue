pub async fn publish_admin_command(
    room_coordinate: &str,
    target_pubkey: &str,
    action: &str,
) -> Result<(), String> {
    crate::stores::auth_store::get_pubkey().ok_or("Not authenticated")?;
    let tags = crate::utils::nips::nip53::build_admin_command_tags(
        room_coordinate,
        target_pubkey,
        action,
    );
    // EGG-07: the verb lives in the `["action", …]` tag; `content` is empty.
    // (some parsers read the tag first and fall back to content, but
    // others may not — keep the wire shape canonical.)
    let builder =
        nostr::event::EventBuilder::new(nostr::event::Kind::Custom(4312), "").tags(tags);
    crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("nest-admin".to_string()),
    )
    .await?;
    Ok(())
}
