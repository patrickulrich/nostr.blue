use nostrblue_protocol::CompactSortExt;
use super::*;

async fn ensure_group_relay(relay_url: &str) -> std::result::Result<std::sync::Arc<Client>, String> {
    let client =
        crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    crate::services::admission_policy::record_relay_purpose(
        relay_url,
        crate::services::admission_policy::AuthRelayPurpose::Group,
    );
    let _ = client
        .add_relay(relay_url)
        .capabilities(nostr_sdk::relay::RelayCapabilities::GOSSIP)
        .await;
    let _ = client.connect_relay(relay_url).await;
    crate::stores::relay::connection::ensure_relays_ready(&client).await;
    Ok(client)
}

fn select_newest_relay_event<'a>(
    events: impl Iterator<Item = &'a NostrEvent>,
    relay_pk: Option<PublicKey>,
) -> Option<&'a NostrEvent> {
    events
        .filter(|e| relay_pk.is_none_or(|pk| e.pubkey == pk))
        .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
}

/// Select the newest verified relay-signed authority event (`kind:39001` admins
/// or `kind:39002` members). Strictly fails closed (`None`) when `relay_pk`
/// could not be verified via NIP-11 so arbitrary pubkeys can never forge
/// admin or member privileges.
pub(crate) fn select_verified_authority_event<'a>(
    events: impl Iterator<Item = &'a NostrEvent>,
    relay_pk: Option<PublicKey>,
) -> Option<&'a NostrEvent> {
    let expected = relay_pk?;
    events
        .filter(|e| e.pubkey == expected)
        .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
}

/// Authorize a NIP-29 privileged moderation/membership event (`9000`/`9001`/`9005`):
/// MUST be authored by the verified relay signing key (`self` / `pubkey`) OR a
/// known group admin. Always fails closed when neither is known!
pub fn is_authorized_moderation_event(
    event: &NostrEvent,
    relay_pk: Option<PublicKey>,
    admin_pks: &HashSet<String>,
) -> bool {
    let is_relay = relay_pk.is_some_and(|pk| event.pubkey == pk);
    let is_admin = admin_pks.contains(&event.pubkey.to_hex().to_ascii_lowercase());
    is_relay || is_admin
}

/// Parsed user NIP-51 `kind:10009` list (both `(relay_url, group_id)` entries
/// and saved `r` group-host relay servers).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UserGroupsList {
    pub groups: Vec<(String, String)>,
    pub relay_servers: Vec<String>,
}

pub async fn fetch_groups_from_relay(
    relay_url: &str,
) -> std::result::Result<Vec<Group>, String> {
    let client = ensure_group_relay(relay_url).await?;
    let url = RelayUrl::parse(relay_url).map_err(|e| format!("Invalid relay URL: {e}"))?;
    let relay_pk = crate::stores::relay::nip11_info::fetch_relay_signing_pubkey(relay_url).await;
    let filter = all_groups_filter(relay_pk);
    let events = crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Targeted(vec![(url, vec![filter])]),
        crate::stores::nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch groups: {e}"))?;
    let mut newest_by_id: HashMap<String, NostrEvent> = HashMap::new();
    for event in events {
        if let Some(expected_pk) = relay_pk
            && event.pubkey != expected_pk
        {
            continue;
        }
        if let Some(d_tag) = event.tags.identifier() {
            let replace = newest_by_id.get(&d_tag).is_none_or(|cur| {
                event.created_at > cur.created_at
                    || (event.created_at == cur.created_at && event.id < cur.id)
            });
            if replace {
                newest_by_id.insert(d_tag, event);
            }
        }
    }
    let verified = relay_pk.is_some();
    let mut groups: Vec<Group> = newest_by_id
        .values()
        .filter_map(|e| {
            let mut g = parse_group_metadata(e, relay_url)?;
            g.relay_verified = verified;
            Some(g)
        })
        .collect();
    groups.sort_compact_by_key(|g| std::cmp::Reverse(g.created_at));
    cache_groups(&groups);
    log::info!("Fetched {} groups from {}", groups.len(), relay_url);
    Ok(groups)
}

pub async fn fetch_group_full(
    relay_url: &str,
    group_id: &str,
) -> std::result::Result<Group, String> {
    fetch_group_full_opts(relay_url, group_id, false, None).await
}

