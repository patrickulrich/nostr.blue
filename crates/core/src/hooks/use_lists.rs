use nostrblue_protocol::CompactSortExt;
use crate::stores::{auth_store, nostr_client};
use crate::utils::list_encryption::get_all_list_members_with_status;
use crate::utils::list_kinds::{get_p_tag_count, ALL_LIST_KINDS, INTEREST_LIST, NAMED_PEOPLE};
use dioxus::prelude::*;
use nostr::prelude::{Event, Filter, Kind, PublicKey};
/// User list data structure
#[derive(Clone, Debug, PartialEq)]
pub struct UserList {
    pub id: String,
    pub kind: u16,
    pub name: String,
    pub description: String,
    pub identifier: String,
    pub tags: Vec<nostr::event::Tag>,
    pub created_at: u64,
    pub author: String,
    pub event: Event,
    /// Indicates if the list has encrypted private content (NIP-44)
    pub has_private_content: bool,
    /// Cached total member count including private members (populated after decryption)
    pub total_member_count: Option<usize>,
}
impl UserList {
    /// Create a UserList from a Nostr event
    pub fn from_event(event: Event) -> Option<Self> {
        let kind_u16 = event.kind.as_u16();
        let identifier = match event
            .tags
            .iter()
            .find(|tag| tag.kind() == "d")
            .and_then(|tag| tag.content())
            .map(|s| s.to_string())
        {
            Some(d) => d,
            // Replaceable kind-10015 Interest Lists do not require a `d` tag.
            None if kind_u16 == INTEREST_LIST => String::new(),
            None => return None,
        };
        let name = event
            .tags
            .iter()
            .find(|tag| tag.as_slice().first().map(|s| s.as_str()) == Some("name"))
            .and_then(|tag| tag.content())
            .map(|s| s.to_string())
            .or_else(|| {
                event
                    .tags
                    .iter()
                    .find(|tag| tag.as_slice().first().map(|s| s.as_str()) == Some("title"))
                    .and_then(|tag| tag.content())
                    .map(|s| s.to_string())
            })
            .or_else(|| {
                if !identifier.is_empty() {
                    Some(identifier.clone())
                } else if kind_u16 == INTEREST_LIST {
                    Some("My Interests".to_string())
                } else {
                    None
                }
            })
            .unwrap_or_else(|| "Untitled List".to_string());
        let description = event
            .tags
            .iter()
            .find(|tag| tag.as_slice().first().map(|s| s.as_str()) == Some("description"))
            .and_then(|tag| tag.content())
            .map(|s| s.to_string())
            .unwrap_or_default();
        let has_private_content = !event.content.is_empty();
        Some(UserList {
            id: event.id.to_string(),
            kind: event.kind.as_u16(),
            name,
            description,
            identifier,
            tags: event.tags.clone().to_vec(),
            created_at: event.created_at.as_secs(),
            author: event.pubkey.to_string(),
            has_private_content,
            total_member_count: None,
            event,
        })
    }
}
/// Hook to fetch all user lists (NIP-51)
/// Returns (lists, loading, error, refresh)
#[allow(clippy::type_complexity)]
pub fn use_user_lists() -> (
    Signal<Vec<UserList>>,
    Signal<bool>,
    Signal<Option<String>>,
    Signal<u32>,
) {
    let mut lists = use_signal(Vec::<UserList>::new);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let refresh_trigger = use_signal(|| 0u32);
    let stale = crate::hooks::use_stale_guard();
    use_effect(move || {
        let _trigger = refresh_trigger.read();
        let client_ready = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let (is_authenticated, requires_signer, pubkey_opt) = {
            let auth = auth_store::AUTH_STATE.read();
            (
                auth.is_authenticated,
                auth.login_method
                    .as_ref()
                    .is_some_and(auth_store::LoginMethod::requires_signer),
                auth.pubkey.clone(),
            )
        };
        let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        if !is_authenticated {
            stale.bump();
            lists.set(Vec::new());
            loading.set(false);
            error.set(None);
            return;
        }
        if !client_ready {
            return;
        }
        // Wait for signer before fetching lists (needed for private list decryption)
        // ReadOnly (npub) users don't need a signer - they can still see public list info
        if requires_signer && !has_signer {
            log::debug!("Waiting for signer before fetching lists...");
            return;
        }
        if requires_signer && !relays_applied {
            log::debug!("Waiting for user relay lists before fetching lists...");
            return;
        }
        let Some(pubkey_str) = pubkey_opt else {
            return;
        };
        let token = stale.bump();
        let session_gen = auth_store::session_generation();
        loading.set(true);
        error.set(None);
        spawn(async move {
            let result = fetch_user_lists(&pubkey_str).await;
            if stale.is_stale(token) || !auth_store::session_current(session_gen) {
                return;
            }
            match result {
                Ok(fetched_lists) => {
                    lists.set(fetched_lists);
                    error.set(None);
                }
                Err(e) => {
                    log::error!("Failed to fetch user lists: {}", e);
                    error.set(Some(e));
                }
            }
            loading.set(false);
        });
    });
    (lists, loading, error, refresh_trigger)
}
/// Fetch user lists from relays
async fn fetch_user_lists(pubkey_str: &str) -> Result<Vec<UserList>, String> {
    let session_gen = auth_store::session_generation();
    // Wait for user relay lists if signer is present (critical for NIP-46
    // where signer restoration triggers HAS_SIGNER before relays are applied)
    crate::stores::relay::wait_for_user_relays(
        std::time::Duration::from_secs(5),
        "fetch_user_lists",
    )
    .await;
    if !auth_store::session_current(session_gen) {
        return Ok(Vec::new());
    }
    // Acquire client AFTER `wait_for_user_relays` (R7) so a `rebuild_client()`
    // during the wait never leaves this fetch bound to a shut-down handle.
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    nostr_client::ensure_relays_ready(&client).await;
    if !auth_store::session_current(session_gen) {
        return Ok(Vec::new());
    }
    let pubkey = PublicKey::parse(pubkey_str).map_err(|e| format!("Invalid pubkey: {}", e))?;
    log::info!("Fetching lists for {}", pubkey_str);
    let filter = Filter::new()
        .author(pubkey)
        .kinds(ALL_LIST_KINDS.iter().map(|&k| Kind::from(k)));
    let events = crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Auto(vec![filter]),
        crate::stores::nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch events: {}", e))?;
    // Deduplicate replaceable & addressable lists by (kind, identifier), keeping newest.
    // Exclude the reserved encrypted Close Friends follow set (`kind:30000`, `d="close-friends"`)
    // so generic NIP-51 list pickers never expose it for plaintext additions.
    let mut newest_by_key: std::collections::HashMap<(u16, String), UserList> =
        std::collections::HashMap::new();
    for list in events.into_iter().filter_map(UserList::from_event) {
        if list.kind == NAMED_PEOPLE
            && list.identifier == nostrblue_protocol::close_friends::CLOSE_FRIENDS_D_TAG
        {
            continue;
        }
        let key = (list.kind, list.identifier.clone());
        newest_by_key
            .entry(key)
            .and_modify(|existing| {
                if list.created_at > existing.created_at
                    || (list.created_at == existing.created_at && list.id < existing.id)
                {
                    *existing = list.clone();
                }
            })
            .or_insert(list);
    }
    let mut lists: Vec<UserList> = newest_by_key.into_values().collect();
    for list in &mut lists {
        if list.kind == NAMED_PEOPLE && !list.has_private_content {
            list.total_member_count = Some(get_p_tag_count(&list.tags));
        }
    }
    if *nostr_client::HAS_SIGNER.peek() {
        let private_indices: Vec<usize> = lists
            .iter()
            .enumerate()
            .filter(|(_, list)| list.kind == NAMED_PEOPLE && list.has_private_content)
            .map(|(i, _)| i)
            .collect();
        if !private_indices.is_empty() {
            let mut futures = Vec::with_capacity(private_indices.len());
            for &idx in &private_indices {
                futures.push(get_all_list_members_with_status(&lists[idx].event));
            }
            let results = futures::future::join_all(futures).await;
            for (idx, result) in private_indices.into_iter().zip(results) {
                match result {
                    Ok(r) => {
                        if r.private_decryption_succeeded {
                            lists[idx].total_member_count = Some(r.members.len());
                        }
                    }
                    Err(e) => {
                        log::warn!(
                            "Failed to get members for list '{}': {}",
                            lists[idx].name,
                            e
                        );
                    }
                }
            }
        }
    }
    lists.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
    log::info!("Fetched {} lists", lists.len());
    Ok(lists)
}
