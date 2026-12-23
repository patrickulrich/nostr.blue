//! Releases Service
//!
//! Handles NIP-82 addressable software releases (`Kind::ReleaseArtifactSet` = 30063)
//! with structured Kind 3063 release assets (SHA-256 / size / MIME), plus read-only
//! backwards compatibility for legacy Kind 1626 releases.
use crate::services::git_hosting::relay_routing::{
    dedup_addressable_events, fetch_code_events_with_db_merge, publish_code_event,
    repo_relays_for_coordinate,
};
use crate::stores::code_store::{
    cache_release, cache_release_events, get_cached_release, get_cached_repo,
    remove_cached_release,
};
use crate::stores::nostr_client::FetchProfile;
use crate::stores::publish_queue::types::QueueEventType;
use crate::utils::nip34::{decode_event_id, Release, ReleaseAsset};
use nostr_sdk::prelude::*;
use std::collections::{HashMap, HashSet};

/// Structured release asset metadata used when publishing NIP-82 Kind 3063 assets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseAssetInput {
    pub url: String,
    pub sha256: Option<String>,
    pub mime: Option<String>,
    pub size: Option<u64>,
    pub filename: Option<String>,
}

/// Fetch releases (NIP-82 Kind 30063 + legacy Kind 1626) for a repository by naddr.
/// Authorizes releases published by either the repository owner OR any listed maintainer,
/// and hydrates linked NIP-82 Kind 3063 asset events.
pub async fn fetch_repo_releases(naddr: &str) -> Result<Vec<Release>, String> {
    let (coord, hint_relays) =
        crate::utils::nip34::decode_repo_naddr(naddr).map_err(|e| format!("Invalid naddr: {e}"))?;
    let coord_key = format!(
        "{}:{}:{}",
        coord.kind.as_u16(),
        coord.public_key.to_hex(),
        coord.identifier
    );
    let cached_repo = get_cached_repo(&coord_key);
    let mut relays: Vec<String> = hint_relays.into_iter().map(|r| r.to_string()).collect();
    relays.extend(repo_relays_for_coordinate(&coord));

    let mut allowed_authors: HashSet<String> = HashSet::new();
    allowed_authors.insert(coord.public_key.to_hex().to_ascii_lowercase());
    let mut author_pks: Vec<PublicKey> = vec![coord.public_key];
    if let Some(ref repo) = cached_repo {
        for m in &repo.maintainers {
            if let Ok(pk) = PublicKey::from_hex(m)
                && allowed_authors.insert(pk.to_hex().to_ascii_lowercase())
            {
                author_pks.push(pk);
            }
        }
    }

    let filter = Filter::new()
        .kinds(vec![
            Kind::ReleaseArtifactSet,
            Kind::Custom(Release::LEGACY_KIND),
        ])
        .authors(author_pks)
        .custom_tag(SingleLetterTag::from_char('a').unwrap(), coord.to_string())
        .limit(100);

    let events = fetch_code_events_with_db_merge(filter, &relays, FetchProfile::Std)
        .await
        .map_err(|e| format!("Failed to fetch releases: {e}"))?;
    let deduped = dedup_addressable_events(events);

    let mut releases: Vec<Release> = deduped
        .iter()
        .filter(|e| allowed_authors.contains(&e.pubkey.to_hex().to_ascii_lowercase()))
        .filter_map(Release::from_event)
        .collect();

    // Hydrate linked NIP-82 Kind 3063 asset events in one batch.
    let asset_ids: Vec<EventId> = releases
        .iter()
        .flat_map(|r| r.asset_event_ids.iter())
        .filter_map(|hex| EventId::from_hex(hex).ok())
        .collect();
    if !asset_ids.is_empty() {
        let asset_filter = Filter::new()
            .kind(Kind::Custom(ReleaseAsset::KIND))
            .ids(asset_ids);
        if let Ok(asset_events) =
            fetch_code_events_with_db_merge(asset_filter, &relays, FetchProfile::Ui).await
        {
            let asset_map: HashMap<String, ReleaseAsset> = asset_events
                .iter()
                .filter_map(ReleaseAsset::from_event)
                .map(|a| (a.event_id.clone(), a))
                .collect();
            for rel in &mut releases {
                for aid in &rel.asset_event_ids {
                    if let Some(asset) = asset_map.get(aid) {
                        if !rel.assets.iter().any(|u| u == &asset.url) {
                            rel.assets.push(asset.url.clone());
                        }
                        rel.structured_assets.push(asset.clone());
                    }
                }
            }
        }
    }

    for rel in &releases {
        cache_release(rel.clone());
    }
    releases.sort_by_key(|r| std::cmp::Reverse(r.created_at));
    Ok(releases)
}

/// Publish a new NIP-82 addressable release (`Kind::ReleaseArtifactSet` = 30063)
/// using plain URL assets.
pub async fn publish_release(
    repository: &Coordinate,
    tag_name: &str,
    title: Option<&str>,
    description: &str,
    assets: &[&str],
    prerelease: bool,
) -> Result<EventId, String> {
    let inputs: Vec<ReleaseAssetInput> = assets
        .iter()
        .map(|u| u.trim())
        .filter(|u| !u.is_empty())
        .map(|u| ReleaseAssetInput {
            url: u.to_string(),
            sha256: None,
            mime: None,
            size: None,
            filename: u.rsplit('/').next().map(str::to_string),
        })
        .collect();
    publish_release_with_assets(repository, tag_name, title, description, &inputs, prerelease).await
}