pub async fn fetch_group_full_fresh(
    relay_url: &str,
    group_id: &str,
) -> std::result::Result<Group, String> {
    fetch_group_full_opts(relay_url, group_id, true, None).await
}

async fn fetch_group_full_opts(
    relay_url: &str,
    group_id: &str,
    force_refresh: bool,
    session_gen: Option<u64>,
) -> std::result::Result<Group, String> {
    let session_ok = || {
        session_gen.is_none_or(crate::stores::auth_store::session_current)
    };
    if !session_ok() {
        return Err("Account session changed".to_string());
    }
    if !force_refresh && let Some(cached) = get_cached_group(relay_url, group_id) {
        return Ok(cached);
    }
    let client = ensure_group_relay(relay_url).await?;
    if !session_ok() {
        return Err("Account session changed".to_string());
    }
    let url = RelayUrl::parse(relay_url).map_err(|e| format!("Invalid relay URL: {e}"))?;
    let relay_pk = crate::stores::relay::nip11_info::fetch_relay_signing_pubkey(relay_url).await;
    if !session_ok() {
        return Err("Account session changed".to_string());
    }
    let filter = group_metadata_filter(group_id, relay_pk);
    let events = crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Targeted(vec![(url, vec![filter])]),
        crate::stores::nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch group metadata: {e}"))?;
    if !session_ok() {
        return Err("Account session changed".to_string());
    }

    let newest_meta = select_newest_relay_event(
        events.iter().filter(|e| e.kind.as_u16() == KIND_GROUP_METADATA),
        relay_pk,
    );
    let effective_pk = relay_pk.or_else(|| newest_meta.map(|m| m.pubkey));
    // Fail closed on authority lists (`39001` admins / `39002` members): only
    // accept events signed by the verified NIP-11 relay pubkey.
    let newest_admins = select_verified_authority_event(
        events.iter().filter(|e| e.kind.as_u16() == KIND_GROUP_ADMINS),
        relay_pk,
    );
    let newest_members = select_verified_authority_event(
        events.iter().filter(|e| e.kind.as_u16() == KIND_GROUP_MEMBERS),
        relay_pk,
    );
    let newest_roles = select_newest_relay_event(
        events.iter().filter(|e| e.kind.as_u16() == KIND_GROUP_ROLES),
        effective_pk,
    );
    let newest_livekit = select_newest_relay_event(
        events.iter().filter(|e| e.kind.as_u16() == KIND_GROUP_LIVEKIT),
        effective_pk,
    );
    let newest_pinned = select_newest_relay_event(
        events.iter().filter(|e| e.kind.as_u16() == KIND_GROUP_PINNED),
        effective_pk,
    );

    let mut parsed_admins = Vec::new();
    if let Some(admins_ev) = newest_admins {
        parsed_admins = parse_group_admins(admins_ev);
        cache_admins(relay_url, group_id, parsed_admins.clone());
    } else if relay_pk.is_none() {
        cache_admins(relay_url, group_id, Vec::new());
    }
    if let Some(members_ev) = newest_members {
        let members: HashSet<String> = parse_group_members(members_ev).into_iter().collect();
        cache_members(relay_url, group_id, members);
    } else if relay_pk.is_none() {
        cache_members(relay_url, group_id, HashSet::new());
    }
    if let Some(roles_ev) = newest_roles {
        cache_roles(relay_url, group_id, parse_group_roles(roles_ev));
    }
    if let Some(lk_ev) = newest_livekit {
        cache_live_presence(relay_url, group_id, parse_group_live_presence(lk_ev));
    }
    if let Some(pin_ev) = newest_pinned {
        cache_pinned(relay_url, group_id, parse_group_pins(pin_ev));
    }

    let mut group = newest_meta
        .and_then(|e| parse_group_metadata(e, relay_url))
        .ok_or_else(|| "Group metadata not found".to_string())?;
    group.relay_verified = relay_pk.is_some();
    if newest_livekit.is_some() {
        group.has_livekit = true;
    }

    if !parsed_admins.is_empty() {
        let admin_pks: Vec<String> = parsed_admins.iter().map(|a| a.pubkey.clone()).collect();
        record_group_admins(
            relay_url,
            group_id,
            group.name.as_deref(),
            &admin_pks,
            group.created_at,
        );
    }

    cache_group(&group);
    Ok(group)
}

