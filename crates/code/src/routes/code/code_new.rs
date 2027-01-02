//! New Repository Page
//!
//! Create a new NIP-34 Git repository announcement (Kind 30617).
use crate::components::code::NostrUserPicker;
use crate::components::composer::{
    ComposerCard, ComposerField, ComposerShell, ComposerTagChips, ComposerWidth, NostrOptionsCaps,
    NostrOptionsState, NostrPublishOptionsBar,
};
use crate::components::icons;
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::services::git_hosting::publish_repository_with_extras;
use crate::stores::auth_store;
use crate::utils::nips::nip34::encode_repo_naddr;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr::types::url::RelayUrl;
use nostr_sdk::prelude::{Coordinate, Kind, PublicKey, Tag};
use std::time::Duration;

/// New repository page component
#[component]
pub fn CodeNew() -> Element {
    let mut repo_id = use_signal(String::new);
    let mut repo_id_touched = use_signal(|| false);
    let mut name = use_signal(String::new);
    let mut description = use_signal(String::new);
    let clone_urls = use_signal(|| vec![(0u64, String::new())]);
    let web_urls = use_signal(|| vec![(0u64, String::new())]);
    let relays = use_signal(|| vec![(0u64, String::new())]);
    let mut maintainer_pubkeys = use_signal(Vec::<String>::new);
    let topics = use_signal(Vec::<String>::new);
    let nostr_opts = use_signal(NostrOptionsState::default);
    let mut is_publishing = use_signal(|| false);
    let mut error_message = use_signal(|| None::<String>);
    let toast = consume_toast();
    let nav = use_navigator();

    let content_hash = use_memo(move || {
        let join_list = |sig: Signal<Vec<(u64, String)>>| {
            sig.read()
                .iter()
                .map(|(_, s)| s.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let clone_str = join_list(clone_urls);
        let web_str = join_list(web_urls);
        let relays_str = join_list(relays);
        let maint_str = maintainer_pubkeys.read().join(",");
        let topics_joined = topics.read().join(",");
        calculate_multi_hash(&[
            &repo_id.read(),
            &name.read(),
            &description.read(),
            &topics_joined,
            &clone_str,
            &web_str,
            &relays_str,
            &maint_str,
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);

    use_effect(move || {
        let name_val = name.read().clone();
        if !name_val.is_empty() && !*repo_id_touched.read() {
            let slug = name_val
                .to_lowercase()
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' {
                        c
                    } else {
                        '-'
                    }
                })
                .collect::<String>()
                .split('-')
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("-");
            repo_id.set(slug);
        }
    });

    let handle_submit = move |_| {
        if *is_publishing.peek() {
            return;
        }
        is_publishing.set(true);

        let id_val = repo_id.read().trim().to_string();
        let name_val = name.read().clone();
        let desc_val = description.read().clone();
        let clone_val: Vec<String> = clone_urls.read().iter().map(|(_, s)| s.clone()).collect();
        let web_val: Vec<String> = web_urls.read().iter().map(|(_, s)| s.clone()).collect();
        let relay_val: Vec<String> = relays.read().iter().map(|(_, s)| s.clone()).collect();
        let maint_val = maintainer_pubkeys.read().clone();
        let topics_val = topics.read().clone();
        let opts_val = nostr_opts.read().to_publish_options();

        spawn(async move {
            if id_val.is_empty() {
                error_message.set(Some("Repository ID is required".to_string()));
                is_publishing.set(false);
                return;
            }

            let is_valid_kebab = !id_val.is_empty()
                && !id_val.starts_with('-')
                && !id_val.ends_with('-')
                && !id_val.contains("--")
                && id_val
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
            if !is_valid_kebab {
                error_message.set(Some(
                    "Repository ID must be lowercase alphanumeric with hyphens (kebab-case)"
                        .to_string(),
                ));
                is_publishing.set(false);
                return;
            }

            error_message.set(None);

            let clone_list: Vec<&str> = clone_val
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect();

            let web_list: Vec<&str> = web_val
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect();

            for url in &clone_list {
                let is_scp_ssh = if !url.contains("://") {
                    if let Some(at_pos) = url.find('@') {
                        if let Some(colon_rel) = url[at_pos + 1..].find(':') {
                            let colon = at_pos + 1 + colon_rel;
                            at_pos > 0 && colon > at_pos + 1 && colon + 1 < url.len()
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                } else {
                    false
                };
                if !is_scp_ssh {
                    match url::Url::parse(url) {
                        Ok(parsed)
                            if ["http", "https", "git", "ssh"].contains(&parsed.scheme()) => {}
                        Ok(_) => {
                            error_message.set(Some(format!(
                                "Unsupported URL scheme in clone URL: '{url}'"
                            )));
                            is_publishing.set(false);
                            return;
                        }
                        Err(_) => {
                            error_message.set(Some(format!("Invalid clone URL: '{url}'")));
                            is_publishing.set(false);
                            return;
                        }
                    }
                }
            }

            for url in &web_list {
                match url::Url::parse(url) {
                    Ok(parsed) if parsed.scheme() == "http" || parsed.scheme() == "https" => {}
                    _ => {
                        error_message.set(Some(format!(
                            "Invalid web URL: '{url}' (must be http or https)"
                        )));
                        is_publishing.set(false);
                        return;
                    }
                }
            }

            let relay_list: Vec<&str> = relay_val
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect();

            for relay in &relay_list {
                if RelayUrl::parse(relay).is_err() {
                    error_message.set(Some(format!(
                        "Invalid relay URL: '{relay}'. Must start with wss:// or ws://"
                    )));
                    is_publishing.set(false);
                    return;
                }
            }

            let mut maintainers = Vec::new();
            for input in &maint_val {
                let trimmed = input.trim();
                if !trimmed.is_empty() {
                    match PublicKey::parse(trimmed) {
                        Ok(pk) => maintainers.push(pk),
                        Err(e) => {
                            error_message.set(Some(format!("Invalid pubkey '{trimmed}': {e}")));
                            is_publishing.set(false);
                            return;
                        }
                    }
                }
            }

            let name_opt = (!name_val.trim().is_empty()).then_some(name_val.trim());
            let desc_opt = (!desc_val.trim().is_empty()).then_some(desc_val.trim());

            let mut extra_tags: Vec<Tag> = topics_val
                .iter()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .map(Tag::hashtag)
                .collect();
            extra_tags.extend(opts_val.to_nostr_tags());

            match publish_repository_with_extras(
                &id_val,
                name_opt,
                desc_opt,
                &clone_list,
                &web_list,
                &relay_list,
                &maintainers,
                &extra_tags,
            )
            .await
            {
                Ok(_event_id) => {
                    unsaved.mark_saved(*content_hash.read());
                    is_publishing.set(false);
                    toast.success(
                        "Repository created successfully".to_string(),
                        ToastOptions::new().duration(Duration::from_secs(3)),
                    );
                    if let Some(pk_hex) = auth_store::get_pubkey()
                        && let Ok(pk) = PublicKey::parse(&pk_hex)
                    {
                        let coordinate =
                            Coordinate::new(Kind::GitRepoAnnouncement, pk).identifier(&id_val);
                        let relay_urls: Vec<RelayUrl> = relay_list
                            .iter()
                            .filter_map(|r| RelayUrl::parse(r).ok())
                            .collect();
                        if let Ok(naddr) = encode_repo_naddr(&coordinate, &relay_urls) {
                            nav.push(crate::route_paths::address(&(naddr)));
                            return;
                        }
                    }
                    nav.push(crate::route_paths::code_home());
                }
                Err(e) => {
                    error_message.set(Some(e));
                    is_publishing.set(false);
                }
            }
        });
    };

    let can_submit = !repo_id.read().trim().is_empty() && !*is_publishing.read();

    let preview_tags = {
        let mut tags = Vec::new();
        let id = repo_id.read().trim().to_string();
        if !id.is_empty() {
            tags.push(vec!["d".to_string(), id]);
        }
        let n = name.read().trim().to_string();
        if !n.is_empty() {
            tags.push(vec!["name".to_string(), n]);
        }
        for t in topics.read().iter() {
            tags.push(vec!["t".to_string(), t.to_lowercase()]);
        }
        tags
    };

    rsx! {
        ComposerShell {
            action_icon: Some(rsx! { crate::components::icons::CodeBracketIcon { class: "w-4 h-4".to_string() } }),
            auth_icon: Some(rsx! { crate::components::icons::CodeBracketIcon { class: "w-7 h-7".to_string() } }),
            action_accent: Some("text-slate-600 dark:text-slate-300"),
            title: "New Repository".to_string(),
            subtitle: Some("NIP-34 Kind 30617 · Git repository announcement".to_string()),
            width: ComposerWidth::Standard,
            back_route: Some(crate::route_paths::code_home().into()),
            submit_label: "Create Repository".to_string(),
            submitting_label: "Publishing…".to_string(),
            can_submit,
            is_submitting: *is_publishing.read(),
            on_submit: handle_submit,
            error: error_message.read().clone(),
            on_dismiss_error: move |_| error_message.set(None),
            has_unsaved_changes: *unsaved.is_dirty.read(),

            ComposerCard {
                title: Some("Repository Identity".to_string()),
                description: Some("Published as a decentralized NIP-34 Kind 30617 announcement for issues, patches, and pull requests.".to_string()),

                ComposerField { label: "Display Name (optional)".to_string(),
                    input {
                        class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                        r#type: "text",
                        placeholder: "e.g., My Awesome Project",
                        value: "{name}",
                        oninput: move |e| name.set(e.value()),
                    }
                }

                ComposerField {
                    label: "Repository ID".to_string(),
                    required: true,
                    helper: Some("Unique kebab-case identifier (auto-generated from display name).".to_string()),
                    input {
                        class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl font-mono text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                        r#type: "text",
                        placeholder: "e.g., my-awesome-project",
                        value: "{repo_id}",
                        oninput: move |e| {
                            repo_id_touched.set(!e.value().trim().is_empty());
                            repo_id.set(e.value());
                        },
                    }
                }

                ComposerField { label: "Description (optional)".to_string(),
                    textarea {
                        class: "w-full h-24 px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50 resize-y",
                        placeholder: "Describe your repository...",
                        value: "{description}",
                        oninput: move |e| description.set(e.value()),
                    }
                }

                ComposerField { label: "Topics".to_string(),
                    ComposerTagChips {
                        tags: topics,
                        placeholder: "rust, nostr, git…".to_string(),
                        suggestions: vec![
                            "nostr".to_string(),
                            "rust".to_string(),
                            "bitcoin".to_string(),
                            "git".to_string(),
                            "open-source".to_string(),
                        ],
                    }
                }
            }

            ComposerCard {
                title: Some("Git Remotes, Relays & Maintainers".to_string()),
                description: Some("Optional clone URLs, web viewers, NIP-34 relays, and co-maintainers.".to_string()),

                DynamicListField {
                    label: "Clone URLs",
                    placeholder: "git@host:org/repo.git or https://example.com/user/repo.git",
                    values: clone_urls,
                }

                DynamicListField {
                    label: "Web URLs",
                    placeholder: "https://example.com/repo",
                    values: web_urls,
                }

                DynamicListField {
                    label: "Relays",
                    placeholder: "wss://relay.example.com",
                    values: relays,
                }

                ComposerField {
                    label: "Maintainers (optional)".to_string(),
                    helper: Some("Search Nostr profiles or paste npub / hex pubkey to add co-maintainers.".to_string()),
                    NostrUserPicker {
                        selected: maintainer_pubkeys,
                        placeholder: "Search co-maintainers or paste npub...".to_string(),
                        on_change: move |list: Vec<String>| maintainer_pubkeys.set(list),
                    }
                }
            }

            NostrPublishOptionsBar {
                state: nostr_opts,
                caps: NostrOptionsCaps::CODE,
                event_kind: 30617,
                preview_tags,
                disabled: *is_publishing.read(),
            }
        }
    }
}

#[derive(Props, Clone, PartialEq)]
struct DynamicListFieldProps {
    label: &'static str,
    placeholder: &'static str,
    values: Signal<Vec<(u64, String)>>,
}

#[component]
fn DynamicListField(props: DynamicListFieldProps) -> Element {
    let mut values = props.values;
    let mut next_id = use_signal(|| values.peek().iter().map(|(id, _)| *id).max().unwrap_or(0) + 1);

    let add_item = move |_| {
        let id = *next_id.peek();
        next_id.set(id + 1);
        values.write().push((id, String::new()));
    };

    let mut remove_item = move |target_id: u64| {
        let mut w = values.write();
        if w.len() > 1 {
            w.retain(|(id, _)| *id != target_id);
        } else {
            w[0].1 = String::new();
        }
    };

    let mut update_item = move |target_id: u64, value: String| {
        let mut w = values.write();
        if let Some(entry) = w.iter_mut().find(|(id, _)| *id == target_id) {
            entry.1 = value;
        }
    };

    rsx! {
        div {
            label { class: "block text-sm font-medium mb-2",
                "{props.label} "
                span { class: "text-muted-foreground font-normal", "(optional)" }
            }
            div { class: "space-y-2",
                for (id, value) in values.read().iter() {
                    div { key: "{id}", class: "flex items-center gap-2",
                        input {
                            class: "flex-1 px-3 py-2 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                            r#type: "text",
                            placeholder: "{props.placeholder}",
                            value: "{value}",
                            oninput: {
                                let id = *id;
                                move |e| update_item(id, e.value())
                            },
                        }
                        button {
                            class: if values.read().len() <= 1 {
                                "p-1.5 rounded-lg transition text-muted-foreground opacity-30 cursor-not-allowed"
                            } else {
                                "p-1.5 hover:bg-accent rounded-lg transition text-muted-foreground hover:text-destructive cursor-pointer"
                            },
                            r#type: "button",
                            aria_label: "Remove item",
                            disabled: values.read().len() <= 1,
                            onclick: {
                                let id = *id;
                                move |_| remove_item(id)
                            },
                            icons::XIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                }
                button {
                    class: "flex items-center gap-1.5 text-xs font-medium text-primary hover:underline cursor-pointer",
                    r#type: "button",
                    onclick: add_item,
                    icons::PlusIcon { class: "w-3.5 h-3.5".to_string() }
                    "Add"
                }
            }
        }
    }
}
