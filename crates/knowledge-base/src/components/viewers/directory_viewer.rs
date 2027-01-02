//! Read-only viewer for NKBIP-04 Public/Private Directory events (`kind 30045`).
//!
//! Features:
//! - Parses kind `30045` via `nostrblue_protocol::nkbip04::parse_directory`
//! - Automatically decrypts private NIP-44 members when signed in as the directory author
//!   (and safely notes undecryptable ciphertext for third-party viewers)
//! - Lazily resolves nested `30045` subdirectories up to `MAX_DIRECTORY_DEPTH` with cycle guard
//! - Displays clickable in-app links to subdirectories, publications, wiki articles, and notes.
use crate::components::icons::{
    ArrowLeftIcon, BookOpenIcon, ChevronDownIcon, FileTextIcon, FolderIcon, LockIcon, RefreshIcon,
    ShareIcon, SpinnerIcon,
};
use crate::components::{ShareModal, ShareTarget, UserAvatar, WotAuthorCue};
use crate::hooks::{use_stale_guard, use_viewer_event, ViewerEventRef};
use crate::stores::{auth_store, directory_store, nostr_client, profiles};
use crate::utils::format::format_npub_short;
use crate::utils::nkbip04::{
    parse_directory, Directory, DirectoryTreeNode, MAX_DIRECTORY_DEPTH,
};
use crate::utils::route_for_kind::content_label_for_kind;
use crate::utils::time::format_relative_time_ex;
use dioxus::prelude::*;
use nostr::nips::nip01::Coordinate;
use nostr::nips::nip19::ToBech32;

fn node_route(node: &DirectoryTreeNode) -> crate::route_paths::RoutePath {
    if let Ok(coord) = Coordinate::parse(&node.coordinate)
        && let Ok(naddr) = coord.to_bech32()
    {
        return crate::route_paths::address(&(naddr));
    }
    crate::route_paths::address(&(node.coordinate.clone()))
}