/// Fetch chronological ascending messages (`kind:9`/`10` + inline `kind:1068` polls).
pub async fn fetch_group_messages(
    relay_url: &str,
    group_id: &str,
    limit: usize,
    until: Option<u64>,
) -> std::result::Result<Vec<GroupMessage>, String> {
    let client = ensure_group_relay(relay_url).await?;
    let url = RelayUrl::parse(relay_url).map_err(|e| format!("Invalid relay URL: {e}"))?;
    let filter = group_messages_filter(group_id, limit, until);
    let events = crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Targeted(vec![(url, vec![filter])]),
        crate::stores::nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch messages: {e}"))?;
    let mut messages: Vec<GroupMessage> = events
        .into_iter()
        .filter_map(|e| parse_group_message(&e))
        .collect();
    // Chronological ascending (oldest at top, newest at bottom)
    messages.sort_compact_by_key(|m| (m.created_at, m.id.clone()));
    cache_messages(&messages);
    for msg in &messages {
        track_previous_event(relay_url, group_id, &msg.id, &msg.author);
    }
    log::info!(
        "Fetched {} messages for group {}",
        messages.len(),
        group_id
    );
    Ok(messages)
}

pub async fn fetch_group_members(
    relay_url: &str,
    group_id: &str,
) -> std::result::Result<HashSet<String>, String> {
    let client = ensure_group_relay(relay_url).await?;
    let url = RelayUrl::parse(relay_url).map_err(|e| format!("Invalid relay URL: {e}"))?;
    let Some(relay_pk) = crate::stores::relay::nip11_info::fetch_relay_signing_pubkey(relay_url).await else {
        log::warn!(
            "Refusing to trust unverified kind:39002 members list for {relay_url}'{group_id}: NIP-11 relay pubkey unavailable"
        );
        cache_members(relay_url, group_id, HashSet::new());
        return Ok(HashSet::new());
    };
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_GROUP_MEMBERS))
        .identifier(group_id)
        .author(relay_pk)
        .limit(5);
    let events = crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Targeted(vec![(url, vec![filter])]),
        crate::stores::nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch members: {e}"))?;
    let members: HashSet<String> = select_verified_authority_event(events.iter(), Some(relay_pk))
        .map(|e| parse_group_members(e).into_iter().collect())
        .unwrap_or_default();
    cache_members(relay_url, group_id, members.clone());
    Ok(members)
}

pub async fn fetch_group_admins(
    relay_url: &str,
    group_id: &str,
) -> std::result::Result<Vec<GroupAdmin>, String> {
    let client = ensure_group_relay(relay_url).await?;
    let url = RelayUrl::parse(relay_url).map_err(|e| format!("Invalid relay URL: {e}"))?;
    let Some(relay_pk) = crate::stores::relay::nip11_info::fetch_relay_signing_pubkey(relay_url).await else {
        log::warn!(
            "Refusing to trust unverified kind:39001 admins list for {relay_url}'{group_id}: NIP-11 relay pubkey unavailable"
        );
        cache_admins(relay_url, group_id, Vec::new());
        return Ok(Vec::new());
    };
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_GROUP_ADMINS))
        .identifier(group_id)
        .author(relay_pk)
        .limit(5);
    let events = crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Targeted(vec![(url, vec![filter])]),
        crate::stores::nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch admins: {e}"))?;
    let admins: Vec<GroupAdmin> = select_verified_authority_event(events.iter(), Some(relay_pk))
        .map(parse_group_admins)
        .unwrap_or_default();
    cache_admins(relay_url, group_id, admins.clone());
    if !admins.is_empty() {
        let g = get_cached_group(relay_url, group_id);
        let pks: Vec<String> = admins.iter().map(|a| a.pubkey.clone()).collect();
        let g_created = g.as_ref().map(|gr| gr.created_at).unwrap_or(0);
        record_group_admins(
            relay_url,
            group_id,
            g.as_ref().and_then(|gr| gr.name.as_deref()),
            &pks,
            g_created,
        );
    }
    Ok(admins)
}

