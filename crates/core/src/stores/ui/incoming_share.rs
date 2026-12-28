//! Cross-platform incoming OS share staging (`PENDING_INCOMING_SHARE`) and
//! one-shot composer/destination handoff (`PENDING_SHARE_SEED`).
//!
//! Lives in `nostrblue-core` so both `main.wasm` routes (`NoteNew`, `PhotoNew`,
//! `StoryNew`, `DMs`) and deferred `wasm-split` vertical chunks (`chunk:extras`
//! for `ShareIntake`/`BlossomPage`/`WebBookmarks`, `chunk:video_live` for
//! `VideoComposerForm`) share typed state with zero upward or cross-chunk edges.

use crate::hooks::PickedFile;
use dioxus::prelude::{GlobalSignal, ReadableExt, Signal};

/// Maximum single file size accepted for Blossom / Video uploads (100 MiB).
pub const MAX_SHARE_FILE_BYTES: usize = 100 * 1024 * 1024;

/// Maximum single file size accepted for NIP-17 encrypted DM attachments (25 MiB).
pub const MAX_DM_SHARE_FILE_BYTES: usize =
    nostrblue_protocol::marmot_media::MAX_ENCRYPTED_MEDIA_BYTES;

/// Backing storage handle for a staged shared file before its bytes are loaded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SharedFileSource {
    /// Bytes already resident in memory.
    InMemory(Vec<u8>),
    /// Android app-private staged file under `cacheDir/incoming_share/<batch>/`.
    #[cfg(feature = "mobile_platform")]
    AndroidCachePath(String),
    /// Web PWA Service Worker CacheStorage key under `/__share__/<id>/file/<idx>`.
    #[cfg(feature = "web")]
    WebShareCacheKey(String),
}

/// Metadata + lazy byte source for a single file received from an OS share intent
/// or PWA `share_target`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedFileRef {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    pub size_bytes: u64,
    pub source: SharedFileSource,
    /// Non-fatal ingestion warning (e.g., exceeded size or batch limit).
    pub error: Option<String>,
}

impl SharedFileRef {
    pub fn is_image(&self) -> bool {
        self.mime_type.to_ascii_lowercase().starts_with("image/")
    }

    pub fn is_video(&self) -> bool {
        self.mime_type.to_ascii_lowercase().starts_with("video/")
    }

    pub fn is_audio(&self) -> bool {
        self.mime_type.to_ascii_lowercase().starts_with("audio/")
    }

    pub fn is_usable(&self) -> bool {
        self.error.is_none()
    }

    /// Read raw file bytes from backing storage enforcing `max_bytes`.
    pub async fn read_bytes(&self, max_bytes: usize) -> Result<Vec<u8>, String> {
        if let Some(ref err) = self.error {
            return Err(err.clone());
        }
        if self.size_bytes > max_bytes as u64 {
            return Err(format!(
                "{} exceeds {} MB limit",
                self.name,
                max_bytes / (1024 * 1024)
            ));
        }
        match &self.source {
            SharedFileSource::InMemory(bytes) => {
                if bytes.len() > max_bytes {
                    return Err(format!(
                        "{} exceeds {} MB limit",
                        self.name,
                        max_bytes / (1024 * 1024)
                    ));
                }
                Ok(bytes.clone())
            }
            #[cfg(feature = "mobile_platform")]
            SharedFileSource::AndroidCachePath(path) => {
                nostrblue_platform::android_intents::read_staged_share_file(path, max_bytes).await
            }
            #[cfg(feature = "web")]
            SharedFileSource::WebShareCacheKey(key) => {
                nostrblue_platform::web_share_target::read_share_file_bytes(key, max_bytes).await
            }
        }
    }
}

/// Where an incoming share batch originated, used to clean up temp caches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IncomingShareOrigin {
    #[cfg(feature = "mobile_platform")]
    AndroidBatch(String),
    WebShareCache(String),
    QueryParams,
}

/// Normalized incoming share payload displayed on `/share` (`ShareIntake`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncomingSharePayload {
    pub batch_id: String,
    pub origin: IncomingShareOrigin,
    pub title: Option<String>,
    pub text: Option<String>,
    pub url: Option<String>,
    pub files: Vec<SharedFileRef>,
}