#[component]
pub fn DirectoryViewer(naddr: String) -> Element {
    let nav = use_navigator();
    let mut show_share = use_signal(|| false);
    let mut hydrated_dir = use_signal(|| None::<Directory>);
    let mut subtree = use_signal(|| None::<DirectoryTreeNode>);
    let mut decrypted_private = use_signal(|| false);
    let hydrate_guard = use_stale_guard();

    let viewer = use_viewer_event(Some(ViewerEventRef::Naddr(naddr.clone())), None);
    let event_opt = viewer.event.read().clone();
    let is_loading = *viewer.loading.read();
    let error_msg = viewer.error.read().clone();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let active_pubkey = auth_store::AUTH_STATE.read().pubkey.clone();

    let ev_id_key = event_opt.as_ref().map(|e| e.id.to_hex());
    use_effect(use_reactive(
        (&ev_id_key, &has_signer, &active_pubkey),
        move |(_, _, _)| {
            let token = hydrate_guard.bump();
            let session_gen = auth_store::session_generation();
            // Clear any previously decrypted private entries/subtree immediately on
            // event or account change so prior account state never flashes or persists.
            decrypted_private.set(false);
            subtree.set(None);
            let Some(ev) = viewer.event.peek().clone() else {
                hydrated_dir.set(None);
                return;
            };
            let Ok(mut dir) = parse_directory(&ev) else {
                hydrated_dir.set(None);
                return;
            };
            hydrated_dir.set(Some(dir.clone()));
            spawn(async move {
                let did_decrypt = directory_store::try_decrypt_directory_entries(&mut dir).await;
                if hydrate_guard.is_stale(token) || !auth_store::session_current(session_gen) {
                    return;
                }
                let (tree_node, _all) =
                    directory_store::fetch_directory_subtree(&dir, MAX_DIRECTORY_DEPTH).await;
                if !hydrate_guard.is_stale(token) && auth_store::session_current(session_gen) {
                    decrypted_private.set(did_decrypt);
                    hydrated_dir.set(Some(dir));
                    subtree.set(Some(tree_node));
                }
            });
        },
    ));

    let dir_opt = hydrated_dir.read().clone();
    let title = dir_opt
        .as_ref()
        .map(|d| d.display_name().to_string())
        .unwrap_or_else(|| "Directory".to_string());

    let author_hex = event_opt.as_ref().map(|ev| ev.pubkey.to_hex());
    if let Some(ref pk) = author_hex
        && profiles::get_profile_tracked(pk).is_none()
    {
        profiles::queue_profile_request(pk.clone());
    }
    let author_profile = author_hex.as_deref().and_then(profiles::get_profile_tracked);
    let author_name = author_profile
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .or_else(|| author_hex.as_deref().map(format_npub_short))
        .unwrap_or_default();
    let author_picture = author_profile.as_ref().and_then(|p| p.picture.clone());

    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player bg-background",
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "h-[52px] px-3 sm:px-4 flex items-center justify-between gap-3",
                    div { class: "flex items-center gap-2 min-w-0",
                        button {
                            r#type: "button",
                            class: "p-2 -ms-1 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition shrink-0 cursor-pointer",
                            aria_label: "Back to Publications",
                            onclick: move |_| {
                                nav.push(crate::route_paths::publications_home());
                            },
                            ArrowLeftIcon { class: "w-5 h-5".to_string() }
                        }
                        FolderIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                        h1 { class: "nb-font-editorial text-sm sm:text-base font-bold truncate",
                            "{title}"
                        }
                    }
                    div { class: "flex items-center gap-1 shrink-0",
                        button {
                            r#type: "button",
                            class: "p-2 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                            aria_label: "Refresh directory",
                            title: "Refresh",
                            onclick: move |_| viewer.refresh.call(()),
                            RefreshIcon { class: "w-4 h-4".to_string() }
                        }
                        button {
                            r#type: "button",
                            class: "p-2 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                            aria_label: "Share directory",
                            title: "Share",
                            onclick: move |_| show_share.set(true),
                            ShareIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                }
            }

            div { class: "max-w-3xl mx-auto px-4 py-6",
                if is_loading && event_opt.is_none() {
                    div { class: "py-20 flex flex-col items-center justify-center gap-3 text-muted-foreground",
                        SpinnerIcon { class: "w-6 h-6 animate-spin text-primary".to_string() }
                        p { class: "text-sm", "Loading directory…" }
                    }
                } else if let (Some(ev), Some(dir)) = (&event_opt, &dir_opt) {
                    div { class: "space-y-6",
                        div { class: "space-y-3 border-b border-border/70 pb-5",
                            div { class: "flex flex-wrap items-center gap-2 text-xs text-muted-foreground",
                                span { class: "px-2 py-0.5 rounded-full bg-primary/10 text-primary font-medium",
                                    "NKBIP-04 · Kind 30045"
                                }
                                span { class: "font-mono", "/{dir.d_tag}" }
                                span { "·" }
                                span { "{format_relative_time_ex(ev.created_at, true, true)}" }
                            }
                            h2 { class: "nb-font-editorial text-2xl font-bold tracking-tight text-foreground",
                                "{dir.display_name()}"
                            }
                            if let Some(ref pk) = author_hex {
                                div { class: "flex items-center gap-2",
                                    Link {
                                        to: crate::route_paths::profile(&(crate::utils::nips::nip19_urls::profile_route_id(pk))),
                                        class: "inline-flex items-center gap-2.5 hover:opacity-80 transition",
                                        UserAvatar {
                                            author_pubkey: Some(pk.clone()),
                                            name: author_name.clone(),
                                            picture: author_picture.clone(),
                                            class: "w-8 h-8 rounded-full".to_string(),
                                        }
                                        span { class: "text-sm font-medium text-foreground", "{author_name}" }
                                    }
                                    WotAuthorCue { author_pubkey: pk.clone() }
                                }
                            }
                            if dir.has_encrypted_content {
                                div { class: "flex items-center gap-2 px-3 py-2 rounded-xl bg-muted/60 text-xs text-muted-foreground",
                                    LockIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                    if *decrypted_private.read() {
                                        span { "Showing both public and decrypted NIP-44 private members." }
                                    } else {
                                        span { "Contains encrypted NIP-44 private members visible only to its author." }
                                    }
                                }
                            }
                        }

                        if let Some(ref root_node) = *subtree.read() {
                            if root_node.children.is_empty() {
                                div { class: "py-12 text-center rounded-2xl border border-dashed border-border text-sm text-muted-foreground",
                                    "No visible entries in this directory."
                                }
                            } else {
                                div { class: "rounded-2xl border border-border/60 bg-card divide-y divide-border/50 overflow-hidden",
                                    for (idx, child) in root_node.children.iter().enumerate() {
                                        DirectoryTreeRow {
                                            key: "{idx}-{child.coordinate}",
                                            node: child.clone(),
                                        }
                                    }
                                }
                            }
                        } else if dir.entries.is_empty() {
                            div { class: "py-12 text-center rounded-2xl border border-dashed border-border text-sm text-muted-foreground",
                                "No public entries in this directory."
                            }
                        }
                    }
                } else {
                    div { class: "py-16 text-center space-y-3",
                        FolderIcon { class: "w-12 h-12 mx-auto text-muted-foreground/60".to_string() }
                        h2 { class: "text-lg font-semibold", "Directory Not Found" }
                        if let Some(err) = error_msg {
                            p { class: "text-sm text-muted-foreground max-w-md mx-auto", "{err}" }
                        } else {
                            p { class: "text-sm text-muted-foreground max-w-md mx-auto",
                                "Could not locate this kind 30045 directory on connected or knowledge-base relays."
                            }
                        }
                    }
                }
            }

            if *show_share.read()
                && let Some(ref ev) = event_opt
            {
                ShareModal {
                    target: ShareTarget::event(ev, None),
                    on_close: move |_| show_share.set(false),
                }
            }
        }
    }
}