pub async fn check_membership_status(
    relay_url: &str,
    group_id: &str,
    user_pubkey: &str,
) -> std::result::Result<GroupMembershipStatus, String> {
    let session_gen = crate::stores::auth_store::session_generation();
    let admins = get_cached_admins(relay_url, group_id);
    if let Some(admin) = admins
        .iter()
        .find(|a| a.pubkey.eq_ignore_ascii_case(user_pubkey))
    {
        let status = GroupMembershipStatus::Admin {
            role: admin.role.clone(),
        };
        cache_membership(relay_url, group_id, status.clone());
        return Ok(status);
    }
    let members = get_cached_members(relay_url, group_id);
    if members.iter().any(|m| m.eq_ignore_ascii_case(user_pubkey)) {
        cache_membership(relay_url, group_id, GroupMembershipStatus::Member);
        return Ok(GroupMembershipStatus::Member);
    }
    let client = ensure_group_relay(relay_url).await?;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let url = RelayUrl::parse(relay_url).map_err(|e| format!("Invalid relay URL: {e}"))?;
    let relay_pk = crate::stores::relay::nip11_info::fetch_relay_signing_pubkey(relay_url).await;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let admin_pks: HashSet<String> = admins
        .iter()
        .map(|a| a.pubkey.to_ascii_lowercase())
        .collect();
    if relay_pk.is_none() && admin_pks.is_empty() {
        cache_membership(relay_url, group_id, GroupMembershipStatus::NotInGroup);
        return Ok(GroupMembershipStatus::NotInGroup);
    }
    let filter = Filter::new()
        .kinds(vec![
            Kind::Custom(KIND_PUT_USER),
            Kind::Custom(KIND_REMOVE_USER),
        ])
        .custom_tag(SingleLetterTag::from_char('h').unwrap(), group_id)
        .custom_tag(SingleLetterTag::from_char('p').unwrap(), user_pubkey)
        .limit(10);
    let events = crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Targeted(vec![(url, vec![filter])]),
        crate::stores::nostr_client::FetchProfile::Ui,
    )
    .await
    .map_err(|e| format!("Failed to check membership: {e}"))?;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let authorized_events: Vec<NostrEvent> = events
        .into_iter()
        .filter(|e| is_authorized_moderation_event(e, relay_pk, &admin_pks))
        .collect();
    if authorized_events.is_empty() {
        let members = get_cached_members(relay_url, group_id);
        if members.iter().any(|m| m.eq_ignore_ascii_case(user_pubkey)) {
            cache_membership(relay_url, group_id, GroupMembershipStatus::NotInGroupButKnown);
            return Ok(GroupMembershipStatus::NotInGroupButKnown);
        }
        cache_membership(relay_url, group_id, GroupMembershipStatus::NotInGroup);
        return Ok(GroupMembershipStatus::NotInGroup);
    }
    let latest = authorized_events
        .into_iter()
        .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
        .unwrap();
    let status = if latest.kind.as_u16() == KIND_PUT_USER {
        GroupMembershipStatus::Member
    } else {
        GroupMembershipStatus::NotInGroup
    };
    cache_membership(relay_url, group_id, status.clone());
    Ok(status)
}

type RelayActivity = (RelayUrl, usize);

async fn relay_activity(client: &Client) -> Vec<RelayActivity> {
    let mut relays: Vec<(RelayUrl, Relay)> = client
        .relays()
        .with_capabilities(RelayCapabilities::READ)
        .await
        .into_iter()
        .collect();
    relays.sort_compact_by(|a, b| a.0.cmp(&b.0));
    relays
        .into_iter()
        .filter(|(_, relay)| relay.status().is_connected())
        .map(|(url, relay)| (url, relay.stats().bytes_received()))
        .collect()
}

fn relay_answered(snapshot: &[RelayActivity], now: &[RelayActivity]) -> bool {
    snapshot.iter().any(|(url, before)| {
        now.iter()
            .any(|(current, received)| current == url && received > before)
    })
}

fn commit_user_group_relays_if_current(
    session_gen: u64,
    relay_servers: &[String],
) -> std::result::Result<(), String> {
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    if dioxus::core::Runtime::try_current().is_some() {
        *USER_GROUP_RELAYS.write() = relay_servers.to_vec();
    }
    Ok(())
}

