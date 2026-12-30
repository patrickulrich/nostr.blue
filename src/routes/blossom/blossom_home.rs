//! Redesigned `/blossom` Media Library & Server Manager.
//!
//! - Unified `52px` frosted header (`has_custom_mobile_header`, `max-w-6xl`)
//! - Fine-grained `Store<EntityMap<String, ()>>` multi-select + `use_set_compare` active card highlight
//! - Dioxus 0.7 `ondrop` (`evt.files()`) page-wide drag-and-drop upload
//! - Replication & `Sunset` expiry health banner with 1-click "Sync All Gaps" / "Mirror Expiring"
//! - Grid + Table views, Zoom density (`S`/`M`/`L`), Search, 9 `MediaFilter` chips, 5 `BlossomSort` modes
//! - Mobile-safe floating bulk bar (`calc(var(--mobile-nav-bottom-offset, 0px) + var(--persistent-player-offset, 0px))`)
//! - Floating `BlossomSyncQueue` progress pill

use nostrblue_protocol::CompactSortExt;
use std::collections::HashSet;

use dioxus::html::HasFileData;
use dioxus::prelude::*;
use dioxus_signals::SetCompare;
use dioxus_stores::{use_store, Store};

use super::blob_card::BlobCard;
use super::blob_detail_sheet::BlobDetailSheet;
use super::blob_table::BlobTable;
use super::import_sheet::ImportSheet;
use super::upload_sheet::UploadSheet;
use crate::components::blossom_server_manager::BlossomServerManager;
use crate::components::icons::{
    AlertTriangleIcon, CheckCircleIcon, ClockIcon, CloudIcon, DownloadIcon, FlowerIcon, GridIcon,
    LayersIcon, ListIcon, RefreshIcon, SearchIcon, TrashIcon, UploadIcon, XIcon,
};
use crate::components::PublishQueueIndicator;
use crate::hooks::{use_stale_guard, PickedFile};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::stores::entity_store::{EntityMap, EntityStoreExt};
use crate::stores::media::blossom_store::{
    self, BlossomSort, BlossomSyncJobStatus, BlossomSyncQueueStoreStoreExt, BlossomViewMode,
    BlossomZoomDensity, LocalCacheStatus, MediaFilter, MediaItem, BLOSSOM_PREFS,
    BLOSSOM_SYNC_QUEUE, LOCAL_CACHE_STATUS, MEDIA_ERROR, MEDIA_ITEMS, MEDIA_LOADING,
    REFERENCED_BLOBS,
};
use crate::stores::{
    auth_store,
    nostr_client::{self, HAS_SIGNER},
};
use crate::utils::media::mime_type_from_filename;

/// Maximum selectable items tracked in the per-key Blossom selection store.
const MAX_BLOSSOM_SELECTION_ENTRIES: usize = 65_536;

#[component]
fn SelectableBlobCard(
    item: MediaItem,
    selection: Store<EntityMap<String, ()>>,
    active_compare: SetCompare<Option<String>>,
    is_unused: bool,
    total_servers: usize,
    on_toggle_select: EventHandler<String>,
    on_inspect: EventHandler<MediaItem>,
) -> Element {
    let is_selected = selection.get_tracked(item.sha256.as_str()).is_some();
    rsx! {
        BlobCard {
            item,
            active_compare,
            is_selected,
            is_unused,
            total_servers,
            on_toggle_select,
            on_inspect,
        }
    }
}

#[component]
#[allow(clippy::too_many_arguments)]
fn BlossomTableHost(
    items: Vec<MediaItem>,
    selection: Store<EntityMap<String, ()>>,
    selection_rev: Signal<u64>,
    referenced_hashes: HashSet<String>,
    active_sha: Option<String>,
    total_servers: usize,
    on_toggle_select: EventHandler<String>,
    on_inspect: EventHandler<MediaItem>,
) -> Element {
    let _rev = *selection_rev.read();
    let selected_keys = selection.snapshot_entries();
    rsx! {
        BlobTable {
            items,
            selected_keys,
            referenced_hashes,
            active_sha,
            total_servers,
            on_toggle_select,
            on_inspect,
        }
    }
}