impl IncomingSharePayload {
    #[cfg(feature = "mobile_platform")]
    pub fn from_android_batch(
        batch: nostrblue_platform::android_intents::AndroidIncomingShareBatch,
    ) -> Self {
        let batch_id = batch.batch_id.clone();
        let files = batch
            .files
            .into_iter()
            .map(|f| SharedFileRef {
                id: f.id,
                name: f.name,
                mime_type: f.mime_type,
                size_bytes: f.size_bytes,
                source: SharedFileSource::AndroidCachePath(f.path),
                error: f.error,
            })
            .collect();
        Self {
            batch_id: batch_id.clone(),
            origin: IncomingShareOrigin::AndroidBatch(batch_id),
            title: batch.subject,
            text: batch.text,
            url: None,
            files,
        }
    }

    pub fn from_web_batch(meta: nostrblue_platform::web_share_target::WebShareBatchMeta) -> Self {
        let batch_id = meta.id.clone();
        let files = meta
            .files
            .into_iter()
            .map(|f| {
                #[cfg(feature = "web")]
                let source = SharedFileSource::WebShareCacheKey(f.cache_key);
                #[cfg(not(feature = "web"))]
                let source = {
                    let _ = f.cache_key;
                    SharedFileSource::InMemory(Vec::new())
                };
                SharedFileRef {
                    id: f.id,
                    name: f.name,
                    mime_type: f.mime_type,
                    size_bytes: f.size_bytes,
                    source,
                    error: f.error,
                }
            })
            .collect();
        Self {
            batch_id: batch_id.clone(),
            origin: IncomingShareOrigin::WebShareCache(batch_id),
            title: meta.title,
            text: meta.text,
            url: meta.url,
            files,
        }
    }

    pub fn from_query_params(
        title: Option<String>,
        text: Option<String>,
        url: Option<String>,
    ) -> Self {
        Self {
            batch_id: "query".to_string(),
            origin: IncomingShareOrigin::QueryParams,
            title: title.filter(|s| !s.trim().is_empty()),
            text: text.filter(|s| !s.trim().is_empty()),
            url: url.filter(|s| !s.trim().is_empty()),
            files: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.title.as_deref().is_none_or(|s| s.trim().is_empty())
            && self.text.as_deref().is_none_or(|s| s.trim().is_empty())
            && self.url.as_deref().is_none_or(|s| s.trim().is_empty())
            && self.files.is_empty()
    }

    pub fn usable_files(&self) -> Vec<&SharedFileRef> {
        self.files.iter().filter(|f| f.is_usable()).collect()
    }

    /// Materialize usable files into [`PickedFile`] instances respecting `max_bytes`.
    /// Returns `(loaded_files, per_file_errors)` so a single oversized file does
    /// not discard other valid files in the batch.
    pub async fn materialize_files(&self, max_bytes: usize) -> (Vec<PickedFile>, Vec<String>) {
        let mut loaded = Vec::new();
        let mut errors = Vec::new();
        for f in &self.files {
            if !f.is_usable() {
                if let Some(ref err) = f.error {
                    errors.push(format!("{}: {err}", f.name));
                }
                continue;
            }
            match f.read_bytes(max_bytes).await {
                Ok(bytes) => loaded.push(PickedFile {
                    name: f.name.clone(),
                    bytes,
                    mime_type: f.mime_type.clone(),
                }),
                Err(err) => errors.push(err),
            }
        }
        (loaded, errors)
    }

    /// Delete any temporary OS/browser cache files backing this share batch.
    pub async fn cleanup_backing_storage(&self) {
        match &self.origin {
            #[cfg(feature = "mobile_platform")]
            IncomingShareOrigin::AndroidBatch(batch_id) => {
                nostrblue_platform::android_intents::cleanup_staged_share_batch(batch_id);
            }
            IncomingShareOrigin::WebShareCache(share_id) => {
                nostrblue_platform::web_share_target::delete_share_batch(share_id).await;
            }
            IncomingShareOrigin::QueryParams => {}
        }
    }
}

/// One-shot typed payload handed off from `/share` (`ShareIntake`) to a target
/// composer or hub route.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShareComposerSeed {
    Note {
        text: String,
        files: Vec<PickedFile>,
    },
    Photo {
        title: Option<String>,
        caption: Option<String>,
        files: Vec<PickedFile>,
    },
    Story {
        caption: Option<String>,
        file: PickedFile,
    },
    Video {
        title: Option<String>,
        description: Option<String>,
        file: PickedFile,
        portrait_hint: bool,
    },
    Blossom {
        files: Vec<PickedFile>,
    },
    WebBookmark {
        url: String,
        title: Option<String>,
        description: Option<String>,
    },
    DirectMessage {
        text: Option<String>,
        files: Vec<PickedFile>,
    },
}