fn clear_user_group_relays_if_current(session_gen: u64) -> std::result::Result<(), String> {
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    if dioxus::core::Runtime::try_current().is_some() {
        USER_GROUP_RELAYS.write().clear();
    }
    Ok(())
}

fn approve_user_group_auth_relays_if_current(
    session_gen: u64,
    list_full: &UserGroupsList,
) -> std::result::Result<(), String> {
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    for (relay_url, _) in &list_full.groups {
        crate::services::admission_policy::approve_auth_relay(relay_url);
    }
    for relay_url in &list_full.relay_servers {
        crate::services::admission_policy::approve_auth_relay(relay_url);
    }
    Ok(())
}

fn finish_user_groups_loading_if_current(session_gen: u64) {
    if crate::stores::auth_store::session_current(session_gen)
        && dioxus::core::Runtime::try_current().is_some()
    {
        *GROUPS_LOADING.write() = false;
        *GROUP_INITIALIZED.write() = true;
    }
}

fn commit_user_groups_if_current(
    session_gen: u64,
    groups: &[Group],
) -> std::result::Result<(), String> {
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    cache_groups(groups);
    if dioxus::core::Runtime::try_current().is_some() {
        *GROUPS_LOADING.write() = false;
        *GROUP_INITIALIZED.write() = true;
    }
    Ok(())
}

/// Fetch the signed-in user's NIP-51 `kind:10009` list including BOTH public
/// `group` / `r` tags AND NIP-44 encrypted private items in `.content`.
pub async fn fetch_user_groups_list_full() -> std::result::Result<UserGroupsList, String> {
    let session_gen = crate::stores::auth_store::session_generation();
    let client =
        crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    let pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    let pk = PublicKey::from_hex(&pubkey).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_USER_GROUPS_LIST))
        .author(pk)
        .limit(1);

    let snapshot = relay_activity(&client).await;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    if snapshot.is_empty() {
        return Err("No relay is connected, so the groups list could not be checked".to_string());
    }
    let events = crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Auto(vec![filter]),
        crate::stores::nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch groups list: {e}"))?;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }

    if let Some(event) = events.into_iter().max_by_key(|event| event.created_at) {
        let mut parsed = parse_user_groups_full_from_event(&event);
        // Decrypt optional NIP-44 private items in `.content` (`[["group", id, relay], ["r", url]]`)
        if !event.content.trim().is_empty()
            && dioxus::core::Runtime::try_current().is_some()
            && *crate::stores::nostr_client::HAS_SIGNER.peek()
        {
            let decrypted = crate::utils::self_encrypt::decrypt_from_self_signer::<Vec<Vec<String>>>(
                &event.content,
            )
            .await;
            if !crate::stores::auth_store::session_current(session_gen) {
                return Err("Account session changed".to_string());
            }
            if let Ok(private_tags) = decrypted {
                merge_raw_tag_tuples(&mut parsed, &private_tags);
            }
        }
        commit_user_group_relays_if_current(session_gen, &parsed.relay_servers)?;
        return Ok(parsed);
    }

    let after_snapshot = relay_activity(&client).await;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    if relay_answered(&snapshot, &after_snapshot) {
        clear_user_group_relays_if_current(session_gen)?;
        Ok(UserGroupsList::default())
    } else {
        Err("Relays did not answer, so it is unknown whether a groups list exists".to_string())
    }
}

pub async fn fetch_user_groups() -> std::result::Result<Vec<Group>, String> {
    use futures::stream::StreamExt;
    let session_gen = crate::stores::auth_store::session_generation();
    if dioxus::core::Runtime::try_current().is_some() {
        *GROUPS_LOADING.write() = true;
    }
    let list_full = match fetch_user_groups_list_full().await {
        Ok(list) => {
            if !crate::stores::auth_store::session_current(session_gen) {
                return Err("Account session changed".to_string());
            }
            list
        }
        Err(e) => {
            finish_user_groups_loading_if_current(session_gen);
            return Err(e);
        }
    };
    approve_user_group_auth_relays_if_current(session_gen, &list_full)?;
    let mut groups: Vec<Group> = futures::stream::iter(list_full.groups.iter())
        .map(|(relay_url, group_id)| {
            fetch_group_full_opts(relay_url, group_id, false, Some(session_gen))
        })
        .buffer_unordered(4)
        .filter_map(|result| async move { result.ok() })
        .collect()
        .await;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    groups.sort_compact_by_key(|g| std::cmp::Reverse(g.created_at));
    commit_user_groups_if_current(session_gen, &groups)?;
    log::info!("Fetched {} user groups", groups.len());
    Ok(groups)
}

