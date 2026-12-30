//! Repository Releases Page (NIP-82 Kind 30063 + Kind 3063 Assets)
//!
//! View, create, edit, and delete NIP-82 software releases with Markdown notes,
//! direct Blossom binary asset upload (auto SHA-256 + MIME + size), and `ConfirmModal` delete.
use nostrblue_protocol::CompactSortExt;
use crate::components::code::{CodeAuthorRow, CodeMarkdownBody, CodeRepoShell};
use crate::components::{icons, ConfirmModal};
use crate::hooks::use_file_picker::{use_file_picker, FileSpec};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::services::git_hosting::fetch_repository;
use crate::services::git_hosting::releases::{
    delete_release, fetch_repo_releases, publish_release_with_assets, ReleaseAssetInput,
};
use crate::stores::{auth_store, blossom_store, nostr_client};
use crate::utils::nip34::{decode_naddr, Release, Repository};
use crate::utils::permissions;
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use nostr_sdk::prelude::EventId;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

const RELEASE_ASSET_SPEC: FileSpec = FileSpec {
    accept: "*/*",
    max_bytes: 100_000_000,
};

#[component]
pub fn CodeRepoReleases(naddr: String) -> Element {
    let mut releases = use_signal(Vec::<Release>::new);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut show_new_form = use_signal(|| false);
    let mut repo_data = use_signal(|| None::<Repository>);
    let mut repo_error = use_signal(|| None::<String>);
    let mut fetch_trigger = use_signal(|| 0u32);
    let request_gen = use_stale_guard();

    use_effect(use_reactive(&naddr, move |n| {
        let _trigger = *fetch_trigger.read();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        let captured_gen = request_gen.bump();
        repo_data.set(None);
        repo_error.set(None);
        releases.set(vec![]);
        loading.set(true);
        spawn(async move {
            let n_clone = n.clone();
            // Serialize `fetch_repository` first so repo-specific relays are cached
            // before querying releases.
            let repo_res = fetch_repository(&n).await;
            if request_gen.current() != captured_gen {
                return;
            }
            match repo_res {
                Ok(repo) => {
                    repo_data.set(Some(repo));
                    repo_error.set(None);
                }
                Err(e) => {
                    repo_error.set(Some(format!("Failed to load repository: {e}")));
                }
            }
            let releases_res = fetch_repo_releases(&n_clone).await;
            if request_gen.current() != captured_gen {
                return;
            }
            match releases_res {
                Ok(fetched) => {
                    let mut by_tag: HashMap<String, Release> = HashMap::new();
                    for release in fetched {
                        by_tag
                            .entry(release.tag_name.clone())
                            .and_modify(|existing| {
                                if release.created_at > existing.created_at
                                    || (release.created_at == existing.created_at
                                        && release.event_id > existing.event_id)
                                {
                                    *existing = release.clone();
                                }
                            })
                            .or_insert(release);
                    }
                    let mut deduped: Vec<Release> = by_tag.into_values().collect();
                    deduped.sort_compact_by(|a, b| {
                        b.created_at
                            .cmp(&a.created_at)
                            .then_with(|| b.event_id.cmp(&a.event_id))
                    });
                    releases.set(deduped);
                    error.set(None);
                }
                Err(e) => {
                    error.set(Some(e));
                }
            }
            loading.set(false);
        });
    }));

    let auth = auth_store::AUTH_STATE.read();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let user_pubkey = auth.pubkey.clone().unwrap_or_default();
    let can_write = auth.is_authenticated && has_signer;
    let is_owner = repo_data
        .read()
        .as_ref()
        .is_some_and(|r| permissions::is_owner(&user_pubkey, r));
    let can_create_release = can_write
        && repo_data.read().as_ref().is_some_and(|r| {
            permissions::is_owner(&user_pubkey, r) || permissions::is_maintainer(&user_pubkey, r)
        });
    let all_releases = releases.read();

    let trailing = can_create_release.then(|| {
        rsx! {
            button {
                r#type: "button",
                class: "px-3 py-1.5 text-xs font-semibold bg-primary text-primary-foreground rounded-full hover:bg-primary/90 transition inline-flex items-center gap-1 cursor-pointer",
                onclick: move |_| show_new_form.toggle(),
                icons::PlusIcon { class: "w-3.5 h-3.5".to_string() }
                if *show_new_form.read() { "Close Form" } else { "New Release" }
            }
        }
    });

    let subtitle = if !*loading.read() {
        Some(format!("{} release(s) · NIP-82", all_releases.len()))
    } else {
        None
    };

    rsx! {
        CodeRepoShell {
            naddr: naddr.clone(),
            title: "Releases".to_string(),
            subtitle,
            title_icon: Some(rsx! { icons::TagIcon { class: "w-4 h-4".to_string() } }),
            active_tab: Some("releases".to_string()),
            is_owner,
            trailing,
            max_width: "max-w-4xl".to_string(),

            div { class: "space-y-5",
                if let Some(err) = repo_error.read().as_ref() {
                    div { class: "p-3 bg-destructive/10 border border-destructive/20 rounded-xl text-destructive text-sm",
                        "{err}"
                    }
                }
                if *show_new_form.read() {
                    ReleaseEditorForm {
                        naddr: naddr.clone(),
                        existing: None,
                        on_cancel: move |_| show_new_form.set(false),
                        on_saved: move |_| {
                            show_new_form.set(false);
                            fetch_trigger.with_mut(|v| *v = v.wrapping_add(1));
                        },
                    }
                }
                if let Some(err) = error.read().as_ref() {
                    div { class: "nb-orb-surface rounded-2xl border border-destructive/30 p-8 text-center space-y-3",
                        p { class: "text-sm text-destructive", "{err}" }
                        button {
                            r#type: "button",
                            class: "px-4 py-1.5 text-xs font-semibold rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                            onclick: move |_| fetch_trigger.with_mut(|v| *v = v.wrapping_add(1)),
                            "Retry"
                        }
                    }
                } else if *loading.read() {
                    LoadingSkeleton {}
                } else if all_releases.is_empty() {
                    EmptyReleases {}
                } else {
                    div { class: "space-y-4",
                        {
                            let repo_clone = repo_data.read().clone();
                            rsx! {
                                for release in all_releases.iter() {
                                    ReleaseCard {
                                        key: "{release.event_id}",
                                        release: release.clone(),
                                        naddr: naddr.clone(),
                                        repo: repo_clone.clone(),
                                        user_pubkey: user_pubkey.clone(),
                                        can_write,
                                        on_mutated: move |_| {
                                            fetch_trigger.with_mut(|v| *v = v.wrapping_add(1));
                                        },
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn ReleaseCard(
    release: Release,
    naddr: String,
    #[props(default = None)] repo: Option<Repository>,
    #[props(default = String::new())] user_pubkey: String,
    #[props(default = false)] can_write: bool,
    on_mutated: EventHandler<()>,
) -> Element {
    let mut show_edit = use_signal(|| false);
    let mut show_delete_confirm = use_signal(|| false);
    let mut delete_error = use_signal(|| None::<String>);
    let mut is_deleting = use_signal(|| false);

    let title = release
        .title
        .clone()
        .unwrap_or_else(|| release.tag_name.clone());
    let can_edit = can_write
        && (user_pubkey.eq_ignore_ascii_case(&release.pubkey)
            || repo.as_ref().is_some_and(|r| {
                permissions::is_owner(&user_pubkey, r)
                    || permissions::is_maintainer(&user_pubkey, r)
            }));

    if *show_edit.read() {
        return rsx! {
            ReleaseEditorForm {
                naddr: naddr.clone(),
                existing: Some(release.clone()),
                on_cancel: move |_| show_edit.set(false),
                on_saved: move |_| {
                    show_edit.set(false);
                    on_mutated.call(());
                },
            }
        };
    }

    let release_event_id = release.event_id.clone();

    rsx! {
        div { class: "rounded-2xl bg-card border border-border/60 shadow-xs p-5 space-y-4",
            div { class: "flex items-start justify-between gap-3",
                div { class: "flex-1 min-w-0 space-y-2",
                    div { class: "flex items-center gap-2 flex-wrap",
                        span { class: "inline-flex items-center gap-1 px-2.5 py-0.5 text-xs font-mono font-semibold rounded-full bg-emerald-500/10 text-emerald-700 dark:text-emerald-400 border border-emerald-500/20",
                            icons::TagIcon { class: "w-3 h-3".to_string() }
                            "{release.tag_name}"
                        }
                        h3 { class: "text-lg font-semibold text-foreground truncate", "{title}" }
                        if release.prerelease {
                            span { class: "px-2 py-0.5 text-xs rounded-full bg-amber-500/10 text-amber-700 dark:text-amber-400 border border-amber-500/20",
                                "Pre-release"
                            }
                        }
                    }
                    CodeAuthorRow {
                        pubkey: release.pubkey.clone(),
                        timestamp: Some(release.created_at),
                        show_wot_cue: true,
                        prefix: Some("Released by".to_string()),
                    }
                }
                if can_edit {
                    div { class: "flex items-center gap-1 shrink-0",
                        button {
                            r#type: "button",
                            class: "px-2.5 py-1 text-xs font-medium text-muted-foreground hover:text-foreground transition rounded-lg hover:bg-accent cursor-pointer",
                            onclick: move |_| show_edit.set(true),
                            "Edit"
                        }
                        button {
                            r#type: "button",
                            class: "px-2.5 py-1 text-xs font-medium text-muted-foreground hover:text-destructive transition rounded-lg hover:bg-destructive/10 cursor-pointer",
                            onclick: move |_| {
                                delete_error.set(None);
                                show_delete_confirm.set(true);
                            },
                            "Delete"
                        }
                    }
                }
            }

            if !release.description.trim().is_empty() {
                div { class: "pt-1",
                    CodeMarkdownBody { content: release.description.clone() }
                }
            }

            if let Some(ref err) = *delete_error.read() {
                p { class: "text-xs text-destructive", "{err}" }
            }

            // Structured NIP-82 assets + plain URL assets
            if !release.structured_assets.is_empty() || !release.assets.is_empty() {
                div { class: "pt-3 border-t border-border/60 space-y-2",
                    p { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                        "Release Assets"
                    }
                    div { class: "space-y-1.5",
                        for asset in release.structured_assets.iter() {
                            if is_valid_http_url(&asset.url) {
                                a {
                                    key: "{asset.event_id}",
                                    href: "{asset.url}",
                                    target: "_blank",
                                    rel: "noopener noreferrer",
                                    class: "flex items-center justify-between gap-3 p-2.5 rounded-xl bg-muted/50 hover:bg-accent/70 border border-border/50 transition text-xs",
                                    div { class: "flex items-center gap-2 min-w-0",
                                        icons::DownloadIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                                        span { class: "font-medium text-foreground truncate",
                                            {asset.filename.as_deref().unwrap_or(asset.url.as_str())}
                                        }
                                    }
                                    div { class: "flex items-center gap-2 text-muted-foreground font-mono shrink-0",
                                        if let Some(sz) = asset.size {
                                            span { "{format_bytes(sz)}" }
                                        }
                                        if let Some(ref hash) = asset.sha256 {
                                            span {
                                                title: "SHA-256: {hash}",
                                                class: "hidden sm:inline px-1.5 py-0.5 rounded bg-muted text-[11px]",
                                                "sha256:{hash.chars().take(10).collect::<String>()}…"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        for (i, asset_url) in release.assets.iter().enumerate() {
                            if is_valid_http_url(asset_url)
                                && !release.structured_assets.iter().any(|sa| &sa.url == asset_url)
                            {
                                a {
                                    key: "url-{i}",
                                    href: "{asset_url}",
                                    target: "_blank",
                                    rel: "noopener noreferrer",
                                    class: "flex items-center gap-2 p-2.5 rounded-xl bg-muted/40 hover:bg-accent/70 border border-border/40 transition text-xs text-primary",
                                    icons::DownloadIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                    span { class: "truncate", "{asset_url}" }
                                }
                            }
                        }
                    }
                }
            }

            if *show_delete_confirm.read() {
                ConfirmModal {
                    title: format!("Delete release {}?", release.tag_name),
                    message: "This publishes a NIP-09 deletion request for this release event on Nostr relays.".to_string(),
                    confirm_text: Some(if *is_deleting.read() { "Deleting…".to_string() } else { "Delete Release".to_string() }),
                    cancel_text: Some("Cancel".to_string()),
                    on_cancel: move |_| show_delete_confirm.set(false),
                    on_confirm: {
                        let event_id_hex = release_event_id.clone();
                        move |_| {
                            if *is_deleting.peek() {
                                return;
                            }
                            is_deleting.set(true);
                            delete_error.set(None);
                            let eid = event_id_hex.clone();
                            spawn(async move {
                                match EventId::from_hex(&eid) {
                                    Ok(event_id) => match delete_release(event_id).await {
                                        Ok(_) => {
                                            show_delete_confirm.set(false);
                                            on_mutated.call(());
                                        }
                                        Err(e) => delete_error.set(Some(e)),
                                    },
                                    Err(e) => delete_error.set(Some(format!("Invalid event ID: {e}"))),
                                }
                                is_deleting.set(false);
                            });
                        }
                    },
                }
            }
        }
    }
}

/// Shared Create / Edit NIP-82 Release form with Blossom binary upload (auto SHA-256 + MIME + size).
#[component]
fn ReleaseEditorForm(
    naddr: String,
    existing: Option<Release>,
    on_cancel: EventHandler<()>,
    on_saved: EventHandler<()>,
) -> Element {
    let is_edit = existing.is_some();
    let mut tag_name = use_signal(|| existing.as_ref().map(|r| r.tag_name.clone()).unwrap_or_default());
    let mut title = use_signal(|| {
        existing
            .as_ref()
            .and_then(|r| r.title.clone())
            .unwrap_or_default()
    });
    let mut description = use_signal(|| {
        existing
            .as_ref()
            .map(|r| r.description.clone())
            .unwrap_or_default()
    });
    let mut assets = use_signal(|| {
        let mut initial = Vec::<ReleaseAssetInput>::new();
        if let Some(ref rel) = existing {
            for sa in &rel.structured_assets {
                initial.push(ReleaseAssetInput {
                    url: sa.url.clone(),
                    sha256: sa.sha256.clone(),
                    mime: sa.mime.clone(),
                    size: sa.size,
                    filename: sa.filename.clone(),
                });
            }
            for u in &rel.assets {
                if !initial.iter().any(|a| &a.url == u) {
                    initial.push(ReleaseAssetInput {
                        url: u.clone(),
                        sha256: None,
                        mime: None,
                        size: None,
                        filename: u.rsplit('/').next().map(str::to_string),
                    });
                }
            }
        }
        initial
    });
    let mut manual_asset_url = use_signal(String::new);
    let mut prerelease = use_signal(|| existing.as_ref().is_some_and(|r| r.prerelease));
    let uploading_asset = use_signal(|| false);
    let mut is_publishing = use_signal(|| false);
    let mut error_message = use_signal(|| None::<String>);
    let picker = use_file_picker();

    let content_hash = use_memo(move || {
        let tn = tag_name.read();
        let t = title.read();
        let d = description.read();
        let a = assets
            .read()
            .iter()
            .map(|x| x.url.as_str())
            .collect::<Vec<_>>()
            .join("\0");
        let p = if *prerelease.read() { "1" } else { "0" };
        calculate_multi_hash(&[&tn, &t, &d, &a, p])
    });
    let unsaved = use_unsaved_changes(content_hash);

    let handle_picked_asset = move |res: crate::hooks::use_file_picker::FilePicked| {
        let mut uploading_asset = uploading_asset;
        let mut error_message = error_message;
        let mut assets = assets;
        match res {
            Ok(picked) => {
                let filename = picked.name.clone();
                let mime = if picked.mime_type.is_empty() {
                    "application/octet-stream".to_string()
                } else {
                    picked.mime_type.clone()
                };
                let size = picked.bytes.len() as u64;
                let sha256 = hex::encode(Sha256::digest(&picked.bytes));
                let data = picked.bytes;
                uploading_asset.set(true);
                error_message.set(None);
                spawn(async move {
                    match blossom_store::upload_file(data, mime.clone(), None).await {
                        Ok(url) => {
                            assets.write().push(ReleaseAssetInput {
                                url,
                                sha256: Some(sha256),
                                mime: Some(mime),
                                size: Some(size),
                                filename: Some(filename),
                            });
                        }
                        Err(e) => {
                            error_message.set(Some(format!("Blossom upload failed: {e}")));
                        }
                    }
                    uploading_asset.set(false);
                });
            }
            Err(e) => error_message.set(Some(e)),
        }
    };

    let handle_submit = {
        let naddr = naddr.clone();
        move |_| {
            if *is_publishing.peek() {
                return;
            }
            let tag = tag_name.read().trim().to_string();
            let title_val = title.read().trim().to_string();
            let desc = description.read().clone();
            let mut asset_list = assets.read().clone();
            let manual = manual_asset_url.read().trim().to_string();
            if !manual.is_empty() {
                if !is_valid_http_url(&manual) {
                    error_message.set(Some(format!("Invalid asset URL: {manual}")));
                    return;
                }
                asset_list.push(ReleaseAssetInput {
                    url: manual.clone(),
                    sha256: None,
                    mime: None,
                    size: None,
                    filename: manual.rsplit('/').next().map(str::to_string),
                });
            }
            for item in &asset_list {
                if !is_valid_http_url(&item.url) {
                    error_message.set(Some(format!("Invalid asset URL: {}", item.url)));
                    return;
                }
            }
            if tag.is_empty() {
                error_message.set(Some("Version / tag name is required".to_string()));
                return;
            }
            if desc.trim().is_empty() {
                error_message.set(Some("Release notes are required".to_string()));
                return;
            }
            let is_pre = *prerelease.read();
            let naddr = naddr.clone();
            is_publishing.set(true);
            error_message.set(None);
            spawn(async move {
                let coord = match decode_naddr(&naddr) {
                    Ok(c) => c,
                    Err(e) => {
                        error_message.set(Some(format!("Invalid naddr: {e}")));
                        is_publishing.set(false);
                        return;
                    }
                };
                let title_opt = (!title_val.is_empty()).then_some(title_val.as_str());
                match publish_release_with_assets(
                    &coord,
                    &tag,
                    title_opt,
                    &desc,
                    &asset_list,
                    is_pre,
                )
                .await
                {
                    Ok(_) => {
                        unsaved.mark_saved(*content_hash.peek());
                        on_saved.call(());
                    }
                    Err(e) => error_message.set(Some(e)),
                }
                is_publishing.set(false);
            });
        }
    };

    rsx! {
        div { class: "rounded-2xl bg-card border border-primary/30 shadow-xs p-5 space-y-4",
            div { class: "flex items-center justify-between gap-2",
                h3 { class: "text-base font-semibold",
                    if is_edit { "Edit Release (NIP-82)" } else { "Publish New Release (NIP-82)" }
                }
                span { class: "text-[11px] font-mono text-muted-foreground", "Kind 30063 + 3063" }
            }

            if let Some(ref error) = *error_message.read() {
                div { class: "p-3 bg-destructive/10 border border-destructive/20 rounded-xl text-destructive text-xs",
                    "{error}"
                }
            }

            div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                div {
                    label { class: "block text-xs font-medium mb-1.5",
                        "Version / Tag Name "
                        span { class: "text-destructive", "*" }
                    }
                    input {
                        class: if is_edit {
                            "w-full px-3 py-2 bg-muted border border-border rounded-xl text-sm font-mono opacity-70 cursor-not-allowed"
                        } else {
                            "w-full px-3 py-2 bg-background border border-border rounded-xl text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-primary/50"
                        },
                        r#type: "text",
                        placeholder: "v1.0.0",
                        value: "{tag_name}",
                        readonly: is_edit,
                        oninput: move |e| tag_name.set(e.value()),
                    }
                }
                div {
                    label { class: "block text-xs font-medium mb-1.5", "Title (optional)" }
                    input {
                        class: "w-full px-3 py-2 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                        r#type: "text",
                        placeholder: "Release headline",
                        value: "{title}",
                        oninput: move |e| title.set(e.value()),
                    }
                }
            }

            div {
                label { class: "block text-xs font-medium mb-1.5",
                    "Release Notes (Markdown) "
                    span { class: "text-destructive", "*" }
                }
                textarea {
                    class: "w-full h-32 px-3 py-2 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50 resize-y",
                    placeholder: "## What's Changed\n- Feature A\n- Bugfix B",
                    value: "{description}",
                    oninput: move |e| description.set(e.value()),
                }
            }

            // Release assets (Blossom upload + manual URL)
            div { class: "space-y-2.5",
                div { class: "flex items-center justify-between gap-2 flex-wrap",
                    label { class: "text-xs font-medium", "Release Assets (optional)" }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium rounded-lg bg-primary/10 text-primary hover:bg-primary/20 transition disabled:opacity-50 cursor-pointer",
                        disabled: *uploading_asset.read(),
                        onclick: move |_| {
                            picker.pick(RELEASE_ASSET_SPEC, handle_picked_asset);
                        },
                        if *uploading_asset.read() {
                            icons::SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                            "Uploading to Blossom…"
                        } else {
                            icons::UploadIcon { class: "w-3.5 h-3.5".to_string() }
                            "Upload Binary to Blossom"
                        }
                    }
                    input {
                        id: "{picker.input_id()}",
                        class: "hidden",
                        r#type: "file",
                        accept: "*/*",
                        onchange: move |_| {
                            picker.take_input(RELEASE_ASSET_SPEC, handle_picked_asset);
                            picker.clear();
                        },
                    }
                }

                if !assets.read().is_empty() {
                    div { class: "space-y-1.5",
                        for (idx, asset) in assets.read().iter().enumerate() {
                            div {
                                key: "{asset.url}-{idx}",
                                class: "flex items-center justify-between gap-2 px-3 py-2 rounded-xl bg-muted/60 text-xs",
                                div { class: "min-w-0 flex-1",
                                    p { class: "font-medium truncate",
                                        {asset.filename.as_deref().unwrap_or(asset.url.as_str())}
                                    }
                                    p { class: "text-muted-foreground font-mono text-[11px] truncate",
                                        "{asset.url}"
                                        if let Some(ref h) = asset.sha256 {
                                            " · sha256:{h.chars().take(10).collect::<String>()}…"
                                        }
                                    }
                                }
                                button {
                                    r#type: "button",
                                    class: "p-1 text-muted-foreground hover:text-destructive rounded cursor-pointer",
                                    aria_label: "Remove asset",
                                    onclick: move |_| {
                                        assets.write().remove(idx);
                                    },
                                    icons::CloseIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                        }
                    }
                }

                div { class: "flex gap-2",
                    input {
                        class: "flex-1 px-3 py-2 bg-background border border-border rounded-xl text-xs font-mono focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                        r#type: "url",
                        placeholder: "Or paste asset URL (https://...)",
                        value: "{manual_asset_url}",
                        oninput: move |e| manual_asset_url.set(e.value()),
                    }
                    button {
                        r#type: "button",
                        class: "px-3 py-2 text-xs font-medium rounded-xl border border-border hover:bg-accent transition disabled:opacity-50 cursor-pointer",
                        disabled: manual_asset_url.read().trim().is_empty(),
                        onclick: move |_| {
                            let url = manual_asset_url.read().trim().to_string();
                            if !is_valid_http_url(&url) {
                                error_message.set(Some(format!("Invalid asset URL: {url}")));
                                return;
                            }
                            error_message.set(None);
                            assets.write().push(ReleaseAssetInput {
                                filename: url.rsplit('/').next().map(str::to_string),
                                url,
                                sha256: None,
                                mime: None,
                                size: None,
                            });
                            manual_asset_url.set(String::new());
                        },
                        "Add URL"
                    }
                }
            }

            label { class: "flex items-center gap-2 text-xs text-muted-foreground cursor-pointer",
                input {
                    class: "rounded border-border accent-primary",
                    r#type: "checkbox",
                    checked: *prerelease.read(),
                    onchange: move |e| prerelease.set(e.checked()),
                }
                "Mark as pre-release"
            }

            div { class: "flex items-center gap-2 pt-1",
                button {
                    r#type: "button",
                    class: "px-4 py-2 text-xs font-semibold bg-primary text-primary-foreground rounded-xl hover:bg-primary/90 transition disabled:opacity-50 cursor-pointer",
                    disabled: *is_publishing.read() || *uploading_asset.read(),
                    onclick: handle_submit,
                    if *is_publishing.read() {
                        "Publishing…"
                    } else if is_edit {
                        "Save Changes"
                    } else {
                        "Publish Release"
                    }
                }
                button {
                    r#type: "button",
                    class: "px-4 py-2 text-xs font-medium border border-border rounded-xl hover:bg-accent transition cursor-pointer",
                    onclick: move |_| on_cancel.call(()),
                    "Cancel"
                }
            }
        }
    }
}

fn format_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else {
        format!("{bytes} B")
    }
}

#[component]
fn EmptyReleases() -> Element {
    rsx! {
        div { class: "nb-orb-surface rounded-2xl border border-border/60 text-center py-12 space-y-3",
            div { class: "w-14 h-14 mx-auto rounded-full bg-muted flex items-center justify-center",
                icons::TagIcon { class: "w-7 h-7 text-muted-foreground".to_string() }
            }
            h3 { class: "font-semibold text-base", "No Releases Yet" }
            p { class: "text-muted-foreground text-sm", "Publish a NIP-82 software release with changelog notes and Blossom binary assets." }
        }
    }
}

#[component]
fn LoadingSkeleton() -> Element {
    rsx! {
        div { class: "space-y-4 animate-pulse",
            for i in 0..3 {
                div {
                    key: "{i}",
                    class: "rounded-2xl bg-card border border-border/60 p-5 space-y-3",
                    div { class: "flex items-center gap-2",
                        div { class: "h-5 bg-muted rounded-full w-16" }
                        div { class: "h-5 bg-muted rounded w-48" }
                    }
                    div { class: "h-4 bg-muted rounded w-3/4" }
                    div { class: "h-3 bg-muted rounded w-1/3" }
                }
            }
        }
    }
}
