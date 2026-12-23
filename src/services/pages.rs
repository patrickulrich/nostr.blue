//! Pages Service
//!
//! Handles publishing, fetching, and deleting NIP-5A static site manifests (nsites).
//! Uploads files to Blossom and publishes addressable Kind 35128 manifest events.
#![allow(dead_code)]

use crate::services::git_hosting::git_service::git_service;
use crate::services::git_hosting::relay_routing::{
    dedup_addressable_events, fetch_code_events_with_db_merge, publish_code_event,
    repo_relays_for_naddr,
};
use crate::services::git_hosting::repository::fetch_repository;
use crate::stores::media::blossom_store;
use crate::stores::nostr_client::{get_client, FetchProfile, HAS_SIGNER};
use crate::stores::publish_queue::types::QueueEventType;
use crate::utils::nips::nip5a::{
    build_manifest_tags, content_type_for_path, is_static_file, parse_manifest, SiteManifest,
    KIND_NSITE_NAMED, KIND_NSITE_ROOT,
};
use dioxus::signals::ReadableExt;
use nostr_sdk::prelude::*;

pub struct PublishResult {
    pub event_id: EventId,
    pub path_count: usize,
}

#[derive(Debug, Clone)]
pub struct PublishProgress {
    pub uploaded: usize,
    pub total: usize,
    pub current_file: String,
}

fn is_entry_file_path(path: &str) -> bool {
    let norm = path
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_ascii_lowercase();
    norm == "index.html" || norm == "404.html" || norm == "index.md"
}

pub async fn publish_pages_manifest(
    repo_naddr: &str,
    d_tag: &str,
    title: Option<String>,
    description: Option<String>,
    source_url: Option<String>,
    blossom_server: Option<String>,
    progress_cb: Option<Box<dyn Fn(PublishProgress)>>,
) -> Result<PublishResult, String> {
    if !*HAS_SIGNER.read() {
        return Err("Not authenticated. Please sign in to publish.".to_string());
    }

    let repo = fetch_repository(repo_naddr)
        .await
        .map_err(|e| format!("Failed to fetch repo: {}", e))?;

    // Ensure git worker is initialized before listing/reading files on Web.
    crate::services::git_hosting::git_service::GitService::init().await?;
    let gs = git_service();
    let all_paths = gs
        .list_all_files(&repo, Some("HEAD"))
        .await
        .map_err(|e| format!("Failed to list files: {}", e))?;

    let static_paths: Vec<String> = all_paths
        .into_iter()
        .filter(|p| is_static_file(p))
        .collect();

    if static_paths.is_empty() {
        return Err("No static files found in repository.".to_string());
    }

    if !static_paths.iter().any(|p| is_entry_file_path(p)) {
        return Err(
            "Repository must contain an index.html, 404.html, or index.md at root.".to_string(),
        );
    }

    let total = static_paths.len();
    let mut path_hashes: Vec<(String, String)> = Vec::with_capacity(total);
    let mut uploaded_entry_file = false;

    for (i, file_path) in static_paths.iter().enumerate() {
        if let Some(cb) = &progress_cb {
            cb(PublishProgress {
                uploaded: i,
                total,
                current_file: file_path.clone(),
            });
        }

        let normalized_path = if file_path.starts_with('/') {
            file_path.clone()
        } else {
            format!("/{}", file_path.trim_start_matches("./"))
        };

        let is_entry = is_entry_file_path(file_path);
        let bytes = match gs.read_file_bytes(&repo, file_path, Some("HEAD")).await {
            Ok(b) => b,
            Err(e) => {
                if is_entry {
                    return Err(format!("Failed to read entry file '{}': {}", file_path, e));
                }
                log::warn!("Skipping file {}: {}", file_path, e);
                continue;
            }
        };

        let sha256 = blossom_store::calculate_sha256(&bytes);
        let content_type = content_type_for_path(file_path);
        let server = blossom_server
            .clone()
            .or_else(|| Some(blossom_store::get_primary_server()));

        match blossom_store::upload_file(bytes, content_type, server).await {
            Ok(_) => {
                if is_entry {
                    uploaded_entry_file = true;
                }
            }
            Err(e) => {
                if is_entry {
                    return Err(format!("Failed to upload entry file '{}': {}", file_path, e));
                }
                log::warn!("Failed to upload {}: {}", file_path, e);
                continue;
            }
        }

        path_hashes.push((normalized_path, sha256));
    }

    if path_hashes.is_empty() || !uploaded_entry_file {
        return Err("Failed to upload site entry file to Blossom.".to_string());
    }

    if let Some(cb) = &progress_cb {
        cb(PublishProgress {
            uploaded: total,
            total,
            current_file: "Publishing manifest...".to_string(),
        });
    }

    let servers = blossom_server
        .map(|s| vec![s])
        .unwrap_or_else(|| vec![blossom_store::get_primary_server()]);

    // Only advertise WRITE-capable pool relays (never READ-only / specialty relays).
    let relays: Vec<String> = match get_client() {
        Some(c) => c
            .relays()
            .await
            .into_iter()
            .filter(|(_, r)| r.capabilities().has_write())
            .take(12)
            .map(|(url, _)| url.to_string())
            .collect(),
        None => Vec::new(),
    };

    let tags = build_manifest_tags(
        Some(d_tag),
        &path_hashes,
        &servers,
        title.as_deref(),
        description.as_deref(),
        source_url.as_deref(),
        &relays,
    );

    let builder = EventBuilder::new(Kind::from(KIND_NSITE_NAMED), "").tags(tags);
    let repo_relays = repo_relays_for_naddr(repo_naddr);
    let event = publish_code_event(builder, &repo_relays, QueueEventType::Nsite).await?;
    let manifest = parse_manifest(&event);
    crate::stores::code_store::cache_pages_manifest(manifest);
    let _ = blossom_store::publish_user_servers().await;

    Ok(PublishResult {
        event_id: event.id,
        path_count: path_hashes.len(),
    })
}