fn merge_raw_tag_tuples(out: &mut UserGroupsList, raw_tags: &[Vec<String>]) {
    let mut seen_groups: HashSet<(String, String)> = out.groups.iter().cloned().collect();
    let mut seen_relays: HashSet<String> = out
        .relay_servers
        .iter()
        .map(|r| r.trim_end_matches('/').to_ascii_lowercase())
        .collect();
    for tag in raw_tags {
        match tag.first().map(String::as_str) {
            Some("group") => {
                if let (Some(group_id), Some(relay_url)) = (tag.get(1), tag.get(2))
                    && !group_id.trim().is_empty()
                    && !relay_url.trim().is_empty()
                {
                    let pair = (relay_url.trim().to_string(), group_id.trim().to_string());
                    if seen_groups.insert(pair.clone()) {
                        out.groups.push(pair);
                    }
                }
            }
            Some("r") => {
                if let Some(relay_url) = tag.get(1) {
                    let trimmed = relay_url.trim();
                    if (trimmed.starts_with("wss://") || trimmed.starts_with("ws://"))
                        && seen_relays.insert(trimmed.trim_end_matches('/').to_ascii_lowercase())
                    {
                        out.relay_servers.push(trimmed.to_string());
                    }
                }
            }
            _ => {}
        }
    }
}

fn parse_user_groups_full_from_event(event: &NostrEvent) -> UserGroupsList {
    let mut out = UserGroupsList::default();
    let raw: Vec<Vec<String>> = event.tags.iter().map(|t| t.as_slice().to_vec()).collect();
    merge_raw_tag_tuples(&mut out, &raw);
    out
}

#[cfg(test)]
fn parse_groups_list_from_event(event: &NostrEvent) -> Vec<(String, String)> {
    parse_user_groups_full_from_event(event).groups
}

pub async fn fetch_join_requests(
    relay_url: &str,
    group_id: &str,
) -> std::result::Result<Vec<JoinRequest>, String> {
    let client = ensure_group_relay(relay_url).await?;
    let url = RelayUrl::parse(relay_url).map_err(|e| format!("Invalid relay URL: {e}"))?;
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_JOIN_REQUEST))
        .custom_tag(SingleLetterTag::from_char('h').unwrap(), group_id)
        .limit(50);
    let events = crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Targeted(vec![(url, vec![filter])]),
        crate::stores::nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch join requests: {e}"))?;
    let requests: Vec<JoinRequest> = events
        .into_iter()
        .filter_map(|e| parse_join_request(&e))
        .collect();
    cache_join_requests(relay_url, group_id, requests.clone());
    Ok(requests)
}

/// Fetch NIP-7D Threads (`kind:11`), NIP-22 Comments (`kind:1111`), and
/// legacy `kind:12` thread replies scoped to `group_id`.
pub async fn fetch_group_notes(
    relay_url: &str,
    group_id: &str,
    limit: usize,
    until: Option<u64>,
) -> std::result::Result<Vec<GroupNote>, String> {
    let client = ensure_group_relay(relay_url).await?;
    let url = RelayUrl::parse(relay_url).map_err(|e| format!("Invalid relay URL: {e}"))?;
    let mut filter = Filter::new()
        .kinds(vec![
            Kind::Custom(KIND_GROUP_NOTE),
            Kind::Custom(KIND_NIP22_COMMENT),
            Kind::Custom(KIND_GROUP_NOTE_REPLY),
        ])
        .custom_tag(SingleLetterTag::from_char('h').unwrap(), group_id)
        .limit(limit);
    if let Some(ts) = until {
        filter = filter.until(Timestamp::from(ts));
    }
    let events = crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Targeted(vec![(url, vec![filter])]),
        crate::stores::nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch threads: {e}"))?;
    let mut notes: Vec<GroupNote> = events
        .into_iter()
        .filter_map(|e| parse_group_note(&e))
        .collect();
    notes.sort_compact_by_key(|n| std::cmp::Reverse(n.created_at));
    {
        let mut cache = GROUP_NOTES_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for note in &notes {
            cache.put(note.id.clone(), note.clone());
        }
    }
    Ok(notes)
}