/// Active incoming share batch awaiting destination choice on `/share`.
pub static PENDING_INCOMING_SHARE: GlobalSignal<Option<IncomingSharePayload>> =
    Signal::global(|| None);

/// Pending one-shot destination composer seed consumed by the target route.
pub static PENDING_SHARE_SEED: GlobalSignal<Option<ShareComposerSeed>> = Signal::global(|| None);

pub fn set_pending_incoming_share(payload: IncomingSharePayload) {
    *PENDING_INCOMING_SHARE.write() = Some(payload);
}

pub fn set_pending_share_seed(seed: ShareComposerSeed) {
    *PENDING_SHARE_SEED.write() = Some(seed);
}

pub fn clear_pending_share_seed() {
    *PENDING_SHARE_SEED.write() = None;
}

pub fn take_note_seed() -> Option<(String, Vec<PickedFile>)> {
    let matches = matches!(&*PENDING_SHARE_SEED.peek(), Some(ShareComposerSeed::Note { .. }));
    if !matches {
        return None;
    }
    match PENDING_SHARE_SEED.write().take() {
        Some(ShareComposerSeed::Note { text, files }) => Some((text, files)),
        _ => None,
    }
}

pub fn take_photo_seed() -> Option<(Option<String>, Option<String>, Vec<PickedFile>)> {
    let matches = matches!(&*PENDING_SHARE_SEED.peek(), Some(ShareComposerSeed::Photo { .. }));
    if !matches {
        return None;
    }
    match PENDING_SHARE_SEED.write().take() {
        Some(ShareComposerSeed::Photo {
            title,
            caption,
            files,
        }) => Some((title, caption, files)),
        _ => None,
    }
}

pub fn take_story_seed() -> Option<(Option<String>, PickedFile)> {
    let matches = matches!(&*PENDING_SHARE_SEED.peek(), Some(ShareComposerSeed::Story { .. }));
    if !matches {
        return None;
    }
    match PENDING_SHARE_SEED.write().take() {
        Some(ShareComposerSeed::Story { caption, file }) => Some((caption, file)),
        _ => None,
    }
}

pub fn take_video_seed() -> Option<(Option<String>, Option<String>, PickedFile, bool)> {
    let matches = matches!(&*PENDING_SHARE_SEED.peek(), Some(ShareComposerSeed::Video { .. }));
    if !matches {
        return None;
    }
    match PENDING_SHARE_SEED.write().take() {
        Some(ShareComposerSeed::Video {
            title,
            description,
            file,
            portrait_hint,
        }) => Some((title, description, file, portrait_hint)),
        _ => None,
    }
}

pub fn take_blossom_seed() -> Option<Vec<PickedFile>> {
    let matches = matches!(
        &*PENDING_SHARE_SEED.peek(),
        Some(ShareComposerSeed::Blossom { .. })
    );
    if !matches {
        return None;
    }
    match PENDING_SHARE_SEED.write().take() {
        Some(ShareComposerSeed::Blossom { files }) => Some(files),
        _ => None,
    }
}

pub fn take_web_bookmark_seed() -> Option<(String, Option<String>, Option<String>)> {
    let matches = matches!(
        &*PENDING_SHARE_SEED.peek(),
        Some(ShareComposerSeed::WebBookmark { .. })
    );
    if !matches {
        return None;
    }
    match PENDING_SHARE_SEED.write().take() {
        Some(ShareComposerSeed::WebBookmark {
            url,
            title,
            description,
        }) => Some((url, title, description)),
        _ => None,
    }
}

pub fn take_dm_seed() -> Option<(Option<String>, Vec<PickedFile>)> {
    let matches = matches!(
        &*PENDING_SHARE_SEED.peek(),
        Some(ShareComposerSeed::DirectMessage { .. })
    );
    if !matches {
        return None;
    }
    match PENDING_SHARE_SEED.write().take() {
        Some(ShareComposerSeed::DirectMessage { text, files }) => Some((text, files)),
        _ => None,
    }
}

pub fn peek_dm_seed_tracked() -> Option<(Option<String>, Vec<PickedFile>)> {
    match &*PENDING_SHARE_SEED.read() {
        Some(ShareComposerSeed::DirectMessage { text, files }) => {
            Some((text.clone(), files.clone()))
        }
        _ => None,
    }
}