pub async fn fetch_pages_manifest(
    pubkey: &str,
    d_tag: Option<&str>,
) -> Result<Option<SiteManifest>, String> {
    let pk = PublicKey::from_hex(pubkey).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let mut filter = Filter::new()
        .kind(Kind::from(KIND_NSITE_NAMED))
        .author(pk);

    if let Some(d) = d_tag {
        filter = filter.identifier(d);
    }

    let events = fetch_code_events_with_db_merge(filter, &[], FetchProfile::Std)
        .await
        .map_err(|e| format!("Failed to fetch manifest: {}", e))?;

    let manifest = dedup_addressable_events(events)
        .into_iter()
        .max_by_key(|e| e.created_at)
        .map(|e| {
            let m = parse_manifest(&e);
            crate::stores::code_store::cache_pages_manifest(m.clone());
            m
        });

    Ok(manifest)
}

pub async fn fetch_root_manifest(pubkey: &str) -> Result<Option<SiteManifest>, String> {
    let pk = PublicKey::from_hex(pubkey).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let filter = Filter::new()
        .kind(Kind::from(KIND_NSITE_ROOT))
        .author(pk);

    let events = fetch_code_events_with_db_merge(filter, &[], FetchProfile::Std)
        .await
        .map_err(|e| format!("Failed to fetch root manifest: {}", e))?;

    Ok(events
        .into_iter()
        .max_by_key(|e| e.created_at)
        .map(|e| parse_manifest(&e)))
}

pub async fn fetch_all_user_pages(pubkey: &str) -> Result<Vec<SiteManifest>, String> {
    let pk = PublicKey::from_hex(pubkey).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let filter = Filter::new()
        .kind(Kind::from(KIND_NSITE_NAMED))
        .author(pk)
        .limit(50);

    let events = fetch_code_events_with_db_merge(filter, &[], FetchProfile::Std)
        .await
        .map_err(|e| format!("Failed to fetch pages: {}", e))?;

    let manifests: Vec<SiteManifest> = dedup_addressable_events(events)
        .iter()
        .map(parse_manifest)
        .collect();
    crate::stores::code_store::cache_pages_manifests(&manifests);
    Ok(manifests)
}

pub async fn fetch_recent_pages(limit: usize) -> Result<Vec<SiteManifest>, String> {
    let filter = Filter::new()
        .kind(Kind::from(KIND_NSITE_NAMED))
        .limit(limit);

    let events = fetch_code_events_with_db_merge(filter, &[], FetchProfile::Discovery)
        .await
        .map_err(|e| format!("Failed to fetch recent pages: {}", e))?;

    let manifests: Vec<SiteManifest> = dedup_addressable_events(events)
        .iter()
        .map(parse_manifest)
        .collect();
    crate::stores::code_store::cache_pages_manifests(&manifests);
    Ok(manifests)
}

pub async fn delete_pages_manifest(manifest: &SiteManifest) -> Result<(), String> {
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Cannot delete manifest.".to_string());
    }
    let pk = PublicKey::from_hex(&manifest.pubkey)
        .map_err(|e| format!("Invalid manifest pubkey: {}", e))?;

    use nostr::nips::nip09::EventDeletionRequest;
    let mut request = EventDeletionRequest::new().reason("Delete static pages manifest");
    if let Some(eid) = manifest.event_id {
        request = request.id(eid);
    }
    let kind = if let Some(ref d) = manifest.d_tag {
        let coord = Coordinate::new(Kind::from(KIND_NSITE_NAMED), pk).identifier(d);
        request = request.coordinate(coord);
        Kind::from(KIND_NSITE_NAMED)
    } else {
        Kind::from(KIND_NSITE_ROOT)
    };
    let builder = request
        .into_event_builder()
        .tag(Tag::custom("k", [kind.as_u16().to_string()]));

    let _ = publish_code_event(builder, &manifest.relays, QueueEventType::Nsite).await?;
    Ok(())
}