#[component]
#[allow(clippy::too_many_arguments)]
fn BlossomBulkActionBar(
    selection: Store<EntityMap<String, ()>>,
    selected_count: Signal<usize>,
    selection_rev: Signal<u64>,
    confirm_bulk_delete: Signal<bool>,
    bulk_deleting: Signal<bool>,
    on_mirror_selected: EventHandler<()>,
    on_bulk_delete: EventHandler<()>,
    on_clear_selection: EventHandler<()>,
) -> Element {
    let mut confirm_bulk_delete = confirm_bulk_delete;
    let count = *selected_count.read();
    if count == 0 {
        return rsx! {};
    }
    let _rev = *selection_rev.read();
    let confirming = *confirm_bulk_delete.read();
    let selected_has_refs = if confirming {
        let refs = REFERENCED_BLOBS.read();
        selection
            .snapshot_entries()
            .keys()
            .any(|sha| refs.contains(&sha.to_ascii_lowercase()))
    } else {
        false
    };
    rsx! {
        div {
            class: "fixed left-1/2 -translate-x-1/2 z-40 max-w-[95vw] rounded-2xl border border-border bg-card/95 backdrop-blur-md shadow-xl px-4 py-2.5 flex flex-wrap items-center gap-2.5",
            style: "bottom: calc(var(--mobile-nav-bottom-offset, 0px) + var(--persistent-player-offset, 0px) + 1rem);",
            span { class: "text-xs font-semibold text-foreground",
                "{count} selected"
            }
            div { class: "h-4 w-px bg-border" }
            button {
                r#type: "button",
                class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold transition cursor-pointer",
                onclick: move |_| on_mirror_selected.call(()),
                LayersIcon { class: "w-3.5 h-3.5".to_string() }
                "Mirror Selected"
            }
            if confirming {
                span { class: "text-[11px] text-amber-600 dark:text-amber-400 font-medium",
                    if selected_has_refs {
                        "Includes referenced blobs! Confirm?"
                    } else {
                        "Delete from all servers?"
                    }
                }
                button {
                    r#type: "button",
                    disabled: *bulk_deleting.read(),
                    class: "px-3 py-1.5 rounded-xl bg-destructive text-destructive-foreground text-xs font-semibold hover:opacity-90 disabled:opacity-50 cursor-pointer",
                    onclick: move |_| on_bulk_delete.call(()),
                    if *bulk_deleting.read() { "Deleting…" } else { "Yes, Delete" }
                }
            } else {
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl bg-destructive/12 text-destructive hover:bg-destructive/20 text-xs font-semibold transition cursor-pointer",
                    onclick: move |_| confirm_bulk_delete.set(true),
                    TrashIcon { class: "w-3.5 h-3.5".to_string() }
                    "Delete"
                }
            }
            button {
                r#type: "button",
                class: "px-2.5 py-1.5 rounded-xl text-xs text-muted-foreground hover:text-foreground transition cursor-pointer",
                onclick: move |_| on_clear_selection.call(()),
                "Cancel"
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PageSection {
    Library,
    Servers,
}

#[component]
pub fn BlossomPage() -> Element {
    let is_authenticated = auth_store::is_authenticated();

    let stale = use_stale_guard();
    let mut section = use_signal(|| PageSection::Library);
    let mut active_filter = use_signal(|| MediaFilter::All);
    let mut sort_mode = use_signal(|| BlossomSort::Newest);
    let mut search_query = use_signal(String::new);

    // O(1) per-key multi-select store (`EntityMap<String, ()>`) so toggling one card
    // never clones the whole selection map or re-renders unrelated cards.
    let selection = use_store(|| EntityMap::<String, ()>::new(MAX_BLOSSOM_SELECTION_ENTRIES));
    let mut selected_count = use_signal(|| 0usize);
    let mut selection_rev = use_signal(|| 0u64);

    // O(1) active inspected blob highlight via `use_set_compare`.
    let mut inspected_item = use_signal(|| None::<MediaItem>);
    let active_compare = use_set_compare(move || {
        inspected_item.read().as_ref().map(|i| i.sha256.clone())
    });

    let mut show_upload_sheet = use_signal(|| false);
    let mut dropped_files = use_signal(Vec::<PickedFile>::new);

    // Consume one-shot incoming OS share seed into the Blossom UploadSheet.
    use_effect(move || {
        if !auth_store::is_authenticated() {
            return;
        }
        if let Some(files) = crate::stores::ui::incoming_share::take_blossom_seed()
            && !files.is_empty()
        {
            dropped_files.set(files);
            show_upload_sheet.set(true);
        }
    });
    let mut show_import_sheet = use_signal(|| false);
    let mut drag_over_page = use_signal(|| false);
    let mut bulk_deleting = use_signal(|| false);
    let mut confirm_bulk_delete = use_signal(|| false);
    let mut initial_load_triggered = use_signal(|| false);

    // Hydrate servers, media inventory, and local cache on signer + user-relay readiness.
    use_effect(move || {
        if !auth_store::is_authenticated() {
            if *initial_load_triggered.peek() {
                initial_load_triggered.set(false);
            }
            return;
        }
        if *initial_load_triggered.peek() {
            return;
        }
        let client_ready = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *HAS_SIGNER.read();
        let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        if !client_ready || !has_signer || !relays_applied {
            return;
        }
        initial_load_triggered.set(true);
        let req = stale.bump();
        spawn(async move {
            let _ = blossom_store::fetch_user_servers().await;
            if stale.is_stale(req) {
                return;
            }
            let _ = blossom_store::probe_local_blossom_cache().await;
            let _ = blossom_store::list_files().await;
        });
    });

    if !is_authenticated {
        return rsx! {
            div { class: "min-h-screen bg-background",
                header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                    div { class: "h-[52px] px-3 sm:px-4 flex items-center justify-between gap-2.5",
                        div { class: "flex items-center gap-2.5 min-w-0",
                            div { class: "lg:hidden shrink-0",
                                MobileMenuAvatarTrigger {}
                            }
                            FlowerIcon { class: "w-5 h-5 text-primary shrink-0".to_string() }
                            h1 { class: "text-base font-bold text-foreground truncate", "Blossom" }
                        }
                        div { class: "lg:hidden shrink-0",
                            PublishQueueIndicator {}
                        }
                    }
                }
                div { class: "flex flex-col items-center justify-center min-h-[60vh] p-8 text-center space-y-3",
                    div { class: "w-16 h-16 rounded-2xl bg-primary/10 border border-primary/20 flex items-center justify-center text-primary",
                        FlowerIcon { class: "w-8 h-8".to_string() }
                    }
                    h2 { class: "text-xl font-semibold text-foreground", "Sign in to manage your Blossom media" }
                    p { class: "text-sm text-muted-foreground max-w-md",
                        "Upload, inspect, mirror, and verify content-addressed media across your decentralized Blossom servers (BUD-01 through BUD-13)."
                    }
                }
            }
        };
    }

    let prefs = BLOSSOM_PREFS.read().clone();
    let media_items = MEDIA_ITEMS.read().clone();
    let referenced_hashes = REFERENCED_BLOBS.read().clone();
    let loading = *MEDIA_LOADING.read();
    let error = MEDIA_ERROR.read().clone();
    let servers = blossom_store::get_servers();
    let total_servers = servers.len();
    let total_storage = blossom_store::get_total_storage();
    let local_cache_available = *LOCAL_CACHE_STATUS.read() == LocalCacheStatus::Available
        && prefs.use_local_blossom_cache;

    let gap_count = if total_servers > 1 {
        media_items
            .iter()
            .filter(|i| !i.is_encrypted && !blossom_store::is_fully_mirrored(i))
            .count()
    } else {
        0
    };
    let expiring_count = media_items.iter().filter(|i| i.has_sunset()).count();

    // Filter + Search + Sort
    let q = search_query.read().trim().to_ascii_lowercase();
    let cur_filter = *active_filter.read();
    let cur_sort = *sort_mode.read();

    let mut filtered_items: Vec<MediaItem> = media_items
        .iter()
        .filter(|item| cur_filter.matches_item(item, &referenced_hashes))
        .filter(|item| {
            q.is_empty()
                || item.sha256.to_ascii_lowercase().contains(&q)
                || item.mime_type.to_ascii_lowercase().contains(&q)
                || item.url.to_ascii_lowercase().contains(&q)
        })
        .cloned()
        .collect();

    match cur_sort {
        BlossomSort::Newest => filtered_items.sort_compact_by_key(|i| std::cmp::Reverse(i.uploaded)),
        BlossomSort::Largest => filtered_items.sort_compact_by_key(|i| std::cmp::Reverse(i.size)),
        BlossomSort::MostReplicated => {
            filtered_items.sort_compact_by_key(|i| std::cmp::Reverse(i.present_server_count()));
        }
        BlossomSort::GapsFirst => {
            filtered_items.sort_compact_by_key(|i| (i.present_server_count(), std::cmp::Reverse(i.uploaded)));
        }
        BlossomSort::ExpiringSoon => {
            filtered_items.sort_compact_by_key(|i| match i.earliest_sunset_timestamp() {
                Some(ts) => (0u8, ts, std::cmp::Reverse(i.uploaded)),
                None if i.has_sunset() => (1u8, i64::MAX, std::cmp::Reverse(i.uploaded)),
                None => (2u8, i64::MAX, std::cmp::Reverse(i.uploaded)),
            });
        }
    }

    let handle_refresh = move |_| {
        let req = stale.bump();
        spawn(async move {
            let _ = blossom_store::fetch_user_servers().await;
            if stale.is_stale(req) {
                return;
            }
            if let Err(e) = blossom_store::list_files().await {
                log::error!("Failed to refresh Blossom library: {e}");
            }
        });
    };

    let handle_toggle_select = move |sha: String| {
        if selection.remove_entry(&sha).is_some() {
            selected_count.with_mut(|c| *c = c.saturating_sub(1));
        } else if selection.insert_entry(sha, ()) {
            selected_count.with_mut(|c| *c = c.saturating_add(1));
        }
        selection_rev.with_mut(|r| *r = r.wrapping_add(1));
        confirm_bulk_delete.set(false);
    };

    let visible_shas: Vec<String> = filtered_items.iter().map(|i| i.sha256.clone()).collect();
    let handle_select_visible = move |_| {
        let mut added = 0usize;
        for sha in &visible_shas {
            if selection.insert_entry(sha.clone(), ()) {
                added += 1;
            }
        }
        if added > 0 {
            selected_count.with_mut(|c| *c = c.saturating_add(added));
            selection_rev.with_mut(|r| *r = r.wrapping_add(1));
        }
    };

    let handle_clear_selection = move |()| {
        selection.clear_entries();
        selected_count.set(0);
        selection_rev.with_mut(|r| *r = r.wrapping_add(1));
        confirm_bulk_delete.set(false);
    };

    let handle_mirror_selected = move |()| {
        let selected: HashSet<String> = selection.snapshot_entries().into_keys().collect();
        let all_items = MEDIA_ITEMS.peek().clone();
        let srvs = blossom_store::get_servers();
        for item in all_items
            .into_iter()
            .filter(|i| !i.is_encrypted && selected.contains(&i.sha256))
        {
            for srv in &srvs {
                let trimmed = srv.trim_end_matches('/');
                let present = item.presence.iter().any(|p| {
                    p.server.eq_ignore_ascii_case(trimmed)
                        && matches!(p.state, blossom_store::BlobPresenceState::Present { .. })
                });
                if !present {
                    if item.is_hls_playlist() && !item.hls_segments.is_empty() {
                        blossom_store::enqueue_mirror_hls_bundle(&item, trimmed);
                    } else {
                        blossom_store::enqueue_mirror_blob(item.clone(), trimmed.to_string());
                    }
                }
            }
        }
        selection.clear_entries();
        selected_count.set(0);
        selection_rev.with_mut(|r| *r = r.wrapping_add(1));
    };

    let handle_bulk_delete = move |()| {
        if *bulk_deleting.peek() {
            return;
        }
        let hashes: Vec<String> = selection.snapshot_entries().into_keys().collect();
        if hashes.is_empty() {
            return;
        }
        bulk_deleting.set(true);
        spawn(async move {
            match blossom_store::delete_files(&hashes).await {
                Ok(_) => {
                    selection.clear_entries();
                    selected_count.set(0);
                    selection_rev.with_mut(|r| *r = r.wrapping_add(1));
                    confirm_bulk_delete.set(false);
                }
                Err(e) => {
                    *MEDIA_ERROR.write() = Some(format!("Failed to delete selected files: {e}"));
                }
            }
            bulk_deleting.set(false);
        });
    };

    let grid_cols_cls = match prefs.zoom_density {
        BlossomZoomDensity::Small => "grid-cols-3 sm:grid-cols-4 md:grid-cols-5 lg:grid-cols-6 gap-2.5",
        BlossomZoomDensity::Medium => "grid-cols-2 sm:grid-cols-3 md:grid-cols-4 gap-3.5",
        BlossomZoomDensity::Large => "grid-cols-1 sm:grid-cols-2 md:grid-cols-3 gap-4",
    };

    // Sync queue pill status
    let sync_store = BLOSSOM_SYNC_QUEUE.resolve();
    let sync_jobs = sync_store.jobs().read().clone();
    let sync_running = *sync_store.running().read();
    let sync_done = sync_jobs
        .iter()
        .filter(|j| matches!(j.status, BlossomSyncJobStatus::Done))
        .count();
    let sync_failed = sync_jobs
        .iter()
        .filter(|j| matches!(j.status, BlossomSyncJobStatus::Failed(_)))
        .count();

    rsx! {
        div {
            class: "min-h-screen bg-background pb-28",
            ondragover: move |evt| {
                evt.prevent_default();
                drag_over_page.set(true);
            },
            ondragleave: move |_| drag_over_page.set(false),
            ondrop: move |evt: Event<DragData>| async move {
                evt.prevent_default();
                drag_over_page.set(false);
                let files = evt.files();
                let mut picked = Vec::new();
                for file in files {
                    let name = file.name();
                    if let Ok(bytes) = file.read_bytes().await {
                        let mime = file
                            .content_type()
                            .filter(|m| !m.is_empty())
                            .unwrap_or_else(|| mime_type_from_filename(&name).to_string());
                        picked.push(PickedFile {
                            name,
                            bytes: bytes.to_vec(),
                            mime_type: mime,
                        });
                    }
                }
                if !picked.is_empty() {
                    dropped_files.set(picked);
                    show_upload_sheet.set(true);
                }
            },

            // Unified 52px frosted sticky header
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "h-[52px] px-3 sm:px-4 flex items-center justify-between gap-2.5",
                    div { class: "flex items-center gap-2 min-w-0",
                        div { class: "lg:hidden shrink-0",
                            MobileMenuAvatarTrigger {}
                        }
                        FlowerIcon { class: "w-5 h-5 text-primary shrink-0".to_string() }
                        h1 { class: "text-base font-bold text-foreground truncate", "Blossom" }
                        div { class: "hidden sm:inline-flex items-center p-0.5 rounded-lg bg-muted/70 border border-border ml-2",
                            button {
                                r#type: "button",
                                class: if *section.read() == PageSection::Library {
                                    "px-2.5 py-1 rounded-md bg-background text-foreground shadow-xs text-xs font-semibold cursor-pointer"
                                } else {
                                    "px-2.5 py-1 rounded-md text-muted-foreground hover:text-foreground text-xs font-medium cursor-pointer"
                                },
                                onclick: move |_| section.set(PageSection::Library),
                                "Library"
                            }
                            button {
                                r#type: "button",
                                class: if *section.read() == PageSection::Servers {
                                    "px-2.5 py-1 rounded-md bg-background text-foreground shadow-xs text-xs font-semibold cursor-pointer"
                                } else {
                                    "px-2.5 py-1 rounded-md text-muted-foreground hover:text-foreground text-xs font-medium cursor-pointer"
                                },
                                onclick: move |_| section.set(PageSection::Servers),
                                "Servers ({total_servers})"
                            }
                        }
                    }

                    div { class: "flex items-center gap-1.5 shrink-0",
                        button {
                            r#type: "button",
                            title: "Import BUD-10 URI or external server",
                            class: "inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                            onclick: move |_| show_import_sheet.set(true),
                            DownloadIcon { class: "w-3.5 h-3.5".to_string() }
                            span { class: "hidden sm:inline", "Import" }
                        }
                        button {
                            r#type: "button",
                            title: "Refresh media inventory",
                            disabled: loading,
                            class: "p-2 rounded-xl border border-border bg-background hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50",
                            onclick: handle_refresh,
                            RefreshIcon {
                                class: if loading {
                                    "w-4 h-4 animate-spin".to_string()
                                } else {
                                    "w-4 h-4".to_string()
                                },
                            }
                        }
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold transition cursor-pointer",
                            onclick: move |_| {
                                dropped_files.set(Vec::new());
                                show_upload_sheet.set(true);
                            },
                            UploadIcon { class: "w-3.5 h-3.5".to_string() }
                            span { class: "hidden sm:inline", "Upload" }
                        }
                        div { class: "lg:hidden shrink-0",
                            PublishQueueIndicator {}
                        }
                    }
                }
            }

            // Main container
            div { class: "max-w-6xl mx-auto px-4 pt-4 space-y-4",
                // Mobile section switcher
                div { class: "sm:hidden grid grid-cols-2 gap-1.5 p-1 rounded-xl bg-muted/60 border border-border",
                    button {
                        r#type: "button",
                        class: if *section.read() == PageSection::Library {
                            "py-1.5 rounded-lg bg-background text-foreground shadow-xs text-xs font-semibold"
                        } else {
                            "py-1.5 rounded-lg text-muted-foreground text-xs font-medium"
                        },
                        onclick: move |_| section.set(PageSection::Library),
                        "Library ({media_items.len()})"
                    }
                    button {
                        r#type: "button",
                        class: if *section.read() == PageSection::Servers {
                            "py-1.5 rounded-lg bg-background text-foreground shadow-xs text-xs font-semibold"
                        } else {
                            "py-1.5 rounded-lg text-muted-foreground text-xs font-medium"
                        },
                        onclick: move |_| section.set(PageSection::Servers),
                        "Servers ({total_servers})"
                    }
                }

                // Drag-drop hint banner when hovering files over the page
                if *drag_over_page.read() {
                    div { class: "p-4 rounded-2xl border-2 border-dashed border-primary bg-primary/10 text-primary text-sm font-semibold text-center",
                        "Drop files anywhere to upload to Blossom"
                    }
                }

                if let Some(err) = error {
                    div { class: "p-3.5 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-xs flex items-center justify-between gap-2",
                        div { class: "flex items-center gap-2",
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { "{err}" }
                        }
                        button {
                            r#type: "button",
                            class: "text-destructive/80 hover:text-destructive cursor-pointer",
                            onclick: move |_| *MEDIA_ERROR.write() = None,
                            XIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                }

                if *section.read() == PageSection::Servers {
                    div { class: "rounded-2xl border border-border bg-card p-5 shadow-xs space-y-4",
                        div {
                            h2 { class: "text-base font-semibold text-foreground", "Blossom Server Fleet" }
                            p { class: "text-xs text-muted-foreground mt-0.5",
                                "Reorder priority for BUD-03 failover, probe real BUD-01 OPTIONS capabilities, designate a BUD-05 processor, and sync your kind 10063 list."
                            }
                        }
                        BlossomServerManager {
                            compact: false,
                            show_publish: true,
                            show_local_cache_card: true,
                        }
                    }
                } else {
                    // Storage & Replication Health Banner
                    div { class: "rounded-2xl border border-border bg-card p-4 shadow-xs flex flex-wrap items-center justify-between gap-3",
                        div { class: "flex flex-wrap items-center gap-4",
                            div {
                                p { class: "text-[11px] uppercase tracking-wider text-muted-foreground font-semibold", "Deduplicated Storage" }
                                p { class: "text-lg font-bold text-foreground",
                                    "{blossom_store::format_bytes(total_storage)}"
                                    span { class: "text-xs font-normal text-muted-foreground ml-1.5",
                                        "· {media_items.len()} blob(s) across {total_servers} server(s)"
                                    }
                                }
                            }
                            if local_cache_available {
                                span { class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-emerald-500/12 border border-emerald-500/25 text-emerald-700 dark:text-emerald-300 text-xs font-medium",
                                    CloudIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Local Cache Active"
                                }
                            }
                        }
                        div { class: "flex flex-wrap items-center gap-2",
                            if expiring_count > 0 {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl bg-amber-500/15 hover:bg-amber-500/25 border border-amber-500/30 text-amber-700 dark:text-amber-300 text-xs font-semibold transition cursor-pointer",
                                    onclick: move |_| {
                                        let _ = blossom_store::enqueue_mirror_expiring();
                                    },
                                    ClockIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Mirror {expiring_count} Expiring"
                                }
                            }
                            if gap_count > 0 {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl bg-primary/12 hover:bg-primary/20 text-primary text-xs font-semibold transition cursor-pointer",
                                    onclick: move |_| {
                                        let _ = blossom_store::enqueue_sync_all_gaps();
                                    },
                                    LayersIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Sync All Gaps ({gap_count})"
                                }
                            } else if total_servers > 1 && !media_items.is_empty() {
                                span { class: "inline-flex items-center gap-1 text-xs font-medium text-emerald-600 dark:text-emerald-400",
                                    CheckCircleIcon { class: "w-4 h-4".to_string() }
                                    "Fully Replicated"
                                }
                            }
                        }
                    }

                    // Filter & View Controls Bar
                    div { class: "space-y-2.5",
                        div { class: "flex flex-wrap items-center gap-2",
                            // Search
                            div { class: "relative flex-1 min-w-[200px]",
                                SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                                input {
                                    r#type: "text",
                                    class: "w-full pl-9 pr-3 py-2 rounded-xl border border-border bg-card text-xs text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                    placeholder: "Search by SHA-256, MIME type, or server host…",
                                    value: "{search_query}",
                                    oninput: move |e| search_query.set(e.value()),
                                }
                            }

                            // Sort dropdown
                            select {
                                class: "px-3 py-2 rounded-xl border border-border bg-card text-xs text-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                aria_label: "Sort media",
                                onchange: move |e| {
                                    let next = match e.value().as_str() {
                                        "largest" => BlossomSort::Largest,
                                        "most_replicated" => BlossomSort::MostReplicated,
                                        "gaps_first" => BlossomSort::GapsFirst,
                                        "expiring_soon" => BlossomSort::ExpiringSoon,
                                        _ => BlossomSort::Newest,
                                    };
                                    sort_mode.set(next);
                                },
                                option { value: "newest", selected: cur_sort == BlossomSort::Newest, "Sort: Newest" }
                                option { value: "largest", selected: cur_sort == BlossomSort::Largest, "Sort: Largest" }
                                option { value: "most_replicated", selected: cur_sort == BlossomSort::MostReplicated, "Sort: Most Replicated" }
                                option { value: "gaps_first", selected: cur_sort == BlossomSort::GapsFirst, "Sort: Sync Gaps First" }
                                option { value: "expiring_soon", selected: cur_sort == BlossomSort::ExpiringSoon, "Sort: Expiring Soon" }
                            }

                            // Grid / Table toggle (persisted in BLOSSOM_PREFS)
                            div { class: "inline-flex items-center p-0.5 rounded-xl bg-muted/60 border border-border",
                                {
                                    let p_grid = prefs.clone();
                                    let p_tbl = prefs.clone();
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            title: "Grid view",
                                            class: if prefs.view_mode == BlossomViewMode::Grid {
                                                "p-1.5 rounded-lg bg-background text-foreground shadow-xs cursor-pointer"
                                            } else {
                                                "p-1.5 rounded-lg text-muted-foreground hover:text-foreground cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                let mut next = p_grid.clone();
                                                next.view_mode = BlossomViewMode::Grid;
                                                spawn(async move { blossom_store::update_blossom_prefs(next).await; });
                                            },
                                            GridIcon { class: "w-4 h-4".to_string() }
                                        }
                                        button {
                                            r#type: "button",
                                            title: "Table view",
                                            class: if prefs.view_mode == BlossomViewMode::Table {
                                                "p-1.5 rounded-lg bg-background text-foreground shadow-xs cursor-pointer"
                                            } else {
                                                "p-1.5 rounded-lg text-muted-foreground hover:text-foreground cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                let mut next = p_tbl.clone();
                                                next.view_mode = BlossomViewMode::Table;
                                                spawn(async move { blossom_store::update_blossom_prefs(next).await; });
                                            },
                                            ListIcon { class: "w-4 h-4".to_string() }
                                        }
                                    }
                                }
                            }

                            // Density selector (Grid mode only)
                            if prefs.view_mode == BlossomViewMode::Grid {
                                div { class: "hidden md:inline-flex items-center p-0.5 rounded-xl bg-muted/60 border border-border text-[11px]",
                                    for (density, lbl) in [
                                        (BlossomZoomDensity::Small, "S"),
                                        (BlossomZoomDensity::Medium, "M"),
                                        (BlossomZoomDensity::Large, "L"),
                                    ] {
                                        {
                                            let p_next = prefs.clone();
                                            let active = prefs.zoom_density == density;
                                            rsx! {
                                                button {
                                                    key: "{lbl}",
                                                    r#type: "button",
                                                    class: if active {
                                                        "px-2 py-1 rounded-lg bg-background text-foreground font-semibold shadow-xs cursor-pointer"
                                                    } else {
                                                        "px-2 py-1 rounded-lg text-muted-foreground hover:text-foreground cursor-pointer"
                                                    },
                                                    onclick: move |_| {
                                                        let mut next = p_next.clone();
                                                        next.zoom_density = density;
                                                        spawn(async move { blossom_store::update_blossom_prefs(next).await; });
                                                    },
                                                    "{lbl}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // Filter pills
                        div { class: "flex items-center gap-1.5 overflow-x-auto scrollbar-none pb-1",
                            for f in [
                                MediaFilter::All,
                                MediaFilter::Images,
                                MediaFilter::Videos,
                                MediaFilter::Hls,
                                MediaFilter::Audio,
                                MediaFilter::Files,
                                MediaFilter::Unused,
                                MediaFilter::Expiring,
                                MediaFilter::Encrypted,
                            ] {
                                {
                                    let active = cur_filter == f;
                                    let count = media_items
                                        .iter()
                                        .filter(|i| f.matches_item(i, &referenced_hashes))
                                        .count();
                                    rsx! {
                                        button {
                                            key: "{f:?}",
                                            r#type: "button",
                                            class: if active {
                                                "shrink-0 inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-primary text-primary-foreground text-xs font-semibold transition cursor-pointer"
                                            } else {
                                                "shrink-0 inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full border border-border bg-card hover:bg-accent text-foreground text-xs font-medium transition cursor-pointer"
                                            },
                                            onclick: move |_| active_filter.set(f),
                                            "{f.label()}"
                                            span {
                                                class: if active {
                                                    "text-[10px] px-1.5 py-0.2 rounded-full bg-white/20"
                                                } else {
                                                    "text-[10px] px-1.5 py-0.2 rounded-full bg-muted text-muted-foreground"
                                                },
                                                "{count}"
                                            }
                                        }
                                    }
                                }
                            }
                            if !filtered_items.is_empty() {
                                button {
                                    r#type: "button",
                                    class: "ml-auto shrink-0 text-xs font-medium text-primary hover:underline px-2 cursor-pointer",
                                    onclick: handle_select_visible,
                                    "Select visible"
                                }
                            }
                        }
                    }

                    // Library content
                    if loading && media_items.is_empty() {
                        div { class: "grid {grid_cols_cls}",
                            for idx in 0..8 {
                                div { key: "sk-{idx}", class: "aspect-square rounded-xl bg-muted animate-pulse" }
                            }
                        }
                    } else if filtered_items.is_empty() {
                        div { class: "rounded-2xl border border-border bg-card py-16 px-6 text-center space-y-3",
                            div { class: "w-14 h-14 mx-auto rounded-2xl bg-muted flex items-center justify-center text-muted-foreground",
                                CloudIcon { class: "w-7 h-7".to_string() }
                            }
                            h3 { class: "text-base font-semibold text-foreground",
                                if media_items.is_empty() {
                                    "Your Blossom library is empty"
                                } else {
                                    "No blobs match this filter"
                                }
                            }
                            p { class: "text-xs text-muted-foreground max-w-sm mx-auto",
                                if media_items.is_empty() {
                                    "Drop files anywhere on this page, upload directly, or import from a BUD-10 URI or external Blossom server."
                                } else {
                                    "Try clearing your search query or switching to All."
                                }
                            }
                            div { class: "flex justify-center gap-2 pt-1",
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold transition cursor-pointer",
                                    onclick: move |_| show_upload_sheet.set(true),
                                    UploadIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Upload Media"
                                }
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground transition cursor-pointer",
                                    onclick: move |_| show_import_sheet.set(true),
                                    DownloadIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Import URI / Server"
                                }
                            }
                        }
                    } else if prefs.view_mode == BlossomViewMode::Table {
                        BlossomTableHost {
                            items: filtered_items.clone(),
                            selection,
                            selection_rev,
                            referenced_hashes: referenced_hashes.clone(),
                            active_sha: inspected_item.read().as_ref().map(|i| i.sha256.clone()),
                            total_servers,
                            on_toggle_select: handle_toggle_select,
                            on_inspect: move |item: MediaItem| inspected_item.set(Some(item)),
                        }
                    } else {
                        div { class: "grid {grid_cols_cls}",
                            for item in filtered_items.iter() {
                                {
                                    let is_unused = !referenced_hashes.contains(&item.sha256.to_ascii_lowercase());
                                    rsx! {
                                        SelectableBlobCard {
                                            key: "{item.sha256}",
                                            item: item.clone(),
                                            selection,
                                            active_compare,
                                            is_unused,
                                            total_servers,
                                            on_toggle_select: handle_toggle_select,
                                            on_inspect: move |it: MediaItem| inspected_item.set(Some(it)),
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Mobile-safe sticky Bulk Action Bar (isolated so toggling selection
            // never forces BlossomPage or unrelated BlobCards to re-render)
            BlossomBulkActionBar {
                selection,
                selected_count,
                selection_rev,
                confirm_bulk_delete,
                bulk_deleting,
                on_mirror_selected: handle_mirror_selected,
                on_bulk_delete: handle_bulk_delete,
                on_clear_selection: handle_clear_selection,
            }

            // Floating BlossomSyncQueue Progress Pill
            if !sync_jobs.is_empty() {
                div {
                    class: "fixed right-4 z-40 rounded-2xl border border-border bg-card/95 backdrop-blur-md shadow-lg px-3.5 py-2.5 text-xs flex items-center gap-3 max-w-xs",
                    style: "bottom: calc(var(--mobile-nav-bottom-offset, 0px) + var(--persistent-player-offset, 0px) + 1rem);",
                    RefreshIcon {
                        class: if sync_running {
                            "w-4 h-4 text-primary animate-spin shrink-0".to_string()
                        } else {
                            "w-4 h-4 text-emerald-500 shrink-0".to_string()
                        },
                    }
                    div { class: "min-w-0",
                        p { class: "font-semibold text-foreground truncate",
                            if sync_running {
                                "Mirroring {sync_done}/{sync_jobs.len()}"
                            } else {
                                "Sync finished ({sync_done} ok, {sync_failed} failed)"
                            }
                        }
                    }
                    if sync_running {
                        button {
                            r#type: "button",
                            class: "text-destructive hover:underline font-medium shrink-0 cursor-pointer",
                            onclick: move |_| blossom_store::cancel_sync_queue(),
                            "Stop"
                        }
                    } else {
                        button {
                            r#type: "button",
                            aria_label: "Dismiss sync status",
                            class: "text-muted-foreground hover:text-foreground shrink-0 cursor-pointer",
                            onclick: move |_| blossom_store::clear_finished_sync_jobs(),
                            XIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }
                }
            }

            // Slide-over Blob Detail Sheet
            if let Some(item) = inspected_item.read().clone() {
                BlobDetailSheet {
                    item,
                    on_close: move |_| inspected_item.set(None),
                    on_deleted: move |sha: String| {
                        if selection.remove_entry(&sha).is_some() {
                            selected_count.with_mut(|c| *c = c.saturating_sub(1));
                            selection_rev.with_mut(|r| *r = r.wrapping_add(1));
                        }
                        inspected_item.set(None);
                    },
                }
            }

            // Multi-file Upload Sheet
            if *show_upload_sheet.read() {
                UploadSheet {
                    initial_files: dropped_files.read().clone(),
                    on_close: move |_| {
                        show_upload_sheet.set(false);
                        dropped_files.set(Vec::new());
                    },
                    on_complete: move |_| {
                        spawn(async move {
                            let _ = blossom_store::list_files().await;
                        });
                    },
                }
            }

            // BUD-10 URI & External Server Import Sheet
            if *show_import_sheet.read() {
                ImportSheet {
                    on_close: move |_| show_import_sheet.set(false),
                    on_imported: move |_| {
                        spawn(async move {
                            let _ = blossom_store::list_files().await;
                        });
                    },
                }
            }
        }
    }
}