#[cfg(test)]
mod user_groups_list_tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent};
    use nostr::key::Keys;

    fn url(value: &str) -> RelayUrl {
        RelayUrl::parse(value).unwrap()
    }

    #[test]
    fn groups_and_relays_are_read_from_kind_10009() {
        let tags = vec![
            Tag::custom("alt", ["Groups the user is in"]),
            Tag::custom("r", ["wss://groups.example"]),
            Tag::custom("group", ["chess", "wss://groups.example"]),
            Tag::custom("group", ["books", "wss://books.example", "Book club"]),
            Tag::custom("group", ["books", "wss://books.example"]),
            Tag::custom("group", ["no-relay"]),
            Tag::custom("h", ["chess"]),
        ];
        let event = EventBuilder::new(Kind::Custom(KIND_USER_GROUPS_LIST), "")
            .tags(tags)
            .finalize(&Keys::generate())
            .unwrap();
        let full = parse_user_groups_full_from_event(&event);
        assert_eq!(
            full.groups,
            vec![
                ("wss://groups.example".to_string(), "chess".to_string()),
                ("wss://books.example".to_string(), "books".to_string()),
            ]
        );
        assert_eq!(full.relay_servers, vec!["wss://groups.example".to_string()]);
        assert_eq!(parse_groups_list_from_event(&event), full.groups);
    }

    #[test]
    fn an_empty_result_is_verified_only_when_a_relay_answered() {
        let snapshot = vec![(url("wss://a.example"), 100), (url("wss://b.example"), 200)];
        assert!(!relay_answered(&snapshot, &snapshot));
        assert!(!relay_answered(&snapshot, &[]));
        assert!(!relay_answered(&snapshot, &[(url("wss://c.example"), 500)]));
        assert!(relay_answered(
            &snapshot,
            &[(url("wss://a.example"), 100), (url("wss://b.example"), 201)]
        ));
    }

    #[test]
    fn nip29_moderation_authorization_fails_closed_without_relay_or_admin_key() {
        let stranger = Keys::generate();
        let relay = Keys::generate();
        let admin = Keys::generate();
        let ev = EventBuilder::new(Kind::Custom(KIND_PUT_USER), "")
            .finalize(&stranger)
            .unwrap();
        let empty_admins = HashSet::new();
        assert!(!is_authorized_moderation_event(&ev, None, &empty_admins));
        assert!(!is_authorized_moderation_event(
            &ev,
            Some(relay.public_key()),
            &HashSet::from([admin.public_key().to_hex()])
        ));
        let relay_ev = EventBuilder::new(Kind::Custom(KIND_PUT_USER), "")
            .finalize(&relay)
            .unwrap();
        assert!(is_authorized_moderation_event(
            &relay_ev,
            Some(relay.public_key()),
            &empty_admins
        ));
        let admin_ev = EventBuilder::new(Kind::Custom(KIND_REMOVE_USER), "")
            .finalize(&admin)
            .unwrap();
        assert!(is_authorized_moderation_event(
            &admin_ev,
            None,
            &HashSet::from([admin.public_key().to_hex()])
        ));
    }

    #[test]
    fn verified_authority_event_fails_closed_without_nip11_relay_pubkey() {
        let relay = Keys::generate();
        let attacker = Keys::generate();
        let attacker_admins = EventBuilder::new(Kind::Custom(KIND_GROUP_ADMINS), "")
            .tag(Tag::parse(["d", "rust"]).unwrap())
            .tag(Tag::parse(["p", &attacker.public_key().to_hex(), "admin"]).unwrap())
            .finalize(&attacker)
            .unwrap();
        let relay_admins = EventBuilder::new(Kind::Custom(KIND_GROUP_ADMINS), "")
            .tag(Tag::parse(["d", "rust"]).unwrap())
            .tag(Tag::parse(["p", &relay.public_key().to_hex(), "admin"]).unwrap())
            .finalize(&relay)
            .unwrap();
        let events = vec![attacker_admins.clone(), relay_admins.clone()];

        // Without a NIP-11 verified relay pubkey, authority selection MUST fail closed.
        assert!(select_verified_authority_event(events.iter(), None).is_none());

        // With a verified relay pubkey, only events signed by that relay key are accepted.
        let picked = select_verified_authority_event(events.iter(), Some(relay.public_key()));
        assert_eq!(picked.map(|e| e.id), Some(relay_admins.id));
        assert!(
            select_verified_authority_event(
                std::iter::once(&attacker_admins),
                Some(relay.public_key())
            )
            .is_none()
        );
    }

    #[test]
    fn stale_session_blocks_group_relays_cache_loading_and_auth_relay_approval() {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let runtime = vdom.runtime();
        let _rt_guard = dioxus::core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(dioxus::core::ScopeId::ROOT, || {
            let stale_relay = "wss://stale-group-isolation-p157.example";
            let stale_gid = "private-group-p157-stale";
            let current_relay = "wss://current-group-isolation-p157.example";
            let current_gid = "private-group-p157-current";

            USER_GROUP_RELAYS.write().clear();
            *GROUPS_LOADING.write() = true;
            *GROUP_INITIALIZED.write() = false;

            let current_gen = crate::stores::auth_store::session_generation();
            let stale_gen = current_gen.wrapping_add(1);

            let stale_list = UserGroupsList {
                groups: vec![(stale_relay.to_string(), stale_gid.to_string())],
                relay_servers: vec![stale_relay.to_string()],
            };
            let stale_group = Group {
                id: stale_gid.to_string(),
                relay_url: stale_relay.to_string(),
                name: Some("Account A Private Group".to_string()),
                about: None,
                picture: None,
                banner: None,
                is_private: true,
                is_restricted: true,
                is_hidden: true,
                is_closed: true,
                supported_kinds: None,
                has_livekit: false,
                parent_id: None,
                child_ids: Vec::new(),
                created_at: 1_700_000_000,
                event: None,
                relay_verified: false,
            };

            assert!(commit_user_group_relays_if_current(stale_gen, &stale_list.relay_servers).is_err());
            assert!(USER_GROUP_RELAYS.peek().is_empty());

            assert!(approve_user_group_auth_relays_if_current(stale_gen, &stale_list).is_err());
            assert!(
                !crate::services::admission_policy::is_tier1_auto_approved(
                    &RelayUrl::parse(stale_relay).unwrap()
                ),
                "stale session must not approve Account A's private NIP-42 relay"
            );

            finish_user_groups_loading_if_current(stale_gen);
            assert!(*GROUPS_LOADING.peek());
            assert!(!*GROUP_INITIALIZED.peek());

            assert!(commit_user_groups_if_current(stale_gen, &[stale_group]).is_err());
            assert!(get_cached_group(stale_relay, stale_gid).is_none());
            assert!(*GROUPS_LOADING.peek());
            assert!(!*GROUP_INITIALIZED.peek());

            // Stale clear must not wipe Account B's populated USER_GROUP_RELAYS.
            let current_list = UserGroupsList {
                groups: vec![(current_relay.to_string(), current_gid.to_string())],
                relay_servers: vec![current_relay.to_string()],
            };
            assert!(
                commit_user_group_relays_if_current(current_gen, &current_list.relay_servers)
                    .is_ok()
            );
            assert_eq!(*USER_GROUP_RELAYS.peek(), vec![current_relay.to_string()]);
            assert!(clear_user_group_relays_if_current(stale_gen).is_err());
            assert_eq!(*USER_GROUP_RELAYS.peek(), vec![current_relay.to_string()]);

            let current_group = Group {
                id: current_gid.to_string(),
                relay_url: current_relay.to_string(),
                name: Some("Account B Group".to_string()),
                about: None,
                picture: None,
                banner: None,
                is_private: true,
                is_restricted: false,
                is_hidden: false,
                is_closed: false,
                supported_kinds: None,
                has_livekit: false,
                parent_id: None,
                child_ids: Vec::new(),
                created_at: 1_700_000_010,
                event: None,
                relay_verified: false,
            };
            assert!(commit_user_groups_if_current(current_gen, &[current_group]).is_ok());
            assert!(get_cached_group(current_relay, current_gid).is_some());
            assert!(!*GROUPS_LOADING.peek());
            assert!(*GROUP_INITIALIZED.peek());

            reset_account_state();
        });
    }
}
