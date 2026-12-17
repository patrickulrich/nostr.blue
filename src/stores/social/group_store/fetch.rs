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

/// Authorize a NIP-29 privileged moderation/membership event (`9000`/`9001`/`9005`):
/// MUST be authored by the verified relay signing key (`self` / `pubkey`) OR a
/// known group admin. Always fails closed when neither is known!
pub fn is_authorized_moderation_event(
    event: &NostrEvent,
    relay_pk: Option<PublicKey>,
    admin_pks: &HashSet<String>,
) -> bool {
    let is_relay = relay_pk.is_some_and(|pk| event.pubkey == pk);
    let is_admin = admin_pks.contains(&event.pubkey.to_hex());
    is_relay || is_admin
}

pub async fn fetch_groups_from_relay(
    relay_url: &str,
) -> std::result::Result<Vec<Group>, String> {
    let client = ensure_group_relay(relay_url).await?;
    let url = RelayUrl::parse(relay_url).map_err(|e| format!("Invalid relay URL: {}", e))?;
    let relay_pk = crate::stores::relay::nip11_info::fetch_relay_signing_pubkey(relay_url).await;
    let filter = all_groups_filter(relay_pk);
    let events = crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Targeted(vec![(url, vec![filter])]),
        crate::stores::nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch groups: {}", e))?;
    let mut newest_by_id: HashMap<String, NostrEvent> = HashMap::new();
    for event in events {
        if let Some(expected_pk) = relay_pk
            && event.pubkey != expected_pk
        {
            continue;
        }
        if let Some(d_tag) = event.tags.identifier() {
            let replace = newest_by_id
                .get(&d_tag)
                .is_none_or(|cur| {
                    event.created_at > cur.created_at
                        || (event.created_at == cur.created_at && event.id < cur.id)
                });
            if replace {
                newest_by_id.insert(d_tag, event);
            }
        }
    }
    let verified = relay_pk.is_some();
    let groups: Vec<Group> = newest_by_id
        .values()
        .filter_map(|e| {
            let mut g = parse_group_metadata(e, relay_url)?;
            g.relay_verified = verified;
            Some(g)
        })
        .collect();
    cache_groups(&groups);
    log::info!("Fetched {} groups from {}", groups.len(), relay_url);
    Ok(groups)
}

pub async fn fetch_group_full(
    relay_url: &str,
    group_id: &str,
) -> std::result::Result<Group, String> {
    if let Some(cached) = get_cached_group(relay_url, group_id) {
        return Ok(cached);
    }
    let client = ensure_group_relay(relay_url).await?;
    let url = RelayUrl::parse(relay_url).map_err(|e| format!("Invalid relay URL: {}", e))?;
    let relay_pk = crate::stores::relay::nip11_info::fetch_relay_signing_pubkey(relay_url).await;
    let filter = group_metadata_filter(group_id, relay_pk);
    let events = crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Targeted(vec![(url, vec![filter])]),
        crate::stores::nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch group metadata: {}", e))?;

    let newest_meta = select_newest_relay_event(
        events.iter().filter(|e| e.kind.as_u16() == KIND_GROUP_METADATA),
        relay_pk,
    );
    // When NIP-11 is unavailable (e.g. Web CORS), prefer admin/member/role events
    // sharing the kind-39000 metadata signer for consistency.
    let effective_pk = relay_pk.or_else(|| newest_meta.map(|m| m.pubkey));
    let newest_admins = select_newest_relay_event(
        events.iter().filter(|e| e.kind.as_u16() == KIND_GROUP_ADMINS),
        effective_pk,
    );
    let newest_members = select_newest_relay_event(
        events.iter().filter(|e| e.kind.as_u16() == KIND_GROUP_MEMBERS),
        effective_pk,
    );
    let newest_roles = select_newest_relay_event(
        events.iter().filter(|e| e.kind.as_u16() == KIND_GROUP_ROLES),
        effective_pk,
    );

    if let Some(admins_ev) = newest_admins {
        cache_admins(relay_url, group_id, parse_group_admins(admins_ev));
    }
    if let Some(members_ev) = newest_members {
        let members: HashSet<String> = parse_group_members(members_ev).into_iter().collect();
        cache_members(relay_url, group_id, members);
    }
    if let Some(roles_ev) = newest_roles {
        cache_roles(relay_url, group_id, parse_group_roles(roles_ev));
    }
    let mut group = newest_meta
        .and_then(|e| parse_group_metadata(e, relay_url))
        .ok_or_else(|| "Group metadata not found".to_string())?;
    group.relay_verified = relay_pk.is_some();
    cache_group(&group);
    Ok(group)
}