#[component]
fn DirectoryTreeRow(node: DirectoryTreeNode) -> Element {
    let mut expanded = use_signal(|| node.depth <= 1 && !node.children.is_empty());
    let has_children = !node.children.is_empty();
    let kind_badge = node
        .target_kind
        .map(content_label_for_kind)
        .unwrap_or("Event");
    let indent_px = node.depth.saturating_sub(1).min(6) * 20;
    let route = node_route(&node);
    let is_open = *expanded.read();

    rsx! {
        div {
            div {
                class: "flex items-center justify-between gap-2 px-4 py-3 hover:bg-accent/40 transition",
                style: "padding-left: {16 + indent_px}px;",
                div { class: "flex items-center gap-2.5 min-w-0 flex-1",
                    if has_children {
                        button {
                            r#type: "button",
                            aria_label: "Toggle subfolder",
                            class: "p-0.5 rounded hover:bg-accent text-muted-foreground cursor-pointer shrink-0",
                            onclick: move |_| expanded.set(!is_open),
                            ChevronDownIcon {
                                class: if is_open {
                                    "w-3.5 h-3.5 transition-transform".to_string()
                                } else {
                                    "w-3.5 h-3.5 transition-transform -rotate-90".to_string()
                                },
                            }
                        }
                    }
                    Link {
                        to: route,
                        class: "flex items-center gap-2.5 min-w-0 flex-1",
                        if node.is_directory {
                            FolderIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                        } else if node.target_kind == Some(30040) {
                            BookOpenIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                        } else {
                            FileTextIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                        }
                        span { class: "text-sm font-medium text-foreground truncate", "{node.name}" }
                    }
                    if node.is_private {
                        span { class: "inline-flex items-center gap-1 px-1.5 py-0.5 rounded-full bg-amber-500/12 text-amber-700 dark:text-amber-300 text-[10px] font-medium shrink-0",
                            LockIcon { class: "w-2.5 h-2.5".to_string() }
                            "Private"
                        }
                    }
                }
                span { class: "text-[11px] px-2 py-0.5 rounded-full bg-muted text-muted-foreground shrink-0",
                    "{kind_badge}"
                }
            }
            if has_children && is_open {
                for (idx, child) in node.children.iter().enumerate() {
                    DirectoryTreeRow {
                        key: "{idx}-{child.coordinate}",
                        node: child.clone(),
                    }
                }
            }
        }
    }
}