/// Publish a NIP-82 addressable release (`30063`) alongside structured NIP-82
/// asset events (`3063`) when SHA-256 / size / MIME metadata is present (e.g. Blossom uploads).
pub async fn publish_release_with_assets(
    repository: &Coordinate,
    tag_name: &str,
    title: Option<&str>,
    description: &str,
    assets: &[ReleaseAssetInput],
    prerelease: bool,
) -> Result<EventId, String> {
    let clean_tag = tag_name.trim();
    if clean_tag.is_empty() {
        return Err("Release version/tag name is required".to_string());
    }
    let relays = repo_relays_for_coordinate(repository);
    let d_tag = format!("{}@{}", repository.identifier, clean_tag);

    let mut linked_asset_ids: Vec<EventId> = Vec::new();
    let mut published_assets: Vec<ReleaseAsset> = Vec::new();

    for asset in assets {
        let u = asset.url.trim();
        if !(u.starts_with("https://") || u.starts_with("http://")) {
            continue;
        }
        // Publish a Kind 3063 asset event when rich metadata (sha256/mime/size) is present.
        if asset.sha256.is_some() || asset.mime.is_some() || asset.size.is_some() {
            let mut ab = EventBuilder::new(Kind::Custom(ReleaseAsset::KIND), "")
                .tag(Tag::custom("url", [u]))
                .tag(Tag::custom("version", [clean_tag]))
                .tag(Tag::coordinate(repository.clone(), None));
            if let Some(ref x) = asset.sha256 {
                ab = ab.tag(Tag::custom("x", [x.as_str()]));
            }
            if let Some(ref m) = asset.mime {
                ab = ab.tag(Tag::custom("m", [m.as_str()]));
            }
            if let Some(sz) = asset.size {
                ab = ab.tag(Tag::custom("size", [sz.to_string()]));
            }
            if let Some(ref name) = asset.filename {
                ab = ab.tag(Tag::custom("filename", [name.as_str()]));
            }
            ab = ab.tag(Tag::custom("alt", [format!("Release asset for {clean_tag}")]));
            if let Ok(ev) = publish_code_event(ab, &relays, QueueEventType::GitHosting).await {
                linked_asset_ids.push(ev.id);
                if let Some(parsed) = ReleaseAsset::from_event(&ev) {
                    published_assets.push(parsed);
                }
            }
        }
    }

    let mut builder = EventBuilder::new(Kind::ReleaseArtifactSet, description)
        .tag(Tag::identifier(d_tag))
        .tag(Tag::custom("version", [clean_tag]))
        .tag(Tag::coordinate(repository.clone(), None))
        .tag(Tag::public_key(repository.public_key));
    if let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) {
        builder = builder.tag(Tag::custom("name", [t]));
    }
    for aid in &linked_asset_ids {
        builder = builder.tag(Tag::event(*aid));
    }
    for asset in assets {
        let u = asset.url.trim();
        if u.starts_with("https://") || u.starts_with("http://") {
            builder = builder.tag(Tag::custom("url", [u]));
        }
    }
    if prerelease {
        builder = builder.tag(Tag::custom("prerelease", ["true"]));
    }
    builder = builder.tag(Tag::custom(
        "alt",
        [format!("Software release {} ({})", repository.identifier, clean_tag)],
    ));

    let event = publish_code_event(builder, &relays, QueueEventType::GitHosting).await?;
    if let Some(mut parsed) = Release::from_event(&event) {
        parsed.structured_assets = published_assets;
        cache_release(parsed);
    }
    Ok(event.id)
}

/// Delete a release by event ID (publishes NIP-09 Kind 5 with `e`, `k`, and for
/// addressable `30063` releases its `a` coordinate, and evicts it from cache).
pub async fn delete_release(release_event_id: EventId) -> Result<(), String> {
    let hex_id = release_event_id.to_hex();
    let cached = get_cached_release(&hex_id);
    use nostr::nips::nip09::EventDeletionRequest;
    let mut request = EventDeletionRequest::new()
        .id(release_event_id)
        .reason("Release deleted");
    let mut relays = Vec::new();
    let mut del_kind = Kind::ReleaseArtifactSet.as_u16();

    if let Some(ref rel) = cached {
        del_kind = rel.kind;
        relays = crate::services::git_hosting::relay_routing::repo_relays_for_naddr(
            &rel.repository_naddr,
        );
        if rel.kind == Release::KIND
            && let Ok(pk) = PublicKey::from_hex(&rel.pubkey)
        {
            let addr = Coordinate::new(Kind::ReleaseArtifactSet, pk).identifier(&rel.d_tag);
            request = request.coordinate(addr);
        }
    }

    let builder = request
        .into_event_builder()
        .tag(Tag::custom("k", [del_kind.to_string()]));
    publish_code_event(builder, &relays, QueueEventType::GitHosting).await?;
    remove_cached_release(&hex_id);
    Ok(())
}

/// Fetch a release by its event ID (hex, note1, or nevent1)
pub async fn fetch_release(event_ref: &str) -> Result<Release, String> {
    let event_id =
        decode_event_id(event_ref).map_err(|e| format!("Invalid event reference: {e}"))?;
    let hex_id = event_id.to_hex();
    if let Some(release) = get_cached_release(&hex_id) {
        return Ok(release);
    }
    let filter = Filter::new().id(event_id).kinds(vec![
        Kind::ReleaseArtifactSet,
        Kind::Custom(Release::LEGACY_KIND),
    ]);
    let events = fetch_code_events_with_db_merge(filter, &[], FetchProfile::Std)
        .await
        .map_err(|e| format!("Failed to fetch release: {e}"))?;
    cache_release_events(&events);
    get_cached_release(&hex_id).ok_or_else(|| "Release not found".to_string())
}
