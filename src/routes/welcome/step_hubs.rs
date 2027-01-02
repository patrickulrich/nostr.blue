//! Step 5 of `/welcome`: Feature Hubs, Blossom Media Storage (`kind 10063`),
//! Quick Profile Setup (`kind 0`), and missing network defaults.

use dioxus::prelude::*;

use crate::components::BlossomServerManager;
#[cfg(feature = "bch")]
use crate::components::icons::BchIcon;
use crate::components::icons::{
    ArrowLeftIcon, CheckIcon, CloudIcon, SpinnerIcon, UploadIcon, UserIcon,
};
use crate::hooks::use_file_picker::{use_file_picker, FileSpec};
use crate::stores::ui::i18n::tr;
use crate::stores::ui::settings_store::FaithTradition;
use crate::stores::ui::sidebar_store;
use crate::stores::{blossom_store, nostr_client, relay};

use super::state::{
    build_sidebar_and_fast_pass, WelcomeFlowState, WelcomeStep, FEATURE_HUB_PRESETS,
};

/// Step 5: Feature Hubs presets, Blossom draft server list, optional Quick
/// Profile (`kind 0`) + avatar upload, and default relay/Blossom publication.
#[component]
pub(super) fn WelcomeFeatureHubsStep(state: WelcomeFlowState) -> Element {
    let mut step = state.step;
    let discovery = state.discovery;
    let mut enabled_hubs = state.enabled_hubs;
    let mut welcome_marmot_enabled = state.welcome_marmot_enabled;
    let mut selected_faith_traditions = state.selected_faith_traditions;
    let mut publish_missing_defaults = state.publish_missing_defaults;
    let draft_blossom_servers = state.draft_blossom_servers;
    let mut quick_profile_name = state.quick_profile_name;
    let mut quick_profile_bio = state.quick_profile_bio;
    let mut quick_profile_picture = state.quick_profile_picture;
    #[cfg(feature = "bch")]
    let mut quick_profile_bch_address = state.quick_profile_bch_address;
    #[cfg(feature = "bch")]
    let welcome_selected_rails = state.welcome_selected_rails;
    #[cfg(feature = "bch")]
    let welcome_publish_bch_address = state.welcome_publish_bch_address;

    let avatar_uploading = use_signal(|| false);
    let avatar_error = use_signal(|| Option::<String>::None);
    let avatar_picker = use_file_picker();
    let mut finish_busy = use_signal(|| false);
    let mut finish_error = use_signal(|| Option::<String>::None);

    let upload_avatar_bytes = move |bytes: Vec<u8>, mime_type: String| {
        let mut uploading_sig = avatar_uploading;
        let mut error_sig = avatar_error;
        let mut pic_sig = quick_profile_picture;
        uploading_sig.set(true);
        error_sig.set(None);
        let draft_servers = draft_blossom_servers.peek().clone();
        spawn(async move {
            // Apply staged Blossom server list first so the avatar uploads to the user's chosen server.
            if !draft_servers.is_empty() {
                blossom_store::set_servers(draft_servers);
            }
            match blossom_store::upload_image_with_meta(bytes, mime_type, 85, None).await {
                Ok(meta) => {
                    pic_sig.set(meta.url);
                }
                Err(e) => {
                    error_sig.set(Some(format!("Avatar upload failed: {e}")));
                }
            }
            uploading_sig.set(false);
        });
    };

    let d = discovery.read().clone();
    let needs_network_defaults = d.nip65_relays_status.is_confirmed_absent()
        || d.dm_relays_status.is_confirmed_absent()
        || d.blossom_servers_status.is_confirmed_absent();

    rsx! {
        div { class: "rounded-2xl border border-border bg-card p-6 space-y-5",
            div { class: "space-y-1",
                h2 { class: "text-lg font-bold", "Customize Your Feature Hubs" }
                p { class: "text-xs text-muted-foreground",
                    "Choose which areas appear first in your sidebar, configure Blossom media storage, and optionally set up your profile."
                }
            }

            div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2.5",
                for preset in FEATURE_HUB_PRESETS.iter() {
                    {
                        let id = preset.id.to_string();
                        let is_faith = preset.id == "faith";
                        let is_messaging = preset.id == "messaging";
                        let active = enabled_hubs.read().contains(&id);
                        let marmot_on = *welcome_marmot_enabled.read();
                        rsx! {
                            div {
                                key: "{preset.id}",
                                class: if active {
                                    "p-3 rounded-xl border border-primary bg-primary/5 space-y-2.5"
                                } else {
                                    "p-3 rounded-xl border border-border bg-background space-y-2.5"
                                },
                                label {
                                    class: "cursor-pointer flex items-start gap-2.5",
                                    input {
                                        r#type: "checkbox",
                                        class: "mt-0.5 rounded border-border",
                                        checked: active,
                                        onchange: move |evt| {
                                            let mut set = enabled_hubs.write();
                                            if evt.checked() {
                                                set.insert(id.clone());
                                            } else {
                                                set.remove(&id);
                                            }
                                        },
                                    }
                                    div {
                                        p { class: "text-xs font-semibold text-foreground", "{preset.title}" }
                                        p { class: "text-[11px] text-muted-foreground", "{preset.description}" }
                                    }
                                }
                                if is_messaging {
                                    div {
                                        class: "pl-6 pt-2 border-t border-border/60 space-y-1",
                                        "data-testid": "welcome-marmot-opt-in",
                                        label { class: "cursor-pointer flex items-start gap-2",
                                            input {
                                                r#type: "checkbox",
                                                "data-testid": "welcome-marmot-checkbox",
                                                class: "mt-0.5 rounded border-border",
                                                checked: marmot_on,
                                                onchange: move |evt| {
                                                    welcome_marmot_enabled.set(evt.checked());
                                                },
                                            }
                                            div { class: "space-y-0.5",
                                                div { class: "flex flex-wrap items-center gap-1.5",
                                                    span { class: "text-xs font-semibold text-foreground",
                                                        "Enable Marmot (MLS) Encrypted Chats"
                                                    }
                                                    span { class: "px-1.5 py-0.5 rounded-full bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 text-[10px] font-semibold",
                                                        "Opt-in · PQ"
                                                    }
                                                }
                                                p { class: "text-[11px] text-muted-foreground leading-relaxed",
                                                    "Forward-secret & post-quantum MLS groups/1:1s. Enabling signs device proofs (kind 450/490) and publishes KeyPackages (kind 30443) using your NIP-65, DM inbox (10050), and Blossom (10063) lists. /dms stays in your sidebar either way, and you can toggle Marmot off anytime in Settings → Messages."
                                                }
                                            }
                                        }
                                    }
                                }
                                if is_faith && active {
                                    div { class: "pl-6 pt-1 border-t border-border/60 space-y-1.5",
                                        p { class: "text-[11px] font-medium text-muted-foreground",
                                            "Choose your scripture(s) — adapts the sidebar and reading experience:"
                                        }
                                        div { class: "flex flex-wrap gap-1.5",
                                            for trad in FaithTradition::ALL.iter().copied() {
                                                {
                                                    let checked = selected_faith_traditions.read().contains(&trad);
                                                    rsx! {
                                                        button {
                                                            key: "{trad.id()}",
                                                            r#type: "button",
                                                            class: if checked {
                                                                "inline-flex items-center gap-1 px-2.5 py-1 text-xs font-semibold rounded-lg bg-primary text-primary-foreground transition cursor-pointer"
                                                            } else {
                                                                "px-2.5 py-1 text-xs font-medium rounded-lg border border-border bg-background text-muted-foreground hover:text-foreground transition cursor-pointer"
                                                            },
                                                            onclick: move |_| {
                                                                let mut list = selected_faith_traditions.write();
                                                                if let Some(pos) = list.iter().position(|t| *t == trad) {
                                                                    if list.len() > 1 {
                                                                        list.remove(pos);
                                                                    }
                                                                } else {
                                                                    list.push(trad);
                                                                }
                                                            },
                                                            if checked {
                                                                CheckIcon { class: "w-3 h-3".to_string() }
                                                            }
                                                            "{trad.display_name()}"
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
                }
            }

            // Inline Blossom Media Server Setup (BUD-03 `kind 10063`)
            div {
                class: "rounded-xl border border-border bg-background/60 p-4 space-y-3",
                "data-testid": "welcome-blossom-setup",
                div { class: "flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2",
                        CloudIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                        h3 { class: "text-xs font-bold text-foreground",
                            "Blossom Media Storage (kind 10063)"
                        }
                    }
                    span {
                        class: if d.has_blossom_servers {
                            "text-[10px] font-semibold px-2 py-0.5 rounded-full bg-emerald-500/15 text-emerald-600 dark:text-emerald-400"
                        } else {
                            "text-[10px] font-semibold px-2 py-0.5 rounded-full bg-amber-500/15 text-amber-600 dark:text-amber-400"
                        },
                        if d.has_blossom_servers { "Synced" } else { "Recommended" }
                    }
                }
                p { class: "text-[11px] text-muted-foreground",
                    "Pick the Blossom servers where your photos, videos, avatars, and NIP-5A sites are uploaded and mirrored."
                }
                BlossomServerManager {
                    draft_servers: Some(draft_blossom_servers),
                    compact: true,
                    show_publish: false,
                    show_local_cache_card: true,
                }
            }

            // Optional non-blocking quick profile card (`kind 0`) when profile is missing
            if !d.has_profile {
                div { class: "rounded-xl border border-border bg-background/60 p-4 space-y-3",
                    div { class: "flex items-center gap-2",
                        UserIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                        h3 { class: "text-xs font-bold text-foreground",
                            "Quick Profile Setup (Optional)"
                        }
                    }
                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                        input {
                            r#type: "text",
                            value: "{quick_profile_name}",
                            oninput: move |e| quick_profile_name.set(e.value()),
                            placeholder: "Display name (e.g. Alice)",
                            class: "px-3 py-2 text-xs rounded-lg border border-border bg-background text-foreground",
                        }
                        div { class: "flex items-center gap-2",
                            input {
                                r#type: "url",
                                value: "{quick_profile_picture}",
                                oninput: move |e| quick_profile_picture.set(e.value()),
                                placeholder: "Avatar URL (or upload)",
                                class: "flex-1 min-w-0 px-3 py-2 text-xs rounded-lg border border-border bg-background text-foreground",
                            }
                            input {
                                id: "{avatar_picker.input_id()}",
                                r#type: "file",
                                accept: "image/*",
                                class: "hidden",
                                onchange: move |_| {
                                    const AVATAR_SPEC: FileSpec = FileSpec {
                                        accept: "image/*",
                                        max_bytes: 10 * 1024 * 1024,
                                    };
                                    avatar_picker.take_input(AVATAR_SPEC, move |res| match res {
                                        Ok(picked) => upload_avatar_bytes(picked.bytes, picked.mime_type),
                                        Err(err) => {
                                            let mut s = avatar_error;
                                            s.set(Some(err));
                                        }
                                    });
                                },
                            }
                            button {
                                r#type: "button",
                                disabled: *avatar_uploading.read(),
                                class: "inline-flex items-center gap-1 px-2.5 py-2 text-xs font-medium rounded-lg border border-border bg-background hover:bg-accent shrink-0 cursor-pointer",
                                onclick: move |_| {
                                    const AVATAR_SPEC: FileSpec = FileSpec {
                                        accept: "image/*",
                                        max_bytes: 10 * 1024 * 1024,
                                    };
                                    avatar_picker.pick(AVATAR_SPEC, move |res| match res {
                                        Ok(picked) => upload_avatar_bytes(picked.bytes, picked.mime_type),
                                        Err(err) => {
                                            let mut s = avatar_error;
                                            s.set(Some(err));
                                        }
                                    });
                                },
                                if *avatar_uploading.read() {
                                    SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                                } else {
                                    UploadIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                                "Upload"
                            }
                        }
                    }
                    input {
                        r#type: "text",
                        value: "{quick_profile_bio}",
                        oninput: move |e| quick_profile_bio.set(e.value()),
                        placeholder: "Short bio (optional)",
                        class: "w-full px-3 py-2 text-xs rounded-lg border border-border bg-background text-foreground",
                    }
                    {
                        #[cfg(feature = "bch")]
                        {
                            let bch_raw = quick_profile_bch_address.read().clone();
                            let bch_trimmed = bch_raw.trim();
                            let bch_check = if bch_trimmed.is_empty() {
                                None
                            } else {
                                Some(nostrblue_protocol::bch_tips::normalize_cashaddr(bch_trimmed))
                            };
                            let bch_selected = welcome_selected_rails
                                .read()
                                .iter()
                                .any(|r| r == nostrblue_protocol::wallet_keys::rail_ids::BCH_ONCHAIN);
                            if bch_selected || !bch_trimmed.is_empty() {
                                rsx! {
                                    div { class: "space-y-1.5 pt-1",
                                        label { class: "inline-flex items-center gap-1.5 text-[11px] font-semibold text-foreground",
                                            BchIcon { class: "w-3.5 h-3.5 text-emerald-600 dark:text-emerald-400" }
                                            "BCH Tip Receiving Address (auto-derived or paste external CashAddr)"
                                        }
                                        input {
                                            r#type: "text",
                                            value: "{quick_profile_bch_address}",
                                            oninput: move |e| quick_profile_bch_address.set(e.value()),
                                            placeholder: "bitcoincash:q...",
                                            class: "w-full px-3 py-2 text-xs font-mono rounded-lg border border-border bg-background text-foreground",
                                        }
                                        if let Some(ref res) = bch_check {
                                            match res {
                                                Ok(canon) => rsx! {
                                                    p { class: "text-[11px] text-emerald-600 dark:text-emerald-400 font-mono truncate",
                                                        "Valid CashAddr: {canon}"
                                                    }
                                                },
                                                Err(err) => rsx! {
                                                    p { class: "text-[11px] text-destructive",
                                                        "Invalid CashAddr: {err}"
                                                    }
                                                },
                                            }
                                        }
                                    }
                                }
                            } else {
                                rsx! {}
                            }
                        }
                        #[cfg(not(feature = "bch"))]
                        {
                            rsx! {}
                        }
                    }
                    if let Some(ref err) = *avatar_error.read() {
                        p { class: "text-[11px] text-destructive", "{err}" }
                    }
                }
            }
            {
                #[cfg(feature = "bch")]
                {
                    let bch_selected = welcome_selected_rails
                        .read()
                        .iter()
                        .any(|r| r == nostrblue_protocol::wallet_keys::rail_ids::BCH_ONCHAIN);
                    if d.has_profile
                        && *welcome_publish_bch_address.read()
                        && bch_selected
                    {
                        let bch_raw = quick_profile_bch_address.read().clone();
                        let bch_trimmed = bch_raw.trim();
                        let bch_check = if bch_trimmed.is_empty() {
                            None
                        } else {
                            Some(nostrblue_protocol::bch_tips::normalize_cashaddr(bch_trimmed))
                        };
                        rsx! {
                            div { class: "rounded-xl border border-emerald-500/30 bg-emerald-500/5 p-4 space-y-2",
                                div { class: "flex items-center gap-2",
                                    BchIcon { class: "w-4 h-4 text-emerald-600 dark:text-emerald-400 shrink-0" }
                                    h3 { class: "text-xs font-bold text-foreground",
                                        "BCH Tip Receiving Address"
                                    }
                                }
                                p { class: "text-[11px] text-muted-foreground",
                                    "Pre-filled from your Funding Key (m/44'/145'/0'/0/0). Edit to paste an external wallet CashAddr instead, or clear to skip publishing."
                                }
                                input {
                                    r#type: "text",
                                    value: "{quick_profile_bch_address}",
                                    oninput: move |e| quick_profile_bch_address.set(e.value()),
                                    placeholder: "bitcoincash:q...",
                                    class: "w-full px-3 py-2 text-xs font-mono rounded-lg border border-border bg-background text-foreground",
                                }
                                if let Some(ref res) = bch_check {
                                    match res {
                                        Ok(canon) => rsx! {
                                            p { class: "text-[11px] text-emerald-600 dark:text-emerald-400 font-mono truncate",
                                                "Valid CashAddr: {canon}"
                                            }
                                        },
                                        Err(err) => rsx! {
                                            p { class: "text-[11px] text-destructive",
                                                "Invalid CashAddr: {err}"
                                            }
                                        },
                                    }
                                }
                            }
                        }
                    } else {
                        rsx! {}
                    }
                }
                #[cfg(not(feature = "bch"))]
                {
                    rsx! {}
                }
            }

            if needs_network_defaults {
                div { class: "p-3.5 rounded-xl border border-border bg-accent/30 space-y-1.5",
                    label { class: "flex items-start gap-2 text-xs text-foreground cursor-pointer",
                        input {
                            r#type: "checkbox",
                            class: "mt-0.5 rounded border-border",
                            checked: *publish_missing_defaults.read(),
                            onchange: move |evt| publish_missing_defaults.set(evt.checked()),
                        }
                        span {
                            strong { "Publish recommended defaults for missing lists" }
                            " (NIP-65 relays, NIP-17 DM inbox relays, and your chosen Blossom servers — never overwrites existing lists)."
                        }
                    }
                }
            }

            if let Some(err) = finish_error.read().as_ref() {
                p { class: "text-xs text-destructive", "{err}" }
            }

            div { class: "flex items-center justify-between pt-2",
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1 px-3 py-2 text-xs rounded-lg border border-border text-muted-foreground hover:text-foreground hover:bg-accent cursor-pointer",
                    onclick: move |_| step.set(WelcomeStep::FollowPacks),
                    ArrowLeftIcon { class: "w-3.5 h-3.5".to_string() }
                    "{tr(\"common.back\")}"
                }
                button {
                    r#type: "button",
                    "data-testid": "welcome-hubs-continue-btn",
                    title: "{tr(\"common.next\")}",
                    class: "px-6 py-2.5 text-sm font-semibold rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                    disabled: *finish_busy.read(),
                    onclick: move |_| {
                        finish_busy.set(true);
                        finish_error.set(None);
                        let chosen = enabled_hubs.peek().clone();
                        let want_marmot = *welcome_marmot_enabled.peek();
                        let faith_traditions = selected_faith_traditions.peek().clone();
                        let publish_defaults = *publish_missing_defaults.peek();
                        let disc = discovery.peek().clone();
                        let staged_blossom = draft_blossom_servers.peek().clone();
                        let prof_name = quick_profile_name.peek().trim().to_string();
                        let prof_bio = quick_profile_bio.peek().trim().to_string();
                        let prof_pic = quick_profile_picture.peek().trim().to_string();
                        #[cfg(feature = "bch")]
                        let prof_bch_raw = quick_profile_bch_address.peek().trim().to_string();
                        #[cfg(feature = "bch")]
                        let bch_hub_enabled = welcome_selected_rails
                            .peek()
                            .iter()
                            .any(|r| r == nostrblue_protocol::wallet_keys::rail_ids::BCH_ONCHAIN);
                        #[cfg(feature = "bch")]
                        let want_publish_bch = *welcome_publish_bch_address.peek()
                            && bch_hub_enabled;
                        #[cfg(feature = "bch")]
                        let prof_bch_valid = if want_publish_bch && !prof_bch_raw.is_empty() {
                            match nostrblue_protocol::bch_tips::normalize_cashaddr(&prof_bch_raw) {
                                Ok(canon) => Some(canon),
                                Err(e) => {
                                    finish_error.set(Some(format!(
                                        "Invalid Bitcoin Cash address: {e}"
                                    )));
                                    finish_busy.set(false);
                                    return;
                                }
                            }
                        } else {
                            None
                        };
                        spawn(async move {
                            // Persist Faith & Scripture preference from Step 5.
                            #[cfg(feature = "scripture")]
                            {
                                let mut faith = crate::stores::ui::settings_store::SETTINGS.peek().faith.clone();
                                faith.enabled = chosen.contains("faith");
                                faith.configured = true;
                                if !faith_traditions.is_empty() {
                                    faith.primary_tradition = faith_traditions.first().copied();
                                    faith.traditions = faith_traditions;
                                }
                                crate::stores::ui::settings_store::update_faith_settings(faith).await;
                            }
                            #[cfg(not(feature = "scripture"))]
                            let _ = faith_traditions;

                            // Persist explicit Marmot MLS opt-in / opt-out preference from Step 5.
                            crate::stores::dms::set_feed_enabled(
                                nostrblue_protocol::messaging_types::ChatFeedType::Marmot,
                                want_marmot,
                            );

                            // Build prioritized sidebar order and initial Fast Pass from selected hubs
                            // (`/dms` stays pinned in the core rail; `Marmot` is included only if opted in).
                            let (ordered, fast_pass_seed) =
                                build_sidebar_and_fast_pass(&chosen, want_marmot);
                            let slot_count = *sidebar_store::SIDEBAR_SLOT_COUNT.peek();
                            let _ = sidebar_store::save_sidebar_preferences(ordered, slot_count).await;

                            // Preserve pinned nsites & cross-device items in Fast Pass!
                            let existing_fp = sidebar_store::FAST_PASS_PREFS.peek().clone();
                            let fp_prefs = sidebar_store::FastPassPreferencesData::from_edited_preserving_unavailable(
                                &existing_fp,
                                &fast_pass_seed,
                                sidebar_store::DEFAULT_FAST_PASS_SLOTS,
                            );
                            sidebar_store::save_fast_pass_preferences(fp_prefs).await;

                            // Commit staged Blossom server list immediately before publishing.
                            if !staged_blossom.is_empty() {
                                blossom_store::set_servers(staged_blossom);
                            }

                            // Publish missing default network lists ONLY when confirmed absent (`D7`),
                            // optional quick profile, and unified prefs in background.
                            crate::platform::spawn::spawn_forever_catch_unwind(
                                "welcome_publish_defaults",
                                async move {
                                    if publish_defaults {
                                        if let Some(client) = nostr_client::get_client() {
                                            if disc.nip65_relays_status.is_confirmed_absent() {
                                                let defaults = relay::default_relays();
                                                let _ = relay::publish_relay_list(defaults, client.clone()).await;
                                            }
                                            if disc.dm_relays_status.is_confirmed_absent() {
                                                let dm_defaults = relay::default_dm_relays();
                                                let _ = relay::publish_dm_relay_list(dm_defaults, client).await;
                                            }
                                        }
                                        if disc.blossom_servers_status.is_confirmed_absent() {
                                            let _ = blossom_store::publish_user_servers().await;
                                        }
                                    }
                                    #[cfg(feature = "bch")]
                                    if bch_hub_enabled {
                                        crate::stores::bch::update_bch_prefs(|p| {
                                            p.auto_load = true;
                                        });
                                    }
                                    #[cfg(feature = "bch")]
                                    let has_prof_bch = prof_bch_valid.is_some();
                                    #[cfg(not(feature = "bch"))]
                                    let has_prof_bch = false;
                                    if disc.profile_status.is_confirmed_absent()
                                        && (!prof_name.is_empty()
                                            || !prof_bio.is_empty()
                                            || !prof_pic.is_empty()
                                            || has_prof_bch)
                                    {
                                        let mut meta = nostr_sdk::prelude::Metadata::new();
                                        if !prof_name.is_empty() {
                                            meta = meta.display_name(&prof_name).name(&prof_name);
                                        }
                                        if !prof_bio.is_empty() {
                                            meta = meta.about(&prof_bio);
                                        }
                                        if !prof_pic.is_empty()
                                            && let Ok(url) = nostr_sdk::prelude::Url::parse(&prof_pic)
                                        {
                                            meta = meta.picture(url);
                                        }
                                        #[cfg(feature = "bch")]
                                        if let Some(ref bch_canon) = prof_bch_valid
                                            && let Ok(bare) = nostrblue_protocol::bch_tips::strip_cashaddr_prefix(bch_canon)
                                        {
                                            meta.custom.insert(
                                                "bch_address".to_string(),
                                                serde_json::Value::String(bare),
                                            );
                                        }
                                        let _ = nostr_client::publish_metadata(meta).await;
                                    }
                                    #[cfg(feature = "bch")]
                                    if let Some(ref bch_canon) = prof_bch_valid {
                                        let _ = crate::stores::bch::publish_my_bch_address(
                                            bch_canon,
                                            Some(true),
                                        )
                                        .await;
                                    }
                                    if want_marmot
                                        && let Err(e) =
                                            crate::stores::social::marmot_store::finish_marmot_setup()
                                                .await
                                    {
                                        log::warn!(
                                            "welcome: Marmot opt-in setup deferred ({e})"
                                        );
                                    }
                                    let _ = crate::stores::user_prefs::sidecar::publish_main_now().await;
                                },
                            );
                            finish_busy.set(false);
                            step.set(WelcomeStep::ControlsTour);
                        });
                    },
                    if *finish_busy.read() { "Saving Setup..." } else { "{tr(\"common.continue\")} →" }
                }
            }
        }
    }
}
