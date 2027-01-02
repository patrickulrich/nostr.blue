//! Slide-over Blob Detail Sheet for `/blossom`.
//!
//! Covers:
//! - Full preview (ResilientImage, `<video>` / HLS `.m3u8`, `<audio>`, Encrypted lock notice)
//! - Copy Primary URL, Copy BUD-10 `blossom:` URI, Copy SHA-256, Verified Download (BUD-07)
//! - "Post to Nostr" handoff (registers full NIP-92 `imeta` + opens `Route::NoteNew`)
//! - Per-server Presence Matrix with BUD-01 `Sunset` display, 1-click "Mirror Here"
//!   (or "Mirror HLS Bundle" for `.m3u8`), and per-server delete
//! - BUD-08 `nip94` + BUD-02 `magnet`/`infohash`/`ipfs` inspector
//! - "Where Is This Used?" local Nostr DB reference inspector + deletion safety guard
//! - BUD-09 dual abuse report (`PUT /report` + `kind 1984`)

use dioxus::prelude::*;
use nostr::nips::nip56::Report;

use crate::components::blossom_library_picker::register_media_item_imeta;
use crate::components::icons::{
    AlertTriangleIcon, CheckCircleIcon, ClockIcon, CopyIcon, DownloadIcon, ExternalLinkIcon,
    FileIcon, FlagIcon, LayersIcon, LinkIcon, LockIcon, PenSquareIcon, RefreshIcon, TrashIcon,
    XIcon,
};
use crate::components::{
    ResilientImage, Sheet, SheetContent, SheetHeader, SheetSide, SheetTitle,
};
use crate::hooks::use_stale_guard;
use crate::routes::Route;
use crate::stores::media::blossom_store::{
    self, BlobPresenceState, BlobReference, MediaItem, MEDIA_ITEMS,
};
use crate::utils::format::display_server_url;