pub async fn fetch_group_messages(
    relay_url: &str,
    group_id: &str,
    limit: usize,
    until: Option<u64>,
) -> std::result::Result<Vec<GroupMessage>, String> {
    let client = ensure_group_relay(relay_url).await?;
    let url = RelayUrl::parse(relay_url).map_err(|e| format!("Invalid relay URL: {}", e))?;
    let filter = group_messages_filter(group_id, limit, until);
    let events = crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Targeted(vec![(url, vec![filter])]),
        crate::stores::nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch messages: {}", e))?;
    let mut messages: Vec<GroupMessage> = events
        .into_iter()
        .filter_map(|e| parse_group_message(&e))
        .collect();
    messages.sort_by_key(|m| std::cmp::Reverse(m.created_at));
    cache_messages(&messages);
    for msg in &messages {
        track_previous_event(relay_url, group_id, &msg.id);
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
    let url = RelayUrl::parse(relay_url).map_err(|e| format!("Invalid relay URL: {}", e))?;
    let relay_pk = crate::stores::relay::nip11_info::fetch_relay_signing_pubkey(relay_url).await;
    let mut filter = Filter::new()
        .kind(Kind::Custom(KIND_GROUP_MEMBERS))
        .identifier(group_id)
        .limit(if relay_pk.is_some() { 5 } else { 50 });
    if let Some(pk) = relay_pk {
        filter = filter.author(pk);
    }
    let events = crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Targeted(vec![(url, vec![filter])]),
        crate::stores::nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch members: {}", e))?;
    let members: HashSet<String> = select_newest_relay_event(events.iter(), relay_pk)
        .map(|e| parse_group_members(e).into_iter().collect())
        .unwrap_or_default();
    cache_members(relay_url, group_id, members.clone());
    log::info!("Fetched {} members for group {}", members.len(), group_id);
    Ok(members)
}

pub async fn fetch_group_admins(
    relay_url: &str,
    group_id: &str,
) -> std::result::Result<Vec<GroupAdmin>, String> {
    let client = ensure_group_relay(relay_url).await?;
    let url = RelayUrl::parse(relay_url).map_err(|e| format!("Invalid relay URL: {}", e))?;
    let relay_pk = crate::stores::relay::nip11_info::fetch_relay_signing_pubkey(relay_url).await;
    let mut filter = Filter::new()
        .kind(Kind::Custom(KIND_GROUP_ADMINS))
        .identifier(group_id)
        .limit(if relay_pk.is_some() { 5 } else { 50 });
    if let Some(pk) = relay_pk {
        filter = filter.author(pk);
    }
    let events = crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Targeted(vec![(url, vec![filter])]),
        crate::stores::nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch admins: {}", e))?;
    let admins: Vec<GroupAdmin> = select_newest_relay_event(events.iter(), relay_pk)
        .map(parse_group_admins)
        .unwrap_or_default();
    cache_admins(relay_url, group_id, admins.clone());
    log::info!("Fetched {} admins for group {}", admins.len(), group_id);
    Ok(admins)
}

pub async fn check_membership_status(
    relay_url: &str,
    group_id: &str,
    user_pubkey: &str,
) -> std::result::Result<GroupMembershipStatus, String> {
    let admins = get_cached_admins(relay_url, group_id);
    if let Some(admin) = admins.iter().find(|a| a.pubkey == user_pubkey) {
        let status = GroupMembershipStatus::Admin {
            role: admin.role.clone(),
        };
        cache_membership(relay_url, group_id, status.clone());
        return Ok(status);
    }
    let members = get_cached_members(relay_url, group_id);
    if members.contains(user_pubkey) {
        cache_membership(relay_url, group_id, GroupMembershipStatus::Member);
        return Ok(GroupMembershipStatus::Member);
    }
    let client = ensure_group_relay(relay_url).await?;
    let url = RelayUrl::parse(relay_url).map_err(|e| format!("Invalid relay URL: {}", e))?;
    let relay_pk = crate::stores::relay::nip11_info::fetch_relay_signing_pubkey(relay_url).await;
    let admin_pks: HashSet<String> = admins
        .iter()
        .map(|a| a.pubkey.to_ascii_lowercase())
        .collect();
    // Fail closed: never trust kind 9000/9001 membership mutations unless we
    // have either the relay's verified NIP-11 signing key or verified admins.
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
    .map_err(|e| format!("Failed to check membership: {}", e))?;
    // Only trust NIP-29 put-user/remove-user moderation events authored by the
    // relay itself or by a verified group admin.
    let authorized_events: Vec<NostrEvent> = events
        .into_iter()
        .filter(|e| is_authorized_moderation_event(e, relay_pk, &admin_pks))
        .collect();
    if authorized_events.is_empty() {
        let members = get_cached_members(relay_url, group_id);
        if members.contains(user_pubkey) {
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

/// A connected READ relay and the bytes it had received when the groups
/// list was requested. A relay answering the request — with an EOSE —
/// receives bytes.
type RelayActivity = (RelayUrl, usize);

/// The READ relays that are connected now, with their received-byte counts.
/// These are the relays a plain REQ can reach.
async fn relay_activity(client: &Client) -> Vec<RelayActivity> {
    let mut relays: Vec<(RelayUrl, Relay)> = client
        .relays()
        .with_capabilities(RelayCapabilities::READ)
        .await
        .into_iter()
        .collect();
    relays.sort_by(|a, b| a.0.cmp(&b.0));
    relays
        .into_iter()
        .filter(|(_, relay)| relay.status().is_connected())
        .map(|(url, relay)| (url, relay.stats().bytes_received()))
        .collect()
}

/// Whether any relay in `snapshot` has received bytes since `snapshot` was
/// taken. Pure, so the rule is unit-tested without a relay.
fn relay_answered(snapshot: &[RelayActivity], now: &[RelayActivity]) -> bool {
    snapshot.iter().any(|(url, before)| {
        now.iter()
            .any(|(current, received)| current == url && received > before)
    })
}

/// The user's groups list (NIP-51 kind 10009) as `(relay_url, group_id)` pairs.
///
/// `Ok(vec![])` means the user has no list: a connected relay answered the
/// request and served nothing. When no relay could answer, the result is
/// `Err` — the fetch facade reports an unrouted or timed-out request as an
/// empty result, and that must not pass for a verified-empty list.
pub async fn fetch_user_groups_list(
) -> std::result::Result<Vec<(String, String)>, String> {
    let client =
        crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    let pubkey = crate::stores::auth_store::get_pubkey()
        .ok_or("Not logged in")?;
    let pk = PublicKey::from_hex(&pubkey).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_USER_GROUPS_LIST))
        .author(pk)
        .limit(1);

    let snapshot = relay_activity(&client).await;
    if snapshot.is_empty() {
        return Err(
            "No relay is connected, so the groups list could not be checked".to_string(),
        );
    }
    let events = crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Auto(vec![filter]),
        crate::stores::nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch groups list: {}", e))?;
    // A replaceable event: when relays disagree, the newest version wins.
    if let Some(event) = events.into_iter().max_by_key(|event| event.created_at) {
        return Ok(parse_groups_list_from_event(&event));
    }
    // Nothing was served: verified empty only if a relay actually answered.
    if relay_answered(&snapshot, &relay_activity(&client).await) {
        Ok(Vec::new())
    } else {
        Err(
            "Relays did not answer, so it is unknown whether a groups list exists".to_string(),
        )
    }
}

pub async fn fetch_user_groups() -> std::result::Result<Vec<Group>, String> {
    use futures::stream::StreamExt;
    *GROUPS_LOADING.write() = true;
    let group_list = {
        let result = fetch_user_groups_list().await;
        *GROUPS_LOADING.write() = false;
        *GROUP_INITIALIZED.write() = true;
        result?
    };
    // Joined NIP-29 group host relays often require NIP-42 AUTH.
    for (relay_url, _) in &group_list {
        crate::services::admission_policy::approve_auth_relay(relay_url);
    }
    let mut groups: Vec<Group> = futures::stream::iter(group_list.iter())
        .map(|(relay_url, group_id)| fetch_group_full(relay_url, group_id))
        .buffer_unordered(4)
        .filter_map(|result| async move { result.ok() })
        .collect()
        .await;
    groups.sort_by_key(|g| std::cmp::Reverse(g.created_at));
    cache_groups(&groups);
    *GROUPS_LOADING.write() = false;
    *GROUP_INITIALIZED.write() = true;
    log::info!("Fetched {} user groups", groups.len());
    Ok(groups)
}

/// The `(relay_url, group_id)` pairs a groups list event holds, in list
/// order. A group listed more than once — bare and with its optional name —
/// is listed once.
fn parse_groups_list_from_event(event: &NostrEvent) -> Vec<(String, String)> {
    let mut seen = std::collections::HashSet::new();
    event
        .tags
        .iter()
        .filter(|t| t.kind() == "group")
        .filter_map(|t| {
            let slice = t.as_slice();
            let group_id = slice.get(1)?.to_string();
            let relay_url = slice.get(2)?.to_string();
            Some((relay_url, group_id))
        })
        .filter(|group| seen.insert(group.clone()))
        .collect()
}


pub async fn fetch_join_requests(
    relay_url: &str,
    group_id: &str,
) -> std::result::Result<Vec<JoinRequest>, String> {
    let client = ensure_group_relay(relay_url).await?;
    let url = RelayUrl::parse(relay_url).map_err(|e| format!("Invalid relay URL: {}", e))?;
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
    .map_err(|e| format!("Failed to fetch join requests: {}", e))?;
    let requests: Vec<JoinRequest> = events
        .into_iter()
        .filter_map(|e| parse_join_request(&e))
        .collect();
    cache_join_requests(relay_url, group_id, requests.clone());
    log::info!("Fetched {} join requests for group {}", requests.len(), group_id);
    Ok(requests)
}

pub async fn fetch_group_notes(
    relay_url: &str,
    group_id: &str,
    limit: usize,
    until: Option<u64>,
) -> std::result::Result<Vec<GroupNote>, String> {
    let client = ensure_group_relay(relay_url).await?;
    let url = RelayUrl::parse(relay_url).map_err(|e| format!("Invalid relay URL: {}", e))?;
    let mut filter = Filter::new()
        .kinds(vec![
            Kind::Custom(KIND_GROUP_NOTE),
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
    .map_err(|e| format!("Failed to fetch notes: {}", e))?;
    let notes: Vec<GroupNote> = events
        .into_iter()
        .filter_map(|e| parse_group_note(&e))
        .collect();
    {
        let mut cache = GROUP_NOTES_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for note in &notes {
            cache.put(note.id.clone(), note.clone());
        }
    }
    log::info!("Fetched {} notes for group {}", notes.len(), group_id);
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
    fn groups_are_read_from_group_tags_as_relay_then_id() {
        let tags = vec![
            Tag::custom("alt", ["Groups the user is in"]),
            Tag::custom("r", ["wss://groups.example"]),
            Tag::custom("group", ["chess", "wss://groups.example"]),
            Tag::custom("group", ["books", "wss://books.example", "Book club"]),
            // The same group, bare and with its optional name, is one entry.
            Tag::custom("group", ["books", "wss://books.example"]),
            // Malformed entries carry no (id, relay) pair and are skipped.
            Tag::custom("group", ["no-relay"]),
            Tag::custom("h", ["chess"]),
        ];
        let event = EventBuilder::new(Kind::Custom(KIND_USER_GROUPS_LIST), "")
            .tags(tags)
            .finalize(&Keys::generate())
            .unwrap();
        assert_eq!(
            parse_groups_list_from_event(&event),
            vec![
                ("wss://groups.example".to_string(), "chess".to_string()),
                ("wss://books.example".to_string(), "books".to_string()),
            ]
        );
    }

    #[test]
    fn an_empty_result_is_verified_only_when_a_relay_answered() {
        let snapshot = vec![(url("wss://a.example"), 100), (url("wss://b.example"), 200)];
        // Nothing received since the request was sent.
        assert!(!relay_answered(&snapshot, &snapshot));
        // Every relay gone by the time the fetch returned.
        assert!(!relay_answered(&snapshot, &[]));
        // Traffic on a relay that was not asked does not count.
        assert!(!relay_answered(&snapshot, &[(url("wss://c.example"), 500)]));
        // An answer — an EOSE is one — is received bytes on a relay that was asked.
        assert!(relay_answered(
            &snapshot,
            &[(url("wss://a.example"), 100), (url("wss://b.example"), 201)]
        ));
        assert!(relay_answered(&snapshot, &[(url("wss://b.example"), 999)]));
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
        // Neither relay signing key nor admin list known -> MUST fail closed.
        assert!(!is_authorized_moderation_event(&ev, None, &empty_admins));
        // Wrong signer rejected.
        assert!(!is_authorized_moderation_event(
            &ev,
            Some(relay.public_key()),
            &HashSet::from([admin.public_key().to_hex()])
        ));
        // Relay signing key or listed admin accepted.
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
}
