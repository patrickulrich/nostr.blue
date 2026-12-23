//! Repository Settings Page
//!
//! Manage NIP-34 repository metadata, multi-URL clone/web endpoints, relays,
//! maintainers, topics, zap splits, milestones, visibility flags, merge policy,
//! and real soft-delete + NIP-09 deletion while preserving all unknown raw tags.
use crate::components::code::CodeRepoShell;
use crate::components::icons;
use crate::components::{ApiAuthRequiredState, ConfirmModal};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::routes::Route;
use crate::services::git_hosting::milestones::{
    generate_milestone_id, milestones_to_tags, Milestone,
};
use crate::services::git_hosting::{
    delete_repository, fetch_repository_fresh, publish_repository_preserving_tags,
};
use crate::stores::{auth_store, nostr_client};
use crate::utils::format::format_npub_short;
use crate::utils::nip34::{decode_naddr, Repository};
use dioxus::prelude::*;
use nostr_sdk::prelude::{PublicKey, RelayUrl, Tag};

#[component]
pub fn CodeRepoSettings(naddr: String) -> Element {
    let auth = auth_store::AUTH_STATE.read();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let nav = use_navigator();
    let mut repo_result = use_signal(|| None::<Result<Repository, String>>);
    let repo_gen = use_stale_guard();
    let mut form_initialized = use_signal(|| false);

    let mut repo_name = use_signal(String::new);
    let mut repo_description = use_signal(String::new);
    let mut clone_urls_list = use_signal(Vec::<String>::new);
    let mut new_clone_url = use_signal(String::new);
    let mut web_urls_list = use_signal(Vec::<String>::new);
    let mut new_web_url = use_signal(String::new);
    let mut relay_list = use_signal(Vec::<String>::new);
    let mut new_relay_url = use_signal(String::new);
    let mut maintainer_list = use_signal(Vec::<String>::new);
    let mut new_maintainer = use_signal(String::new);
    let mut public_read = use_signal(|| true);
    let mut public_write = use_signal(|| false);

    let mut is_saving = use_signal(|| false);
    let mut save_error = use_signal(|| None::<String>);
    let mut save_success = use_signal(|| false);
    let mut show_delete_confirm = use_signal(|| false);
    let mut is_deleting = use_signal(|| false);

    let mut zap_splits = use_signal(Vec::<(String, String, u32)>::new);
    let mut new_split_pubkey = use_signal(String::new);
    let mut new_split_weight = use_signal(|| 50u32);
    let mut milestones = use_signal(Vec::<Milestone>::new);
    let mut new_milestone_name = use_signal(String::new);
    let mut required_approvals = use_signal(|| 0u32);
    let mut topics_list = use_signal(Vec::<String>::new);
    let mut new_topic = use_signal(String::new);

    let content_hash = use_memo(move || {
        let name = repo_name.read();
        let desc = repo_description.read();
        let clones = clone_urls_list.read().join("\0");
        let webs = web_urls_list.read().join("\0");
        let relays = relay_list.read().join("\0");
        let maints = maintainer_list.read().join("\0");
        let splits = zap_splits
            .read()
            .iter()
            .map(|(p, r, w)| format!("{p}:{r}:{w}"))
            .collect::<Vec<_>>()
            .join("\0");
        let ms = milestones
            .read()
            .iter()
            .map(|m| m.name.as_str())
            .collect::<Vec<_>>()
            .join("\0");
        let req = required_approvals.read().to_string();
        let topics = topics_list.read().join("\0");
        let vis = format!("{}:{}", *public_read.read(), *public_write.read());
        calculate_multi_hash(&[
            &name, &desc, &clones, &webs, &relays, &maints, &splits, &ms, &req, &topics, &vis,
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);

    // Fetch fresh repo on naddr change
    use_effect(use_reactive(&naddr, move |n| {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        let generation = repo_gen.bump();
        repo_result.set(None);
        form_initialized.set(false);
        save_error.set(None);
        save_success.set(false);
        show_delete_confirm.set(false);
        is_deleting.set(false);
        spawn(async move {
            let result = fetch_repository_fresh(&n).await;
            if repo_gen.current() == generation {
                repo_result.set(Some(result));
            }
        });
    }));

    // Hydrate form signals inside use_effect (NEVER mutate signals in render body)
    use_effect(move || {
        if *form_initialized.peek() {
            return;
        }
        let Some(Ok(r)) = repo_result.read().as_ref().cloned() else {
            return;
        };
        repo_name.set(r.name.clone().unwrap_or_default());
        repo_description.set(r.description.clone().unwrap_or_default());
        clone_urls_list.set(r.clone.clone());
        web_urls_list.set(r.web.clone());
        relay_list.set(r.relays.clone());
        maintainer_list.set(r.maintainers.clone());
        public_read.set(r.public_read);
        public_write.set(r.public_write);
        if !r.zap_splits.is_empty() {
            zap_splits.set(r.zap_splits.clone());
        } else {
            zap_splits.set(vec![(r.pubkey.clone(), String::new(), 100)]);
        }
        milestones.set(r.milestones.clone());
        required_approvals.set(r.required_approvals);
        topics_list.set(r.topics.clone());
        form_initialized.set(true);
        unsaved.mark_saved(*content_hash.peek());
    });

    let is_owner = repo_result
        .read()
        .as_ref()
        .and_then(|res| res.as_ref().ok())
        .is_some_and(|r| {
            auth.pubkey
                .as_deref()
                .is_some_and(|pk| pk.eq_ignore_ascii_case(&r.pubkey))
        });

    if !auth.is_authenticated {
        return rsx! {
            ApiAuthRequiredState {
                description: Some("Connect with your Nostr identity to manage repository settings.".to_string()),
                back_to: Some(Route::AddressViewer { address: naddr.clone() }),
                back_label: "Back to Repository".to_string(),
            }
        };
    }
    if !is_owner && matches!(repo_result.read().as_ref(), Some(Ok(_))) {
        return rsx! {
            NotOwnerState { naddr: naddr.clone() }
        };
    }

    let handle_save = move |_| {
        if *is_saving.peek() || !*nostr_client::HAS_SIGNER.peek() {
            return;
        }
        let Some(Ok(repo_data)) = repo_result.read().as_ref().cloned() else {
            return;
        };
        let name = repo_name.read().clone();
        let description = repo_description.read().clone();
        let clones_snapshot = clone_urls_list.read().clone();
        let webs_snapshot = web_urls_list.read().clone();
        let relay_snapshot = relay_list.read().clone();
        for relay in &relay_snapshot {
            if RelayUrl::parse(relay).is_err() {
                save_error.set(Some(format!(
                    "Invalid relay URL: '{relay}'. Must start with wss:// or ws://"
                )));
                return;
            }
        }
        let splits_snapshot = zap_splits.read().clone();
        for (pubkey, _, _) in &splits_snapshot {
            if PublicKey::parse(pubkey).is_err() {
                save_error.set(Some(format!("Invalid pubkey in zap splits: '{pubkey}'")));
                return;
            }
        }
        let total_weight: u32 = splits_snapshot.iter().map(|(_, _, w)| *w).sum();
        if !splits_snapshot.is_empty() && total_weight != 100 {
            save_error.set(Some(format!(
                "Zap split weights must total 100% (currently {total_weight}%)"
            )));
            return;
        }

        let maintainer_snapshot = maintainer_list.read().clone();
        let maintainer_keys: Vec<PublicKey> = match maintainer_snapshot
            .iter()
            .map(|s| PublicKey::parse(s))
            .collect::<Result<Vec<_>, _>>()
        {
            Ok(keys) => keys,
            Err(e) => {
                save_error.set(Some(format!("Invalid maintainer key: {e}")));
                return;
            }
        };
        let milestones_snapshot = milestones.read().clone();
        let topics_snapshot = topics_list.read().clone();
        let req_approvals = *required_approvals.read();
        let pr_flag = *public_read.read();
        let pw_flag = *public_write.read();

        is_saving.set(true);
        save_error.set(None);
        save_success.set(false);
        spawn(async move {
            let clone_refs: Vec<&str> = clones_snapshot.iter().map(String::as_str).collect();
            let web_refs: Vec<&str> = webs_snapshot.iter().map(String::as_str).collect();
            let relay_refs: Vec<&str> = relay_snapshot.iter().map(String::as_str).collect();
            let name_opt = (!name.trim().is_empty()).then_some(name.trim());
            let desc_opt = (!description.trim().is_empty()).then_some(description.trim());

            let mut managed_extra_tags: Vec<Tag> = Vec::new();
            // Always emit standard 4-element NIP-57 zap tags: ["zap", hex, relay_or_empty, weight]
            let default_relay = relay_snapshot.first().cloned().unwrap_or_default();
            for (pubkey, relay, weight) in &splits_snapshot {
                if let Ok(pk) = PublicKey::parse(pubkey) {
                    let relay_val = if !relay.is_empty() && RelayUrl::parse(relay).is_ok() {
                        relay.clone()
                    } else if !default_relay.is_empty() && RelayUrl::parse(&default_relay).is_ok() {
                        default_relay.clone()
                    } else {
                        String::new()
                    };
                    managed_extra_tags.push(Tag::custom(
                        "zap",
                        [pk.to_hex(), relay_val, weight.to_string()],
                    ));
                }
            }
            for tag_values in milestones_to_tags(&milestones_snapshot) {
                if tag_values.len() >= 2 {
                    managed_extra_tags
                        .push(Tag::custom(tag_values[0].clone(), tag_values[1..].to_vec()));
                }
            }
            for topic in &topics_snapshot {
                let lowered = topic.trim().to_ascii_lowercase();
                if !lowered.is_empty() {
                    managed_extra_tags.push(Tag::hashtag(lowered));
                }
            }
            if req_approvals > 0 {
                managed_extra_tags.push(Tag::custom(
                    "required-approvals",
                    [req_approvals.to_string()],
                ));
            }

            match publish_repository_preserving_tags(
                &repo_data,
                name_opt,
                desc_opt,
                &clone_refs,
                &web_refs,
                &relay_refs,
                &maintainer_keys,
                &managed_extra_tags,
                Some(pr_flag),
                Some(pw_flag),
            )
            .await
            {
                Ok(_) => {
                    unsaved.mark_saved(*content_hash.peek());
                    save_success.set(true);
                }
                Err(e) => {
                    save_error.set(Some(e));
                }
            }
            is_saving.set(false);
        });
    };

    let naddr_for_delete = naddr.clone();
    let handle_delete_confirm = move |_| {
        if *is_deleting.peek() || !*nostr_client::HAS_SIGNER.peek() {
            return;
        }
        let Ok(coord) = decode_naddr(&naddr_for_delete) else {
            save_error.set(Some("Invalid repository coordinate".to_string()));
            show_delete_confirm.set(false);
            return;
        };
        is_deleting.set(true);
        save_error.set(None);
        spawn(async move {
            match delete_repository(&coord).await {
                Ok(()) => {
                    show_delete_confirm.set(false);
                    is_deleting.set(false);
                    let _ = nav.push(Route::CodeRepositories {});
                }
                Err(e) => {
                    save_error.set(Some(format!("Failed to delete repository: {e}")));
                    show_delete_confirm.set(false);
                    is_deleting.set(false);
                }
            }
        });
    };

    let repo_id = repo_result
        .read()
        .as_ref()
        .and_then(|r| r.as_ref().ok())
        .map(|r| r.id.clone())
        .unwrap_or_default();

    rsx! {
        CodeRepoShell {
            naddr: naddr.clone(),
            title: "Settings".to_string(),
            subtitle: (!repo_id.is_empty()).then_some(repo_id.clone()),
            title_icon: Some(rsx! { icons::SettingsIcon { class: "w-4 h-4".to_string() } }),
            active_tab: Some("settings".to_string()),
            is_owner: true,
            max_width: "max-w-2xl".to_string(),
            trailing: Some(rsx! {
                button {
                    r#type: "button",
                    class: "px-3.5 py-1.5 text-xs font-semibold bg-primary text-primary-foreground rounded-full hover:bg-primary/90 transition disabled:opacity-50 disabled:cursor-not-allowed flex items-center gap-1.5 cursor-pointer",
                    disabled: *is_saving.read() || !has_signer,
                    onclick: handle_save,
                    if *is_saving.read() {
                        icons::SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                        "Saving…"
                    } else {
                        "Save Changes"
                    }
                }
            }),
            div { class: "space-y-6",
                if !has_signer {
                    div { class: "p-3 bg-amber-500/10 border border-amber-500/20 rounded-lg text-amber-700 dark:text-amber-400 text-sm",
                        "Connect a signer to save or delete this repository."
                    }
                }
                if *save_success.read() {
                    div { class: "p-4 bg-emerald-500/10 border border-emerald-500/20 rounded-lg text-emerald-700 dark:text-emerald-400 text-sm flex items-center gap-2",
                        icons::CheckCircleIcon { class: "w-4 h-4".to_string() }
                        "Settings saved successfully!"
                    }
                }
                if let Some(error) = save_error.read().as_ref() {
                    div { class: "p-4 bg-destructive/10 border border-destructive/20 rounded-lg text-destructive text-sm",
                        "{error}"
                    }
                }
                match &*repo_result.read() {
                    None => rsx! { LoadingSkeleton {} },
                    Some(Err(e)) => rsx! {
                        div { class: "p-4 bg-destructive/10 border border-destructive/20 rounded-lg text-destructive text-sm",
                            "Failed to load repository: {e}"
                        }
                    },
                    Some(Ok(_)) => rsx! {
                        // General
                        div { class: "space-y-4",
                            h2 { class: "font-semibold text-lg", "General" }
                            div {
                                label { class: "block text-sm font-medium mb-2", "Repository ID" }
                                input {
                                    class: "w-full px-3 py-2 bg-muted rounded-lg text-sm font-mono text-muted-foreground cursor-not-allowed",
                                    r#type: "text",
                                    value: "{repo_id}",
                                    disabled: true,
                                }
                                p { class: "text-xs text-muted-foreground mt-1",
                                    "This is your repository's unique NIP-34 identifier (d-tag) and cannot be changed."
                                }
                            }
                            div {
                                label { class: "block text-sm font-medium mb-2", "Display Name" }
                                input {
                                    class: "w-full px-3 py-2 bg-muted rounded-lg text-sm focus:outline-hidden focus:ring-2 focus:ring-primary",
                                    r#type: "text",
                                    placeholder: "My Project",
                                    value: "{repo_name}",
                                    oninput: move |e| repo_name.set(e.value()),
                                }
                            }
                            div {
                                label { class: "block text-sm font-medium mb-2", "Description" }
                                textarea {
                                    class: "w-full h-24 px-3 py-2 bg-muted rounded-lg text-sm focus:outline-hidden focus:ring-2 focus:ring-primary resize-y",
                                    placeholder: "A brief description of your project...",
                                    value: "{repo_description}",
                                    oninput: move |e| repo_description.set(e.value()),
                                }
                            }
                            div { class: "flex flex-wrap gap-6 pt-1",
                                label { class: "inline-flex items-center gap-2 text-sm cursor-pointer",
                                    input {
                                        r#type: "checkbox",
                                        checked: *public_read.read(),
                                        onchange: move |e| public_read.set(e.checked()),
                                    }
                                    "Public Read"
                                }
                                label { class: "inline-flex items-center gap-2 text-sm cursor-pointer",
                                    input {
                                        r#type: "checkbox",
                                        checked: *public_write.read(),
                                        onchange: move |e| public_write.set(e.checked()),
                                    }
                                    "Public Write"
                                }
                            }
                        }

                        // Multi-URL Clone & Web URLs
                        div { class: "space-y-4 pt-6 border-t border-border",
                            h2 { class: "font-semibold text-lg", "Clone & Web URLs" }
                            div { class: "space-y-2",
                                label { class: "block text-sm font-medium", "Clone URLs" }
                                for url in clone_urls_list.read().iter() {
                                    {
                                        let target = url.clone();
                                        rsx! {
                                            div {
                                                key: "{target}",
                                                class: "flex items-center gap-2 p-2 bg-muted rounded-lg group",
                                                span { class: "flex-1 text-sm font-mono truncate", "{target}" }
                                                button {
                                                    r#type: "button",
                                                    class: "p-1 text-muted-foreground hover:text-destructive hover:bg-accent rounded opacity-100 sm:opacity-0 sm:group-hover:opacity-100 transition",
                                                    aria_label: "Remove clone URL",
                                                    onclick: move |_| {
                                                        clone_urls_list.write().retain(|u| u != &target);
                                                    },
                                                    icons::CloseIcon { class: "w-4 h-4".to_string() }
                                                }
                                            }
                                        }
                                    }
                                }
                                div { class: "flex gap-2",
                                    input {
                                        class: "flex-1 px-3 py-2 bg-muted rounded-lg text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-primary",
                                        r#type: "text",
                                        placeholder: "https://example.com/user/repo.git or git@host:org/repo.git",
                                        value: "{new_clone_url}",
                                        oninput: move |e| new_clone_url.set(e.value()),
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg text-sm hover:opacity-90 transition disabled:opacity-50",
                                        disabled: new_clone_url.read().trim().is_empty(),
                                        onclick: move |_| {
                                            let u = new_clone_url.read().trim().to_string();
                                            if !u.is_empty() && !clone_urls_list.read().contains(&u) {
                                                clone_urls_list.write().push(u);
                                                new_clone_url.set(String::new());
                                            }
                                        },
                                        "Add"
                                    }
                                }
                            }
                            div { class: "space-y-2",
                                label { class: "block text-sm font-medium", "Web URLs" }
                                for url in web_urls_list.read().iter() {
                                    {
                                        let target = url.clone();
                                        rsx! {
                                            div {
                                                key: "{target}",
                                                class: "flex items-center gap-2 p-2 bg-muted rounded-lg group",
                                                span { class: "flex-1 text-sm font-mono truncate", "{target}" }
                                                button {
                                                    r#type: "button",
                                                    class: "p-1 text-muted-foreground hover:text-destructive hover:bg-accent rounded opacity-100 sm:opacity-0 sm:group-hover:opacity-100 transition",
                                                    aria_label: "Remove web URL",
                                                    onclick: move |_| {
                                                        web_urls_list.write().retain(|u| u != &target);
                                                    },
                                                    icons::CloseIcon { class: "w-4 h-4".to_string() }
                                                }
                                            }
                                        }
                                    }
                                }
                                div { class: "flex gap-2",
                                    input {
                                        class: "flex-1 px-3 py-2 bg-muted rounded-lg text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-primary",
                                        r#type: "text",
                                        placeholder: "https://example.com/user/repo",
                                        value: "{new_web_url}",
                                        oninput: move |e| new_web_url.set(e.value()),
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg text-sm hover:opacity-90 transition disabled:opacity-50",
                                        disabled: new_web_url.read().trim().is_empty(),
                                        onclick: move |_| {
                                            let u = new_web_url.read().trim().to_string();
                                            if !u.is_empty() && !web_urls_list.read().contains(&u) {
                                                web_urls_list.write().push(u);
                                                new_web_url.set(String::new());
                                            }
                                        },
                                        "Add"
                                    }
                                }
                            }
                        }

                        // Relays section
                        div { class: "space-y-4 pt-6 border-t border-border",
                            h2 { class: "font-semibold text-lg flex items-center gap-2",
                                "Relays"
                                span { class: "text-xs text-muted-foreground bg-muted px-2 py-0.5 rounded-full",
                                    "{relay_list.read().len()}"
                                }
                            }
                            div { class: "space-y-2",
                                for relay in relay_list.read().iter() {
                                    {
                                        let target = relay.clone();
                                        rsx! {
                                            div {
                                                key: "{target}",
                                                class: "flex items-center gap-2 p-2 bg-muted rounded-lg group",
                                                span { class: "flex-1 text-sm font-mono truncate", "{target}" }
                                                button {
                                                    r#type: "button",
                                                    class: "p-1 text-muted-foreground hover:text-destructive hover:bg-accent rounded opacity-100 sm:opacity-0 sm:group-hover:opacity-100 transition",
                                                    aria_label: "Remove relay",
                                                    onclick: move |_| {
                                                        relay_list.write().retain(|r| r != &target);
                                                    },
                                                    icons::CloseIcon { class: "w-4 h-4".to_string() }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            div { class: "flex gap-2",
                                input {
                                    class: "flex-1 px-3 py-2 bg-muted rounded-lg text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-primary",
                                    r#type: "text",
                                    placeholder: "wss://relay.ngit.dev",
                                    value: "{new_relay_url}",
                                    oninput: move |e| new_relay_url.set(e.value()),
                                }
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg text-sm hover:opacity-90 transition disabled:opacity-50",
                                    disabled: new_relay_url.read().trim().is_empty() || RelayUrl::parse(new_relay_url.read().trim()).is_err(),
                                    onclick: move |_| {
                                        let url = new_relay_url.read().trim().to_string();
                                        if !url.is_empty() && RelayUrl::parse(&url).is_ok() && !relay_list.read().contains(&url) {
                                            relay_list.write().push(url);
                                            new_relay_url.set(String::new());
                                        }
                                    },
                                    "Add"
                                }
                            }
                        }

                        // Maintainers section
                        div { class: "space-y-4 pt-6 border-t border-border",
                            h2 { class: "font-semibold text-lg flex items-center gap-2",
                                "Maintainers"
                                span { class: "text-xs text-muted-foreground bg-muted px-2 py-0.5 rounded-full",
                                    "{maintainer_list.read().len()}"
                                }
                            }
                            div { class: "space-y-2",
                                for pubkey in maintainer_list.read().iter() {
                                    {
                                        let target = pubkey.clone();
                                        let display_name =
                                            crate::stores::profiles::get_cached_profile_tracked(&target)
                                                .and_then(|p| p.resolved_name())
                                                .unwrap_or_else(|| format_npub_short(&target));
                                        let npub_short = format_npub_short(&target);
                                        rsx! {
                                            div {
                                                key: "{target}",
                                                class: "flex items-center gap-2 p-2 bg-muted rounded-lg group",
                                                icons::UserRoundIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                                                div { class: "flex-1 min-w-0",
                                                    span { class: "text-sm font-medium truncate block", "{display_name}" }
                                                    span { class: "text-xs text-muted-foreground font-mono truncate block", "{npub_short}" }
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "p-1 text-muted-foreground hover:text-destructive hover:bg-accent rounded opacity-100 sm:opacity-0 sm:group-hover:opacity-100 transition",
                                                    aria_label: "Remove maintainer",
                                                    onclick: move |_| {
                                                        maintainer_list.write().retain(|m| m != &target);
                                                    },
                                                    icons::CloseIcon { class: "w-4 h-4".to_string() }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            div { class: "flex gap-2",
                                input {
                                    class: "flex-1 px-3 py-2 bg-muted rounded-lg text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-primary",
                                    r#type: "text",
                                    placeholder: "npub or hex pubkey",
                                    value: "{new_maintainer}",
                                    oninput: move |e| new_maintainer.set(e.value()),
                                }
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg text-sm hover:opacity-90 transition disabled:opacity-50",
                                    disabled: new_maintainer.read().trim().is_empty(),
                                    onclick: move |_| {
                                        let key = new_maintainer.read().trim().to_string();
                                        if let Ok(pk) = PublicKey::parse(&key) {
                                            let hex = pk.to_hex();
                                            if !maintainer_list.read().contains(&hex) {
                                                maintainer_list.write().push(hex);
                                                new_maintainer.set(String::new());
                                            }
                                        } else {
                                            save_error.set(Some("Invalid public key. Enter a valid npub or hex pubkey.".to_string()));
                                        }
                                    },
                                    "Add"
                                }
                            }
                        }

                        // Topics section
                        div { class: "space-y-4 pt-6 border-t border-border",
                            h2 { class: "font-semibold text-lg flex items-center gap-2",
                                "Topics"
                                span { class: "text-xs text-muted-foreground bg-muted px-2 py-0.5 rounded-full",
                                    "{topics_list.read().len()}"
                                }
                            }
                            div { class: "flex flex-wrap gap-2",
                                for topic in topics_list.read().iter() {
                                    {
                                        let target = topic.clone();
                                        rsx! {
                                            span {
                                                key: "{target}",
                                                class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-primary/10 text-primary text-sm",
                                                "{target}"
                                                button {
                                                    r#type: "button",
                                                    class: "ml-1 text-primary/60 hover:text-destructive transition",
                                                    aria_label: "Remove topic",
                                                    onclick: move |_| {
                                                        topics_list.write().retain(|t| t != &target);
                                                    },
                                                    icons::CloseIcon { class: "w-3 h-3".to_string() }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            div { class: "flex gap-2",
                                input {
                                    class: "flex-1 px-3 py-2 bg-muted rounded-lg text-sm focus:outline-hidden focus:ring-2 focus:ring-primary",
                                    r#type: "text",
                                    placeholder: "e.g., rust, nostr, git",
                                    value: "{new_topic}",
                                    oninput: move |e| new_topic.set(e.value()),
                                }
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg text-sm hover:opacity-90 transition disabled:opacity-50",
                                    disabled: new_topic.read().trim().is_empty(),
                                    onclick: move |_| {
                                        let topic = new_topic.read().trim().to_lowercase();
                                        if !topic.is_empty() && !topics_list.read().contains(&topic) {
                                            topics_list.write().push(topic);
                                            new_topic.set(String::new());
                                        }
                                    },
                                    "Add"
                                }
                            }
                        }

                        // Zap Split Configuration (with inline weight edit)
                        div { class: "space-y-4 pt-6 border-t border-border",
                            h2 { class: "font-semibold text-lg flex items-center gap-2",
                                icons::BoltIcon { class: "w-5 h-5".to_string() }
                                "Zap Split"
                            }
                            div { class: "space-y-2",
                                for (pubkey, _relay, weight) in zap_splits.read().iter() {
                                    {
                                        let target_pk = pubkey.clone();
                                        let pk_for_edit = pubkey.clone();
                                        let display_name =
                                            crate::stores::profiles::get_cached_profile_tracked(&target_pk)
                                                .and_then(|p| p.resolved_name())
                                                .unwrap_or_else(|| format_npub_short(&target_pk));
                                        let npub_short = format_npub_short(&target_pk);
                                        let w = *weight;
                                        let can_remove = zap_splits.read().len() > 1;
                                        rsx! {
                                            div {
                                                key: "{target_pk}",
                                                class: "flex items-center gap-3 p-3 bg-muted/50 rounded-lg group",
                                                icons::UserRoundIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                                                div { class: "flex-1 min-w-0",
                                                    span { class: "text-sm font-medium truncate block", "{display_name}" }
                                                    span { class: "text-xs text-muted-foreground font-mono truncate block", "{npub_short}" }
                                                }
                                                input {
                                                    class: "w-16 px-2 py-1 bg-background border border-border rounded text-sm text-center font-mono",
                                                    r#type: "number",
                                                    min: "1",
                                                    max: "100",
                                                    aria_label: "Split weight percentage",
                                                    value: "{w}",
                                                    oninput: move |e| {
                                                        if let Ok(new_w) = e.value().parse::<u32>() {
                                                            let clamped = new_w.clamp(1, 100);
                                                            let mut splits = zap_splits.write();
                                                            if let Some(entry) = splits.iter_mut().find(|(p, _, _)| p == &pk_for_edit) {
                                                                entry.2 = clamped;
                                                            }
                                                        }
                                                    },
                                                }
                                                span { class: "text-xs text-muted-foreground", "%" }
                                                if can_remove {
                                                    button {
                                                        r#type: "button",
                                                        class: "p-1 text-muted-foreground hover:text-destructive hover:bg-accent rounded opacity-100 sm:opacity-0 sm:group-hover:opacity-100 transition",
                                                        aria_label: "Remove zap split",
                                                        onclick: move |_| {
                                                            zap_splits.write().retain(|(p, _, _)| p != &target_pk);
                                                        },
                                                        icons::CloseIcon { class: "w-4 h-4".to_string() }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            div { class: "flex gap-2",
                                input {
                                    class: "flex-1 px-3 py-2 bg-muted rounded-lg text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-primary",
                                    r#type: "text",
                                    placeholder: "npub or hex pubkey",
                                    value: "{new_split_pubkey}",
                                    oninput: move |e| new_split_pubkey.set(e.value()),
                                }
                                input {
                                    class: "w-20 px-3 py-2 bg-muted rounded-lg text-sm text-center font-mono focus:outline-hidden focus:ring-2 focus:ring-primary",
                                    r#type: "number",
                                    min: "1",
                                    max: "100",
                                    value: "{new_split_weight}",
                                    oninput: move |e| {
                                        if let Ok(w) = e.value().parse::<u32>() {
                                            new_split_weight.set(w.clamp(1, 100));
                                        }
                                    },
                                }
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg text-sm hover:opacity-90 transition disabled:opacity-50",
                                    disabled: new_split_pubkey.read().trim().is_empty(),
                                    onclick: move |_| {
                                        let pk = new_split_pubkey.read().trim().to_string();
                                        let w = *new_split_weight.read();
                                        if let Ok(parsed) = PublicKey::parse(&pk) {
                                            let hex = parsed.to_hex();
                                            if !zap_splits.read().iter().any(|(p, _, _)| p == &hex) {
                                                zap_splits.write().push((hex, String::new(), w));
                                                new_split_pubkey.set(String::new());
                                                new_split_weight.set(50);
                                            } else {
                                                save_error.set(Some("This pubkey is already in the zap split list.".to_string()));
                                            }
                                        } else {
                                            save_error.set(Some("Invalid public key. Enter a valid npub or hex pubkey.".to_string()));
                                        }
                                    },
                                    "Add"
                                }
                            }
                            {
                                let total: u32 = zap_splits.read().iter().map(|(_, _, w)| *w).sum();
                                let color = if total == 100 { "text-emerald-600 dark:text-emerald-400" } else { "text-amber-600 dark:text-amber-400" };
                                rsx! {
                                    p { class: "text-xs {color}",
                                        "Total: {total}% "
                                        if total != 100 {
                                            span { "(must equal 100%)" }
                                        }
                                    }
                                }
                            }
                        }

                        // Milestones section
                        div { class: "space-y-4 pt-6 border-t border-border",
                            h2 { class: "font-semibold text-lg flex items-center gap-2",
                                icons::FlagIcon { class: "w-5 h-5".to_string() }
                                "Milestones"
                                span { class: "text-xs text-muted-foreground bg-muted px-2 py-0.5 rounded-full",
                                    "{milestones.read().len()}"
                                }
                            }
                            div { class: "space-y-2",
                                for ms in milestones.read().iter() {
                                    {
                                        let target_id = ms.id.clone();
                                        rsx! {
                                            div {
                                                key: "{target_id}",
                                                class: "flex items-center gap-3 p-3 bg-muted/50 rounded-lg group",
                                                icons::FlagIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                                                div { class: "flex-1 min-w-0",
                                                    span { class: "text-sm font-medium truncate block", "{ms.name}" }
                                                    if !ms.description.is_empty() {
                                                        span { class: "text-xs text-muted-foreground truncate block", "{ms.description}" }
                                                    }
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "p-1 text-muted-foreground hover:text-destructive hover:bg-accent rounded opacity-100 sm:opacity-0 sm:group-hover:opacity-100 transition",
                                                    aria_label: "Remove milestone",
                                                    onclick: move |_| {
                                                        milestones.write().retain(|m| m.id != target_id);
                                                    },
                                                    icons::CloseIcon { class: "w-4 h-4".to_string() }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            div { class: "flex gap-2",
                                input {
                                    class: "flex-1 px-3 py-2 bg-muted rounded-lg text-sm focus:outline-hidden focus:ring-2 focus:ring-primary",
                                    r#type: "text",
                                    placeholder: "Milestone name (e.g. v1.0)",
                                    value: "{new_milestone_name}",
                                    oninput: move |e| new_milestone_name.set(e.value()),
                                }
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg text-sm hover:opacity-90 transition disabled:opacity-50",
                                    disabled: new_milestone_name.read().trim().is_empty(),
                                    onclick: move |_| {
                                        let name = new_milestone_name.read().trim().to_string();
                                        if !name.is_empty() {
                                            let id = generate_milestone_id(&name);
                                            if !milestones.read().iter().any(|m| m.id == id || m.name == name) {
                                                milestones.write().push(Milestone {
                                                    id,
                                                    name,
                                                    description: String::new(),
                                                    due_date: None,
                                                });
                                                new_milestone_name.set(String::new());
                                            }
                                        }
                                    },
                                    "Add"
                                }
                            }
                        }

                        // Required Approvals section
                        div { class: "space-y-4 pt-6 border-t border-border",
                            h2 { class: "font-semibold text-lg", "Merge Policy" }
                            div { class: "flex items-center gap-3",
                                label { class: "text-sm font-medium", "Required approvals:" }
                                input {
                                    class: "w-20 px-3 py-2 bg-muted rounded-lg text-sm text-center font-mono focus:outline-hidden focus:ring-2 focus:ring-primary",
                                    r#type: "number",
                                    min: "0",
                                    max: "10",
                                    value: "{required_approvals}",
                                    oninput: move |e| {
                                        if let Ok(v) = e.value().parse::<u32>() {
                                            required_approvals.set(v.min(10));
                                        }
                                    },
                                }
                                span { class: "text-xs text-muted-foreground",
                                    if *required_approvals.read() == 0 {
                                        "No approval requirement"
                                    } else {
                                        "approvals needed to merge"
                                    }
                                }
                            }
                        }

                        // Danger Zone (real soft-delete tombstone + NIP-09 deletion)
                        div { class: "space-y-4 pt-6 border-t border-border",
                            h2 { class: "font-semibold text-lg text-destructive", "Danger Zone" }
                            div { class: "p-4 border border-destructive/20 rounded-xl",
                                div { class: "flex items-center justify-between gap-4",
                                    div {
                                        h3 { class: "font-medium", "Delete Repository" }
                                        p { class: "text-sm text-muted-foreground",
                                            "Publishes a NIP-34 deletion tombstone and NIP-09 deletion request to relays."
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-4 py-2 bg-destructive text-destructive-foreground rounded-lg text-sm hover:opacity-90 transition disabled:opacity-50 shrink-0",
                                        disabled: *is_deleting.read() || !has_signer,
                                        onclick: move |_| show_delete_confirm.set(true),
                                        if *is_deleting.read() { "Deleting..." } else { "Delete" }
                                    }
                                }
                            }
                        }
                    },
                }
            }
            if *show_delete_confirm.read() {
                ConfirmModal {
                    title: "Delete Repository?".to_string(),
                    message: format!(
                        "Publish a deletion tombstone and NIP-09 deletion request for \"{}\"? Relays that honor deletion will remove the announcement.",
                        repo_name.read()
                    ),
                    confirm_text: Some(if *is_deleting.read() { "Deleting...".to_string() } else { "Delete Repository".to_string() }),
                    on_cancel: move |_| {
                        if !*is_deleting.peek() {
                            show_delete_confirm.set(false);
                        }
                    },
                    on_confirm: handle_delete_confirm,
                }
            }
        }
    }
}

#[component]
fn LoadingSkeleton() -> Element {
    rsx! {
        div { class: "space-y-6 animate-pulse",
            div { class: "h-6 bg-muted rounded w-24" }
            div { class: "h-10 bg-muted rounded" }
            div { class: "h-24 bg-muted rounded" }
            div { class: "h-10 bg-muted rounded" }
        }
    }
}

#[component]
fn NotOwnerState(naddr: String) -> Element {
    rsx! {
        div { class: "min-h-screen flex items-center justify-center p-4",
            div { class: "text-center max-w-md",
                div { class: "w-20 h-20 mx-auto mb-6 rounded-full bg-muted flex items-center justify-center",
                    icons::LockIcon { class: "w-10 h-10 text-muted-foreground".to_string() }
                }
                h2 { class: "font-semibold text-xl mb-2", "Access Denied" }
                p { class: "text-muted-foreground mb-6",
                    "You don't have permission to manage this repository's settings."
                }
                Link {
                    to: Route::AddressViewer { address: naddr },
                    class: "text-primary hover:underline",
                    "Back to Repository"
                }
            }
        }
    }
}