#[component]
pub fn BlobDetailSheet(
    item: MediaItem,
    on_close: EventHandler<()>,
    on_deleted: EventHandler<String>,
) -> Element {
    let nav = navigator();
    let stale = use_stale_guard();

    // Keep live copy synchronized with MEDIA_ITEMS updates (e.g. after mirroring or per-server delete).
    let live_item = MEDIA_ITEMS
        .read()
        .iter()
        .find(|i| i.sha256.eq_ignore_ascii_case(&item.sha256))
        .cloned()
        .unwrap_or(item);

    let mut references = use_signal(Vec::<BlobReference>::new);
    let mut refs_loading = use_signal(|| true);
    let mut copy_feedback = use_signal(|| None::<String>);
    let mut action_feedback = use_signal(|| None::<Result<String, String>>);
    let mut downloading = use_signal(|| false);
    let mut confirm_delete_all = use_signal(|| false);
    let mut deleting = use_signal(|| false);
    let mut show_report = use_signal(|| false);
    let mut report_reason = use_signal(|| Report::Spam);
    let mut report_comment = use_signal(String::new);
    let mut reporting = use_signal(|| false);

    let sha_for_refs = live_item.sha256.clone();
    use_effect(use_reactive!(|sha_for_refs| {
        let req = stale.bump();
        let sha = sha_for_refs.clone();
        refs_loading.set(true);
        spawn(async move {
            let found = blossom_store::find_blob_references(&sha).await;
            if !stale.is_stale(req) {
                references.set(found);
                refs_loading.set(false);
            }
        });
    }));

    let is_image = live_item.mime_type.starts_with("image/");
    let is_hls = live_item.is_hls_playlist();
    let is_video = live_item.mime_type.starts_with("video/") || is_hls;
    let is_audio = live_item.mime_type.starts_with("audio/");
    let safe_raw_url = crate::utils::validation::safe_external_href(&live_item.url);
    let author_pk = crate::stores::auth_store::get_pubkey();
    let blossom_uri = blossom_store::build_blossom_uri(&live_item, author_pk.as_deref())
        .unwrap_or_else(|| format!("blossom:{}", live_item.sha256));
    let servers = blossom_store::get_servers();
    let refs_list = references.read().clone();
    let has_refs = !refs_list.is_empty();

    let copy_text = move |label: &'static str, text: String| {
        spawn(async move {
            if crate::platform::clipboard::copy_to_clipboard(&text)
                .await
                .is_ok()
            {
                copy_feedback.set(Some(format!("{label} copied")));
                crate::platform::timer::sleep_ms(2000).await;
                copy_feedback.set(None);
            }
        });
    };

    let item_for_download = live_item.clone();
    let handle_download = move |_| {
        if *downloading.peek() {
            return;
        }
        let target = item_for_download.clone();
        downloading.set(true);
        action_feedback.set(None);
        spawn(async move {
            match blossom_store::download_blob_with_payment(&target.url, &target.sha256).await {
                Ok(bytes) => {
                    let ext = blossom_store::extension_for_mime(&target.mime_type).unwrap_or("bin");
                    let filename = format!("{}.{ext}", &target.sha256[..12.min(target.sha256.len())]);
                    match crate::platform::download::save_bytes(&filename, &bytes, &target.mime_type) {
                        Ok(()) => action_feedback.set(Some(Ok(format!(
                            "Verified SHA-256 and saved {filename}"
                        )))),
                        Err(e) => action_feedback.set(Some(Err(e))),
                    }
                }
                Err(e) => action_feedback.set(Some(Err(e))),
            }
            downloading.set(false);
        });
    };

    let item_for_post = live_item.clone();
    let handle_post_to_nostr = move |_| {
        register_media_item_imeta(&item_for_post);
        let url = item_for_post.url.clone();
        on_close.call(());
        nav.push(Route::NoteNew { quote: Some(url) });
    };

    let sha_delete_all = live_item.sha256.clone();
    let handle_delete_all = move |_| {
        if *deleting.peek() {
            return;
        }
        let sha = sha_delete_all.clone();
        deleting.set(true);
        action_feedback.set(None);
        spawn(async move {
            match blossom_store::delete_file(&sha).await {
                Ok(()) => {
                    on_deleted.call(sha);
                    on_close.call(());
                }
                Err(e) => {
                    action_feedback.set(Some(Err(e)));
                    deleting.set(false);
                }
            }
        });
    };

    let sha_report = live_item.sha256.clone();
    let presence_for_report = live_item.presence.clone();
    let handle_submit_report = move |_| {
        if *reporting.peek() {
            return;
        }
        let sha = sha_report.clone();
        let reason = report_reason.read().clone();
        let comment = report_comment.read().trim().to_string();
        let target_servers: Vec<String> = presence_for_report
            .iter()
            .filter(|p| matches!(p.state, BlobPresenceState::Present { .. }))
            .map(|p| p.server.clone())
            .collect();
        reporting.set(true);
        action_feedback.set(None);
        spawn(async move {
            match blossom_store::report_blob_dual(&sha, reason, &comment, &target_servers, None, None).await {
                Ok(ok_count) => {
                    action_feedback.set(Some(Ok(format!(
                        "Submitted BUD-09 report to {ok_count} server(s) and queued kind 1984."
                    ))));
                    show_report.set(false);
                    report_comment.set(String::new());
                }
                Err(e) => action_feedback.set(Some(Err(e))),
            }
            reporting.set(false);
        });
    };

    rsx! {
        Sheet {
            open: Some(true),
            on_open_change: move |open: bool| {
                if !open {
                    on_close.call(());
                }
            },
            SheetContent {
                side: SheetSide::Right,
                class: "w-full sm:max-w-lg bg-card border-l border-border p-0 flex flex-col max-h-screen".to_string(),
                SheetHeader { class: "px-5 py-4 border-b border-border flex flex-row items-center justify-between gap-2".to_string(),
                    div { class: "min-w-0",
                        SheetTitle { class: "text-base font-semibold text-foreground".to_string(),
                            "Blob Inspector"
                        }
                        p { class: "text-[11px] text-muted-foreground font-mono truncate",
                            "{live_item.mime_type} · {blossom_store::format_bytes(live_item.size)}"
                        }
                    }
                    button {
                        r#type: "button",
                        aria_label: "Close inspector",
                        class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer shrink-0",
                        onclick: move |_| on_close.call(()),
                        XIcon { class: "w-4 h-4".to_string() }
                    }
                }

                // Scrollable body
                div { class: "flex-1 overflow-y-auto scrollbar-styled p-5 space-y-5",
                    // Media preview
                    div { class: "rounded-2xl overflow-hidden border border-border bg-muted/40 flex items-center justify-center min-h-[180px]",
                        if live_item.is_encrypted {
                            div { class: "p-6 text-center space-y-2 max-w-sm",
                                LockIcon { class: "w-10 h-10 text-amber-500 mx-auto".to_string() }
                                p { class: "text-sm font-semibold text-foreground", "Encrypted Attachment" }
                                p { class: "text-xs text-muted-foreground",
                                    "This blob is referenced by an encrypted DM or Marmot message. Auto-mirroring and public library insertion are disabled."
                                }
                            }
                        } else if is_image {
                            ResilientImage {
                                url: live_item.url.clone(),
                                alt: "Blossom blob preview".to_string(),
                                class: "max-h-[300px] w-auto object-contain".to_string(),
                                container_class: "w-full flex justify-center".to_string(),
                                fallbacks: live_item.mirrors.clone(),
                                sha256: Some(live_item.sha256.clone()),
                                reserve_aspect: false,
                            }
                        } else if is_video {
                            if let Some(ref video_url) = safe_raw_url {
                                video {
                                    class: "max-h-[300px] w-full bg-black",
                                    src: "{video_url}",
                                    controls: true,
                                    preload: "metadata",
                                }
                            } else {
                                div { class: "p-10 text-center space-y-2 text-muted-foreground",
                                    FileIcon { class: "w-12 h-12 mx-auto".to_string() }
                                    p { class: "text-xs font-mono", "Invalid media URL" }
                                }
                            }
                        } else if is_audio {
                            if let Some(ref audio_url) = safe_raw_url {
                                div { class: "w-full p-5",
                                    audio {
                                        class: "w-full",
                                        src: "{audio_url}",
                                        controls: true,
                                    }
                                }
                            } else {
                                div { class: "p-10 text-center space-y-2 text-muted-foreground",
                                    FileIcon { class: "w-12 h-12 mx-auto".to_string() }
                                    p { class: "text-xs font-mono", "Invalid media URL" }
                                }
                            }
                        } else {
                            div { class: "p-10 text-center space-y-2 text-muted-foreground",
                                FileIcon { class: "w-12 h-12 mx-auto".to_string() }
                                p { class: "text-xs font-mono", "{live_item.mime_type}" }
                            }
                        }
                    }

                    // Feedback banners
                    if let Some(msg) = copy_feedback.read().as_ref() {
                        div { class: "px-3 py-2 rounded-xl bg-emerald-500/12 border border-emerald-500/25 text-emerald-700 dark:text-emerald-300 text-xs flex items-center gap-2",
                            CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { "{msg}" }
                        }
                    }
                    if let Some(res) = action_feedback.read().as_ref() {
                        match res {
                            Ok(msg) => rsx! {
                                div { class: "px-3 py-2 rounded-xl bg-emerald-500/12 border border-emerald-500/25 text-emerald-700 dark:text-emerald-300 text-xs flex items-center gap-2",
                                    CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                    span { "{msg}" }
                                }
                            },
                            Err(err) => rsx! {
                                div { class: "px-3 py-2 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-xs flex items-center gap-2",
                                    AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                    span { "{err}" }
                                }
                            },
                        }
                    }

                    // Primary quick actions row
                    div { class: "grid grid-cols-2 gap-2",
                        button {
                            r#type: "button",
                            class: "inline-flex items-center justify-center gap-1.5 px-3 py-2 rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold transition cursor-pointer",
                            onclick: {
                                let url = live_item.url.clone();
                                move |_| copy_text("Primary URL", url.clone())
                            },
                            CopyIcon { class: "w-3.5 h-3.5".to_string() }
                            "Copy HTTPS URL"
                        }
                        button {
                            r#type: "button",
                            class: "inline-flex items-center justify-center gap-1.5 px-3 py-2 rounded-xl border border-border bg-background hover:bg-accent text-foreground text-xs font-semibold transition cursor-pointer",
                            onclick: {
                                let uri = blossom_uri.clone();
                                move |_| copy_text("BUD-10 blossom: URI", uri.clone())
                            },
                            LinkIcon { class: "w-3.5 h-3.5".to_string() }
                            "Copy blossom: URI"
                        }
                        button {
                            r#type: "button",
                            disabled: *downloading.read(),
                            class: "inline-flex items-center justify-center gap-1.5 px-3 py-2 rounded-xl border border-border bg-background hover:bg-accent text-foreground text-xs font-medium transition cursor-pointer disabled:opacity-50",
                            onclick: handle_download,
                            DownloadIcon { class: "w-3.5 h-3.5".to_string() }
                            if *downloading.read() { "Verifying…" } else { "Download Verified" }
                        }
                        if !live_item.is_encrypted {
                            button {
                                r#type: "button",
                                class: "inline-flex items-center justify-center gap-1.5 px-3 py-2 rounded-xl border border-border bg-background hover:bg-accent text-foreground text-xs font-medium transition cursor-pointer",
                                onclick: handle_post_to_nostr,
                                PenSquareIcon { class: "w-3.5 h-3.5".to_string() }
                                "Post to Nostr"
                            }
                        } else if let Some(ref raw_href) = safe_raw_url {
                            a {
                                href: "{raw_href}",
                                target: "_blank",
                                rel: "noopener noreferrer",
                                class: "inline-flex items-center justify-center gap-1.5 px-3 py-2 rounded-xl border border-border bg-background hover:bg-accent text-foreground text-xs font-medium transition",
                                ExternalLinkIcon { class: "w-3.5 h-3.5".to_string() }
                                "Open Raw URL"
                            }
                        } else {
                            button {
                                r#type: "button",
                                disabled: true,
                                class: "inline-flex items-center justify-center gap-1.5 px-3 py-2 rounded-xl border border-border bg-muted/50 text-muted-foreground text-xs font-medium opacity-60 cursor-not-allowed",
                                ExternalLinkIcon { class: "w-3.5 h-3.5".to_string() }
                                "Invalid URL"
                            }
                        }
                    }

                    // Server Presence Matrix (BUD-01 / BUD-04 / BUD-13 / HLS Bundle)
                    div { class: "space-y-2",
                        div { class: "flex items-center justify-between gap-2",
                            h4 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground flex items-center gap-1.5",
                                LayersIcon { class: "w-3.5 h-3.5".to_string() }
                                "Server Presence ({live_item.present_server_count()}/{servers.len().max(1)})"
                            }
                            if is_hls {
                                span { class: "text-[11px] font-medium text-primary",
                                    "HLS Bundle ({live_item.hls_segments.len()} segments)"
                                }
                            }
                        }
                        div { class: "space-y-1.5",
                            for srv in servers.iter() {
                                {
                                    let srv_trimmed = srv.trim_end_matches('/').to_string();
                                    let host = display_server_url(&srv_trimmed);
                                    let presence = live_item
                                        .presence
                                        .iter()
                                        .find(|p| p.server.eq_ignore_ascii_case(&srv_trimmed));
                                    let is_present = presence.is_some_and(|p| {
                                        matches!(p.state, BlobPresenceState::Present { .. })
                                    });
                                    let sunset = presence.and_then(|p| match &p.state {
                                        BlobPresenceState::Present { sunset } => sunset.clone(),
                                        _ => None,
                                    });

                                    let item_mirror = live_item.clone();
                                    let srv_mirror = srv_trimmed.clone();
                                    let sha_del = live_item.sha256.clone();
                                    let srv_del = srv_trimmed.clone();

                                    rsx! {
                                        div {
                                            key: "{srv_trimmed}",
                                            class: "flex items-center justify-between gap-2 p-2.5 rounded-xl border border-border bg-background/70 text-xs",
                                            div { class: "min-w-0 flex-1 space-y-0.5",
                                                div { class: "flex items-center gap-1.5",
                                                    span {
                                                        class: if is_present {
                                                            if sunset.is_some() {
                                                                "w-2 h-2 rounded-full bg-amber-500 shrink-0"
                                                            } else {
                                                                "w-2 h-2 rounded-full bg-emerald-500 shrink-0"
                                                            }
                                                        } else {
                                                            "w-2 h-2 rounded-full bg-muted-foreground/30 shrink-0"
                                                        },
                                                    }
                                                    span { class: "font-mono font-medium text-foreground truncate",
                                                        "{host}"
                                                    }
                                                }
                                                if let Some(ref exp) = sunset {
                                                    p { class: "text-[11px] text-amber-600 dark:text-amber-400 flex items-center gap-1",
                                                        ClockIcon { class: "w-3 h-3 shrink-0".to_string() }
                                                        "Sunset: {exp}"
                                                    }
                                                }
                                            }
                                            div { class: "flex items-center gap-1.5 shrink-0",
                                                if is_present {
                                                    button {
                                                        r#type: "button",
                                                        title: "Delete from this server only",
                                                        class: "px-2 py-1 rounded-lg text-[11px] font-medium text-destructive hover:bg-destructive/10 transition cursor-pointer",
                                                        onclick: move |_| {
                                                            let sha = sha_del.clone();
                                                            let s = srv_del.clone();
                                                            spawn(async move {
                                                                match blossom_store::delete_file_from_server(&sha, &s).await {
                                                                    Ok(()) => action_feedback.set(Some(Ok(format!(
                                                                        "Removed blob from {}",
                                                                        display_server_url(&s)
                                                                    )))),
                                                                    Err(e) => action_feedback.set(Some(Err(e))),
                                                                }
                                                            });
                                                        },
                                                        "Remove"
                                                    }
                                                } else if !live_item.is_encrypted {
                                                    button {
                                                        r#type: "button",
                                                        class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg bg-primary/10 hover:bg-primary/20 text-primary text-[11px] font-semibold transition cursor-pointer",
                                                        onclick: move |_| {
                                                            if item_mirror.is_hls_playlist() && !item_mirror.hls_segments.is_empty() {
                                                                let n = blossom_store::enqueue_mirror_hls_bundle(&item_mirror, &srv_mirror);
                                                                action_feedback.set(Some(Ok(format!(
                                                                    "Queued HLS bundle ({n} blobs) → {}",
                                                                    display_server_url(&srv_mirror)
                                                                ))));
                                                            } else {
                                                                blossom_store::enqueue_mirror_blob(item_mirror.clone(), srv_mirror.clone());
                                                                action_feedback.set(Some(Ok(format!(
                                                                    "Queued mirror → {}",
                                                                    display_server_url(&srv_mirror)
                                                                ))));
                                                            }
                                                        },
                                                        RefreshIcon { class: "w-3 h-3".to_string() }
                                                        if is_hls { "Mirror Bundle" } else { "Mirror Here" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Where Is This Used? (local DB reference scan)
                    div { class: "space-y-2",
                        h4 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                            "Where Is This Used?"
                        }
                        if *refs_loading.read() {
                            div { class: "h-12 rounded-xl bg-muted/50 animate-pulse" }
                        } else if refs_list.is_empty() {
                            p { class: "text-xs text-muted-foreground px-3 py-2.5 rounded-xl bg-muted/35 border border-border",
                                "No references found in your local Nostr posts or HLS playlists."
                            }
                        } else {
                            div { class: "space-y-1.5",
                                for r in refs_list.iter().take(6) {
                                    div {
                                        key: "{r.event_id}",
                                        class: "p-2.5 rounded-xl border border-border bg-muted/30 text-xs space-y-0.5",
                                        div { class: "flex items-center justify-between gap-2",
                                            span { class: "px-1.5 py-0.5 rounded bg-primary/12 text-primary text-[10px] font-semibold",
                                                "{r.kind.label()}"
                                            }
                                            span { class: "text-[10px] text-muted-foreground",
                                                "{crate::utils::format_relative_time_or(r.created_at, \"recently\")}"
                                            }
                                        }
                                        p { class: "text-foreground/90 truncate", "{r.snippet}" }
                                    }
                                }
                            }
                        }
                    }

                    // Content Hash & BUD-08 / BUD-02 Metadata
                    div { class: "space-y-2",
                        h4 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                            "Content Identifiers & Metadata"
                        }
                        div { class: "p-3 rounded-xl border border-border bg-muted/30 space-y-2 text-xs",
                            div { class: "flex items-center justify-between gap-2",
                                span { class: "text-muted-foreground", "SHA-256" }
                                button {
                                    r#type: "button",
                                    class: "text-primary hover:underline text-[11px] font-medium cursor-pointer",
                                    onclick: {
                                        let sha = live_item.sha256.clone();
                                        move |_| copy_text("SHA-256", sha.clone())
                                    },
                                    "Copy"
                                }
                            }
                            p { class: "font-mono text-[11px] break-all text-foreground", "{live_item.sha256}" }
                            if let Some(ref magnet) = live_item.magnet {
                                div { class: "pt-1.5 border-t border-border/60",
                                    span { class: "text-muted-foreground block mb-0.5", "BUD-02 Magnet" }
                                    p { class: "font-mono text-[11px] break-all text-foreground", "{magnet}" }
                                }
                            }
                            if let Some(ref ipfs) = live_item.ipfs {
                                div { class: "pt-1.5 border-t border-border/60",
                                    span { class: "text-muted-foreground block mb-0.5", "BUD-02 IPFS CID" }
                                    p { class: "font-mono text-[11px] break-all text-foreground", "{ipfs}" }
                                }
                            }
                            if !live_item.nip94.is_empty() {
                                div { class: "pt-1.5 border-t border-border/60 space-y-1",
                                    span { class: "text-muted-foreground block", "BUD-08 NIP-94 Tags" }
                                    div { class: "flex flex-wrap gap-1",
                                        for tag in live_item.nip94.iter() {
                                            if tag.len() >= 2 {
                                                span { class: "px-1.5 py-0.5 rounded bg-background border border-border font-mono text-[10px] text-foreground truncate max-w-full",
                                                    "{tag[0]}={tag[1]}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // BUD-09 Report Abuse collapsible section
                    div { class: "border-t border-border/70 pt-3 space-y-2.5",
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer",
                            onclick: move |_| {
                                let next = !*show_report.peek();
                                show_report.set(next);
                            },
                            FlagIcon { class: "w-3.5 h-3.5".to_string() }
                            "Report Blob (BUD-09 + NIP-56)"
                        }
                        if *show_report.read() {
                            div { class: "p-3 rounded-xl border border-border bg-muted/30 space-y-2.5",
                                div { class: "flex flex-wrap gap-1.5",
                                    for (r, label) in [
                                        (Report::Spam, "Spam"),
                                        (Report::Nudity, "Nudity"),
                                        (Report::Malware, "Malware"),
                                        (Report::Illegal, "Illegal"),
                                        (Report::Impersonation, "Impersonation"),
                                        (Report::Other, "Other"),
                                    ] {
                                        {
                                            let active = *report_reason.read() == r;
                                            rsx! {
                                                button {
                                                    key: "{label}",
                                                    r#type: "button",
                                                    class: if active {
                                                        "px-2.5 py-1 rounded-lg bg-destructive text-destructive-foreground text-[11px] font-semibold cursor-pointer"
                                                    } else {
                                                        "px-2.5 py-1 rounded-lg border border-border bg-background text-xs text-muted-foreground hover:text-foreground cursor-pointer"
                                                    },
                                                    onclick: move |_| report_reason.set(r.clone()),
                                                    "{label}"
                                                }
                                            }
                                        }
                                    }
                                }
                                textarea {
                                    class: "w-full px-2.5 py-2 rounded-lg border border-border bg-background text-xs text-foreground placeholder:text-muted-foreground",
                                    rows: 2,
                                    placeholder: "Optional details for server operators…",
                                    value: "{report_comment}",
                                    oninput: move |e| report_comment.set(e.value()),
                                }
                                button {
                                    r#type: "button",
                                    disabled: *reporting.read(),
                                    class: "px-3 py-1.5 rounded-lg bg-destructive text-destructive-foreground hover:opacity-90 text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                                    onclick: handle_submit_report,
                                    if *reporting.read() { "Submitting…" } else { "Submit Dual Report" }
                                }
                            }
                        }
                    }
                }

                // Footer delete zone with DB reference safety warning
                div { class: "px-5 py-3.5 border-t border-border bg-card space-y-2",
                    if *confirm_delete_all.read() {
                        if has_refs {
                            div { class: "p-2.5 rounded-xl bg-amber-500/12 border border-amber-500/30 text-amber-800 dark:text-amber-200 text-xs flex items-start gap-2",
                                AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                span {
                                    "This blob is referenced in {refs_list.len()} local post(s)/playlist(s). Deleting it from all servers may break those embeds."
                                }
                            }
                        }
                        div { class: "flex items-center justify-end gap-2",
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 rounded-lg border border-border text-xs font-medium text-foreground hover:bg-accent cursor-pointer",
                                onclick: move |_| confirm_delete_all.set(false),
                                "Cancel"
                            }
                            button {
                                r#type: "button",
                                disabled: *deleting.read(),
                                class: "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-lg bg-destructive text-destructive-foreground text-xs font-semibold hover:opacity-90 disabled:opacity-50 cursor-pointer",
                                onclick: handle_delete_all,
                                TrashIcon { class: "w-3.5 h-3.5".to_string() }
                                if *deleting.read() { "Deleting…" } else { "Confirm Delete Everywhere" }
                            }
                        }
                    } else {
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "text-[11px] text-muted-foreground",
                                if has_refs {
                                    "Referenced in {refs_list.len()} item(s)"
                                } else {
                                    "Safe to remove — unused locally"
                                }
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-medium text-destructive hover:bg-destructive/10 transition cursor-pointer",
                                onclick: move |_| confirm_delete_all.set(true),
                                TrashIcon { class: "w-3.5 h-3.5".to_string() }
                                "Delete from All Servers"
                            }
                        }
                    }
                }
            }
        }
    }
}
