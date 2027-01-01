use crate::components::icons::{CheckCircleIcon, RefreshIcon, SparklesIcon, WarningTriangleAltIcon};
use crate::components::ppq_settings_panel::PpqSettingsPanel;
use crate::components::routstr_settings_panel::RoutstrSettingsPanel;
use crate::services::ai_chat;
use crate::services::mcp_client::{self, McpAuth};
use crate::stores::ai_provider_store::{
    self, normalize_base_url, ppq_provider, resolve_providers, routstr_provider,
    sanitize_provider_input, AiProviderConfig, AiProviderKind, AiProviderState, CustomAiProvider,
    CustomMcpServer, ProviderAuth, CUSTOM_PROVIDER_PRESETS,
};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::hooks::{use_provider_state_sync, ProviderStateSync};
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;
use nostrblue_core::prefs_types::Nip78LoadState;
use regex::Regex;
use std::sync::LazyLock;
use url::Url;

static LEADING_CREDENTIALS_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[^/@]+@").expect("valid credential-stripping regex"));

#[component]
pub fn AiSettingsPanel(#[props(default = false)] headerless: bool) -> Element {
    let sync = use_provider_state_sync();
    let ProviderStateSync {
        state,
        is_saving,
        save_error,
        save,
    } = sync;
    let mut state = state;
    let mut save_error = save_error;
    let mut provider_state_load = use_signal(|| None::<Result<AiProviderState, String>>);
    let mut editing_provider_id = use_signal(|| None::<String>);
    let mut name = use_signal(String::new);
    let mut provider_id = use_signal(String::new);
    let mut base_url = use_signal(String::new);
    let mut api_key = use_signal(String::new);
    let mut provider_kind = use_signal(|| AiProviderKind::OpenAiCompatible);
    let mut model_name = use_signal(String::new);
    let mut mcp_name = use_signal(String::new);
    let mut mcp_endpoint = use_signal(String::new);
    let mut mcp_bearer = use_signal(String::new);
    let mut mcp_error = use_signal(|| None::<String>);
    let mut mcp_test_status = use_signal(|| None::<(bool, String)>);
    let mut mcp_testing = use_signal(|| false);
    let mut test_connection_action = use_action(|prov: AiProviderConfig| async move {
        ai_chat::test_provider_connection(&prov)
            .await
            .map_err(dioxus::CapturedError::from_display)
    });
    let load_guard = use_stale_guard();
    let mcp_test_guard = use_stale_guard();
    let mut last_account_key = use_signal(crate::stores::ai_chat_store::current_account_key);
    let mut last_nip78_state = use_signal(|| ai_provider_store::AI_PROVIDER_STATE.peek().clone());
    let provider_state_ready = matches!(provider_state_load.read().as_ref(), Some(Ok(_)));

    // Reactively reset all form inputs, in-memory credentials, and load state
    // when the active Nostr account switches in-place, or reload when NIP-78
    // credentials hydrate or reset.
    use_effect(move || {
        let account_key = crate::stores::ai_chat_store::current_account_key();
        let nip78_state = ai_provider_store::AI_PROVIDER_STATE.read().clone();
        if *last_account_key.peek() != account_key {
            last_account_key.set(account_key);
            last_nip78_state.set(nip78_state);
            load_guard.bump();
            mcp_test_guard.bump();
            state.set(AiProviderState::default());
            provider_state_load.set(None);
            save_error.set(None);
            editing_provider_id.set(None);
            name.set(String::new());
            provider_id.set(String::new());
            base_url.set(String::new());
            api_key.set(String::new());
            provider_kind.set(AiProviderKind::OpenAiCompatible);
            model_name.set(String::new());
            mcp_name.set(String::new());
            mcp_endpoint.set(String::new());
            mcp_bearer.set(String::new());
            mcp_error.set(None);
            mcp_test_status.set(None);
            mcp_testing.set(false);
            test_connection_action.reset();
            return;
        }
        let nip78_changed = *last_nip78_state.peek() != nip78_state;
        let has_pending = ai_provider_store::has_pending_relay_state();
        if nip78_changed || has_pending {
            let should_reload = matches!(
                nip78_state,
                Nip78LoadState::Loaded | Nip78LoadState::LoadedDefaults
            ) || has_pending;
            last_nip78_state.set(nip78_state);
            if should_reload {
                load_guard.bump();
                provider_state_load.set(None);
            }
        }
    });

    use_effect(move || {
        if provider_state_load.read().is_some() {
            return;
        }
        let stamp = load_guard.bump();
        let session_gen = crate::stores::auth_store::session_generation();

        spawn(async move {
            let outcome = ai_provider_store::load_provider_state().await;
            if load_guard.is_stale(stamp)
                || !crate::stores::auth_store::session_current(session_gen)
            {
                return;
            }
            match outcome {
                Ok(mut loaded_state) => {
                    let resolved = resolve_providers(&loaded_state);
                    ai_provider_store::normalize_selected_provider_id(&mut loaded_state, &resolved);
                    provider_state_load.set(Some(Ok(loaded_state)));
                }
                Err(e) => {
                    provider_state_load.set(Some(Err(e)));
                }
            }
        });
    });

    use_effect(move || {
        let Some(load_result) = provider_state_load.read().clone() else {
            return;
        };
        match load_result {
            Ok(loaded_state) => {
                state.set(loaded_state);
                save_error.set(None);
            }
            Err(e) => {
                save_error.set(Some(e));
            }
        }
    });

    // Once a provider is saved, its form is cleared for the next one.
    let reset_editor = use_callback(move |_| {
        editing_provider_id.set(None);
        name.set(String::new());
        provider_id.set(String::new());
        base_url.set(String::new());
        api_key.set(String::new());
        provider_kind.set(AiProviderKind::OpenAiCompatible);
        model_name.set(String::new());
    });

    if provider_state_load.read().is_none() {
        return rsx! {
            div { class: "rounded-xl border border-border bg-card p-6",
                p { class: "text-sm text-muted-foreground", "Loading AI settings..." }
            }
        };
    }

    let providers = resolve_providers(&state.read());
    let selected_provider_id = state.read().selected_provider_id.clone();

    rsx! {
        div { class: "space-y-6",
            if !headerless {
                div { class: "rounded-xl border border-border bg-card p-6",
                    h2 { class: "text-xl font-semibold text-foreground", "AI Settings" }
                    p { class: "mt-2 text-sm text-muted-foreground",
                        "Manage AI providers and local model preferences for this device."
                    }
                }
            }

            div { class: "rounded-xl border border-border bg-card p-6",
                h3 { class: "text-sm font-semibold uppercase tracking-wide text-muted-foreground", "Providers" }
                div { class: "mt-4 space-y-3",
                    for provider in providers.iter() {
                        {
                            let provider_clone = provider.clone();
                            let provider_id_for_use = provider.id.clone();
                            let provider_id_for_edit = provider.id.clone();
                            let provider_id_for_delete = provider.id.clone();
                            let is_selected = provider.id == selected_provider_id;
                            let is_custom = !provider.is_builtin;
                            let display_base_url = sanitize_display_base_url(&provider.base_url);
                            rsx! {
                                div { key: "{provider.id}", class: "flex flex-col gap-3 rounded-xl border border-border p-4 md:flex-row md:items-center md:justify-between",
                                    div {
                                        div { class: "flex items-center gap-2",
                                            p { class: "font-medium text-foreground", "{provider.name}" }
                                            if is_selected {
                                                span { class: "rounded-full bg-primary/10 px-2 py-0.5 text-xs font-medium text-primary", "Active" }
                                            }
                                        }
                                        p { class: "text-sm text-muted-foreground", "{display_base_url}" }
                                        p { class: "text-xs text-muted-foreground", "Authentication: {provider.authentication_label()}" }
                                    }
                                    div { class: "flex flex-wrap items-center gap-2",
                                        if !is_selected {
                                            button {
                                                r#type: "button",
                                                class: "rounded-lg border border-border px-3 py-2 text-sm transition hover:bg-accent",
                                                disabled: !provider_state_ready || *is_saving.read(),
                                                onclick: move |_| {
                                                    let mut next_state = state.peek().clone();
                                                    next_state.selected_provider_id = provider_id_for_use.clone();
                                                    save.call((next_state, None));
                                                },
                                                "Use"
                                            }
                                        }
                                        if is_custom {
                                            button {
                                                r#type: "button",
                                                class: "rounded-lg border border-border px-3 py-2 text-sm transition hover:bg-accent",
                                                disabled: !provider_state_ready || *is_saving.read(),
                                                onclick: move |_| {
                                                    editing_provider_id.set(Some(provider_id_for_edit.clone()));
                                                    name.set(provider_clone.name.clone());
                                                    provider_id.set(provider_clone.id.clone());
                                                    base_url.set(provider_clone.base_url.clone());
                                                    api_key.set(match &provider_clone.auth {
                                                        ProviderAuth::BearerToken(value) | ProviderAuth::XApiKey(value) => value.clone(),
                                                        ProviderAuth::PpqManaged { .. } | ProviderAuth::Routstr { .. } => String::new(),
                                                    });
                                                    provider_kind.set(provider_clone.provider_kind.clone());
                                                    model_name.set(provider_clone.default_model.clone().unwrap_or_default());
                                                    save_error.set(None);
                                                },
                                                "Edit"
                                            }
                                            button {
                                                r#type: "button",
                                                class: "rounded-lg border border-red-500/20 px-3 py-2 text-sm text-red-600 transition hover:bg-red-500/10 dark:text-red-400",
                                                disabled: !provider_state_ready || *is_saving.read(),
                                                onclick: move |_| {
                                                    let mut next_state = state.peek().clone();
                                                    next_state.custom_providers.retain(|item| item.id != provider_id_for_delete);
                                                    next_state.selected_model_by_provider.remove(&provider_id_for_delete);
                                                    if next_state.selected_provider_id == provider_id_for_delete {
                                                        next_state.selected_provider_id.clear();
                                                        let remaining = resolve_providers(&next_state);
                                                        ai_provider_store::normalize_selected_provider_id(&mut next_state, &remaining);
                                                    }
                                                    let should_reset_editor = editing_provider_id.peek().as_deref()
                                                        == Some(provider_id_for_delete.as_str());
                                                    save.call((next_state, if should_reset_editor { Some(reset_editor) } else { None }));
                                                },
                                                "Delete"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            PpqSettingsPanel { sync, provider_state_ready }

            RoutstrSettingsPanel { sync, provider_state_ready }

            div { class: "rounded-xl border border-border bg-card p-6",
                h3 { class: "text-base font-semibold text-foreground",
                    if editing_provider_id.read().is_some() { "Edit Custom Provider" } else { "Add Custom Provider" }
                }
                p { class: "mt-1 text-sm text-muted-foreground",
                    "Configure a custom AI provider with local-only credentials, or pick a 1-click preset below."
                }
                div { class: "mt-3 flex flex-wrap items-center gap-2",
                    for preset in CUSTOM_PROVIDER_PRESETS {
                        button {
                            key: "{preset.id}",
                            r#type: "button",
                            disabled: !provider_state_ready || *is_saving.read(),
                            class: "inline-flex items-center gap-1.5 rounded-full border border-border bg-background px-3 py-1 text-xs font-medium text-foreground hover:border-primary/40 hover:bg-primary/5 transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                editing_provider_id.set(None);
                                name.set(preset.name.to_string());
                                provider_id.set(preset.id.to_string());
                                base_url.set(preset.base_url.to_string());
                                provider_kind.set(if preset.is_anthropic {
                                    AiProviderKind::Anthropic
                                } else {
                                    AiProviderKind::OpenAiCompatible
                                });
                                model_name.set(preset.default_model_hint.to_string());
                                save_error.set(None);
                                test_connection_action.reset();
                            },
                            SparklesIcon { class: "w-3 h-3 text-primary".to_string() }
                            "{preset.name}"
                        }
                    }
                }
                div { class: "mt-4 grid gap-4 md:grid-cols-2",
                    label { class: "block space-y-2",
                        span { class: "text-sm font-medium text-foreground", "Name *" }
                        input {
                            class: "w-full rounded-lg border border-border bg-background px-3 py-2 text-sm focus:outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2",
                            placeholder: "e.g., My Custom API",
                            value: "{name}",
                            disabled: !provider_state_ready || *is_saving.read(),
                            oninput: move |evt| name.set(evt.value()),
                        }
                    }
                    label { class: "block space-y-2",
                        span { class: "text-sm font-medium text-foreground", "ID *" }
                        input {
                            class: "w-full rounded-lg border border-border bg-background px-3 py-2 text-sm focus:outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2",
                            placeholder: "e.g., my-custom-api",
                            value: "{provider_id}",
                            disabled: !provider_state_ready || *is_saving.read(),
                            oninput: move |evt| provider_id.set(evt.value()),
                        }
                    }
                    label { class: "block space-y-2 md:col-span-2",
                        span { class: "text-sm font-medium text-foreground", "Base URL *" }
                        input {
                            class: "w-full rounded-lg border border-border bg-background px-3 py-2 text-sm focus:outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2",
                            placeholder: "https://api.example.com/v1",
                            value: "{base_url}",
                            disabled: !provider_state_ready || *is_saving.read(),
                            oninput: move |evt| base_url.set(evt.value()),
                        }
                    }
                    label { class: "block space-y-2",
                        span { class: "text-sm font-medium text-foreground", "API Format *" }
                        select {
                            class: "w-full rounded-lg border border-border bg-background px-3 py-2 text-sm focus:outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2",
                            disabled: !provider_state_ready || *is_saving.read(),
                            onchange: move |evt| {
                                provider_kind.set(match evt.value().as_str() {
                                    "anthropic" => AiProviderKind::Anthropic,
                                    _ => AiProviderKind::OpenAiCompatible,
                                });
                            },
                            option {
                                value: "openai_compatible",
                                selected: *provider_kind.read() == AiProviderKind::OpenAiCompatible,
                                "OpenAI Compatible"
                            }
                            option {
                                value: "anthropic",
                                selected: *provider_kind.read() == AiProviderKind::Anthropic,
                                "Anthropic"
                            }
                        }
                    }
                    label { class: "block space-y-2",
                        span { class: "text-sm font-medium text-foreground", "Default Model" }
                        input {
                            class: "w-full rounded-lg border border-border bg-background px-3 py-2 text-sm focus:outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2",
                            placeholder: "e.g., claude-sonnet-4-20250514",
                            value: "{model_name}",
                            disabled: !provider_state_ready || *is_saving.read(),
                            oninput: move |evt| model_name.set(evt.value()),
                        }
                        p { class: "text-xs text-muted-foreground", "Optional preferred model. Available models are still discovered automatically (falling back to this model if discovery is unavailable)." }
                    }
                    {
                        let is_local_endpoint = crate::services::ai_chat::is_local_or_private_base_url(
                            &normalize_base_url(&base_url.read()),
                        );
                        let key_is_empty = api_key.read().trim().is_empty();
                        rsx! {
                            div { class: "space-y-2 md:col-span-2",
                                span { class: "text-sm font-medium text-foreground", "Authentication" }
                                p { class: "text-sm text-muted-foreground",
                                    if is_local_endpoint && key_is_empty {
                                        "None (Local)"
                                    } else {
                                        "API Key"
                                    }
                                }
                            }
                            label { class: "block space-y-2 md:col-span-2",
                                span { class: "text-sm font-medium text-foreground",
                                    if is_local_endpoint {
                                        "API Key (optional for local server)"
                                    } else {
                                        "API Key *"
                                    }
                                }
                                input {
                                    r#type: "password",
                                    autocomplete: "new-password",
                                    placeholder: if is_local_endpoint {
                                        "Optional for Ollama / local servers"
                                    } else {
                                        "Enter provider API key"
                                    },
                                    class: "w-full rounded-lg border border-border bg-background px-3 py-2 text-sm focus:outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2",
                                    value: "{api_key}",
                                    disabled: !provider_state_ready || *is_saving.read(),
                                    oninput: move |evt| api_key.set(evt.value()),
                                }
                            }
                        }
                    }
                }

                if let Some(err) = save_error.read().as_ref() {
                    p { class: "mt-4 text-sm text-red-600 dark:text-red-400", "{err}" }
                }

                if let Some(res) = test_connection_action.value() {
                    match res {
                        Ok(count_sig) => {
                            let count = *count_sig.read();
                            rsx! {
                                div { class: "mt-4 inline-flex items-center gap-1.5 rounded-lg border border-emerald-500/30 bg-emerald-500/10 px-3 py-1.5 text-xs font-medium text-emerald-700 dark:text-emerald-300",
                                    CheckCircleIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Connected · {count} model(s) discovered"
                                }
                            }
                        }
                        Err(err) => rsx! {
                            div { class: "mt-4 inline-flex items-center gap-1.5 rounded-lg border border-destructive/30 bg-destructive/10 px-3 py-1.5 text-xs font-medium text-destructive",
                                WarningTriangleAltIcon { class: "w-3.5 h-3.5".to_string() }
                                "{err}"
                            }
                        },
                    }
                }

                div { class: "mt-5 flex flex-wrap items-center gap-3",
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 rounded-lg border border-border px-4 py-2 text-sm font-medium transition hover:bg-accent disabled:cursor-not-allowed disabled:opacity-60 cursor-pointer",
                        disabled: !provider_state_ready
                            || test_connection_action.pending()
                            || base_url.read().trim().is_empty()
                            || (!crate::services::ai_chat::is_local_or_private_base_url(
                                &normalize_base_url(&base_url.read()),
                            ) && api_key.read().trim().is_empty()),
                        onclick: move |_| {
                            let url = normalize_base_url(&base_url.peek());
                            let key = sanitize_provider_input(&api_key.peek());
                            let kind = provider_kind.peek().clone();
                            let auth = match kind {
                                AiProviderKind::Anthropic => ProviderAuth::XApiKey(key),
                                AiProviderKind::Ppq | AiProviderKind::OpenAiCompatible => ProviderAuth::BearerToken(key),
                            };
                            let probe = AiProviderConfig {
                                id: "probe".to_string(),
                                name: sanitize_provider_input(&name.peek()),
                                base_url: url,
                                provider_kind: kind,
                                auth,
                                is_builtin: false,
                                default_model: None,
                            };
                            test_connection_action.call(probe);
                        },
                        RefreshIcon { class: if test_connection_action.pending() { "w-3.5 h-3.5 animate-spin".to_string() } else { "w-3.5 h-3.5".to_string() } }
                        if test_connection_action.pending() { "Testing..." } else { "Test Connection" }
                    }
                    button {
                        r#type: "button",
                        class: "rounded-lg bg-primary px-4 py-2 text-sm font-medium text-primary-foreground transition hover:bg-primary/90 disabled:cursor-not-allowed disabled:opacity-60",
                        disabled: !provider_state_ready || *is_saving.read(),
                        onclick: move |_| {
                            let editing = editing_provider_id.peek().clone();
                            let current_name = name.peek().clone();
                            let current_provider_id = provider_id.peek().clone();
                            let current_base_url = base_url.peek().clone();
                            let current_api_key = api_key.peek().clone();
                            let current_kind = provider_kind.peek().clone();
                            let current_model = model_name.peek().clone();
                            let current_state = state.peek().clone();
                            match build_custom_provider(
                                &current_name,
                                &current_provider_id,
                                &current_base_url,
                                &current_api_key,
                                &current_kind,
                                &current_model,
                                &current_state,
                                editing.as_deref(),
                            ) {
                                Ok(provider) => {
                                    let mut next_state = current_state;
                                    let current_selected = next_state.selected_provider_id.clone();
                                    if let Some(original_id) = editing.as_deref() {
                                        if let Some(existing) = next_state
                                            .custom_providers
                                            .iter_mut()
                                            .find(|item| item.id == original_id)
                                        {
                                            *existing = provider.clone();
                                        }
                                        if original_id != provider.id
                                            && let Some(saved_model) = next_state.selected_model_by_provider.remove(original_id) {
                                                next_state.selected_model_by_provider.insert(provider.id.clone(), saved_model);
                                            }
                                        if Some(current_selected.as_str()) == editing.as_deref() {
                                            next_state.selected_provider_id = provider.id.clone();
                                        }
                                    } else {
                                        next_state.custom_providers.push(provider.clone());
                                        next_state.selected_provider_id = provider.id.clone();
                                    }
                                    save.call((next_state, Some(reset_editor)));
                                }
                                Err(err) => save_error.set(Some(err)),
                            }
                        },
                        if *is_saving.read() {
                            "Saving..."
                        } else if editing_provider_id.read().is_some() {
                            "Save Provider"
                        } else {
                            "Add Provider"
                        }
                    }
                    if editing_provider_id.read().is_some() {
                        button {
                            r#type: "button",
                            class: "rounded-lg border border-border px-4 py-2 text-sm transition hover:bg-accent",
                            disabled: !provider_state_ready || *is_saving.read(),
                            onclick: move |_| {
                                editing_provider_id.set(None);
                                name.set(String::new());
                                provider_id.set(String::new());
                                base_url.set(String::new());
                                api_key.set(String::new());
                                provider_kind.set(AiProviderKind::OpenAiCompatible);
                                model_name.set(String::new());
                                save_error.set(None);
                            },
                            {tr("common.cancel")}
                        }
                    }
                }
            }

            div { class: "rounded-xl border border-border bg-card p-6 space-y-5",
                div {
                    h3 { class: "text-base font-semibold text-foreground",
                        "Tools & MCP Servers"
                    }
                    p { class: "mt-1 text-sm text-muted-foreground",
                        "Control Web-of-Trust search/analytics tools and optional Streamable HTTP MCP servers available to Nostrich."
                    }
                }

                div { class: "rounded-lg border border-border p-4 flex items-start justify-between gap-4",
                    div { class: "space-y-1",
                        p { class: "text-sm font-medium text-foreground",
                            "Brainstorm Web-of-Trust & Search MCP tools"
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Enables event search & NIP-45 counts via search.brainstorm.world/mcp and GrapeRank trust, profile, connection, and merchant tools via api.brainstorm.world. Works automatically across Web, Desktop, and Mobile with no sign-in required."
                        }
                    }
                    label { class: "relative inline-flex items-center cursor-pointer shrink-0",
                        input {
                            r#type: "checkbox",
                            class: "sr-only peer",
                            aria_label: "Enable Brainstorm Web-of-Trust and Search MCP tools",
                            checked: state.read().enable_brainstorm_mcp,
                            disabled: !provider_state_ready || *is_saving.read(),
                            onchange: move |evt| {
                                let mut next_state = state.peek().clone();
                                next_state.enable_brainstorm_mcp = evt.checked();
                                save.call((next_state, None));
                            },
                        }
                        div { class: "w-11 h-6 bg-muted rounded-full peer peer-checked:bg-primary transition-colors" }
                        div { class: "absolute left-1 top-1 w-4 h-4 bg-white rounded-full transition-transform peer-checked:translate-x-5" }
                    }
                }

                div { class: "space-y-3",
                    h4 { class: "text-sm font-semibold text-foreground",
                        "Custom Streamable HTTP MCP Servers"
                    }
                    if state.read().custom_mcp_servers.is_empty() {
                        p { class: "text-xs text-muted-foreground",
                            "No custom MCP servers configured yet."
                        }
                    } else {
                        div { class: "space-y-2",
                            for server in state.read().custom_mcp_servers.iter() {
                                {
                                    let srv_id_toggle = server.id.clone();
                                    let srv_id_del = server.id.clone();
                                    let srv_endpoint_test = server.endpoint.clone();
                                    let srv_token_test = server.bearer_token.clone();
                                    let srv_name_test = server.name.clone();
                                    let enabled = server.enabled;
                                    let display_ep = sanitize_display_base_url(&server.endpoint);
                                    rsx! {
                                        div {
                                            key: "{server.id}",
                                            class: "flex flex-col gap-2 rounded-lg border border-border p-3 md:flex-row md:items-center md:justify-between",
                                            div { class: "min-w-0",
                                                div { class: "flex items-center gap-2",
                                                    p { class: "text-sm font-medium text-foreground truncate", "{server.name}" }
                                                    if enabled {
                                                        span { class: "rounded-full bg-emerald-500/15 px-2 py-0.5 text-[11px] font-medium text-emerald-700 dark:text-emerald-400", "Enabled" }
                                                    } else {
                                                        span { class: "rounded-full bg-muted px-2 py-0.5 text-[11px] text-muted-foreground", "Paused" }
                                                    }
                                                }
                                                p { class: "text-xs text-muted-foreground break-all", "{display_ep}" }
                                            }
                                            div { class: "flex flex-wrap items-center gap-2 shrink-0",
                                                button {
                                                    r#type: "button",
                                                    class: "rounded-lg border border-border px-2.5 py-1.5 text-xs transition hover:bg-accent",
                                                    disabled: *mcp_testing.read(),
                                                    onclick: move |_| {
                                                        let ep = srv_endpoint_test.clone();
                                                        let tok = srv_token_test.clone();
                                                        let label = srv_name_test.clone();
                                                        let stamp = mcp_test_guard.bump();
                                                        let session_gen = crate::stores::auth_store::session_generation();
                                                        spawn(async move {
                                                            mcp_testing.set(true);
                                                            mcp_test_status.set(Some((true, format!("Testing {label}..."))));
                                                            let auth = match tok.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
                                                                Some(t) => McpAuth::Bearer(t.to_string()),
                                                                None => McpAuth::None,
                                                            };
                                                            let allow_priv = cfg!(not(target_arch = "wasm32"));
                                                            let sid = mcp_client::initialize(&ep, &auth, allow_priv)
                                                                .await
                                                                .ok()
                                                                .and_then(|i| i.session_id);
                                                            if mcp_test_guard.is_stale(stamp)
                                                                || !crate::stores::auth_store::session_current(session_gen)
                                                            {
                                                                return;
                                                            }
                                                            let outcome = mcp_client::list_tools(&ep, sid.as_deref(), &auth, allow_priv).await;
                                                            if mcp_test_guard.is_stale(stamp)
                                                                || !crate::stores::auth_store::session_current(session_gen)
                                                            {
                                                                return;
                                                            }
                                                            match outcome {
                                                                Ok(tools) => {
                                                                    mcp_test_status.set(Some((
                                                                        true,
                                                                        format!(
                                                                            "{label}: connected ({} tool{} discovered)",
                                                                            tools.len(),
                                                                            if tools.len() == 1 { "" } else { "s" }
                                                                        ),
                                                                    )));
                                                                }
                                                                Err(e) => {
                                                                    mcp_test_status.set(Some((false, format!("{label}: {e}"))));
                                                                }
                                                            }
                                                            mcp_testing.set(false);
                                                        });
                                                    },
                                                    "Test"
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "rounded-lg border border-border px-2.5 py-1.5 text-xs transition hover:bg-accent",
                                                    disabled: !provider_state_ready || *is_saving.read(),
                                                    onclick: move |_| {
                                                        let mut next_state = state.peek().clone();
                                                        if let Some(item) = next_state.custom_mcp_servers.iter_mut().find(|s| s.id == srv_id_toggle) {
                                                            item.enabled = !item.enabled;
                                                        }
                                                        crate::services::ai_tools::clear_mcp_cache();
                                                        save.call((next_state, None));
                                                    },
                                                    if enabled { "Disable" } else { "Enable" }
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "rounded-lg border border-red-500/20 px-2.5 py-1.5 text-xs text-red-600 transition hover:bg-red-500/10 dark:text-red-400",
                                                    disabled: !provider_state_ready || *is_saving.read(),
                                                    onclick: move |_| {
                                                        let mut next_state = state.peek().clone();
                                                        next_state.custom_mcp_servers.retain(|s| s.id != srv_id_del);
                                                        crate::services::ai_tools::clear_mcp_cache();
                                                        save.call((next_state, None));
                                                    },
                                                    "Remove"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if let Some((ok, status)) = mcp_test_status.read().as_ref() {
                        div {
                            class: if *ok {
                                "inline-flex items-center gap-1.5 text-xs text-emerald-700 dark:text-emerald-400"
                            } else {
                                "inline-flex items-center gap-1.5 text-xs text-destructive"
                            },
                            if *ok {
                                CheckCircleIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                            } else {
                                WarningTriangleAltIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                            }
                            span { "{status}" }
                        }
                    }

                    div { class: "grid gap-3 pt-2 md:grid-cols-2",
                        label { class: "block space-y-1",
                            span { class: "text-xs font-medium text-foreground", "Server Name *" }
                            input {
                                class: "w-full rounded-lg border border-border bg-background px-3 py-2 text-sm",
                                placeholder: "e.g., My Docs MCP",
                                value: "{mcp_name}",
                                disabled: !provider_state_ready || *is_saving.read(),
                                oninput: move |evt| mcp_name.set(evt.value()),
                            }
                        }
                        label { class: "block space-y-1",
                            span { class: "text-xs font-medium text-foreground", "Bearer Token (optional)" }
                            input {
                                r#type: "password",
                                autocomplete: "new-password",
                                class: "w-full rounded-lg border border-border bg-background px-3 py-2 text-sm",
                                placeholder: "Optional Authorization header",
                                value: "{mcp_bearer}",
                                disabled: !provider_state_ready || *is_saving.read(),
                                oninput: move |evt| mcp_bearer.set(evt.value()),
                            }
                        }
                        label { class: "block space-y-1 md:col-span-2",
                            span { class: "text-xs font-medium text-foreground", "Streamable HTTP Endpoint URL *" }
                            input {
                                class: "w-full rounded-lg border border-border bg-background px-3 py-2 text-sm",
                                placeholder: "https://mcp.example.com/mcp",
                                value: "{mcp_endpoint}",
                                disabled: !provider_state_ready || *is_saving.read(),
                                oninput: move |evt| mcp_endpoint.set(evt.value()),
                            }
                        }
                    }

                    if let Some(err) = mcp_error.read().as_ref() {
                        p { class: "text-xs text-red-600 dark:text-red-400", "{err}" }
                    }

                    button {
                        r#type: "button",
                        class: "rounded-lg border border-border px-3 py-2 text-sm font-medium transition hover:bg-accent disabled:opacity-60",
                        disabled: !provider_state_ready || *is_saving.read(),
                        onclick: move |_| {
                            let label = sanitize_provider_input(&mcp_name.peek());
                            let raw_ep = mcp_endpoint.peek().trim().to_string();
                            let token = sanitize_provider_input(&mcp_bearer.peek());
                            if label.is_empty() {
                                mcp_error.set(Some("Server name is required".to_string()));
                                return;
                            }
                            let allow_priv = cfg!(not(target_arch = "wasm32"));
                            let valid_ep = match mcp_client::validate_mcp_endpoint(&raw_ep, allow_priv) {
                                Ok(u) => u,
                                Err(e) => {
                                    mcp_error.set(Some(e.to_string()));
                                    return;
                                }
                            };
                            let slug: String = label
                                .chars()
                                .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
                                .collect::<String>()
                                .trim_matches('-')
                                .to_string();
                            let id = format!(
                                "{}-{}",
                                if slug.is_empty() { "mcp" } else { slug.as_str() },
                                crate::platform::timestamp::now_millis() % 100_000
                            );
                            let mut next_state = state.peek().clone();
                            next_state.custom_mcp_servers.push(CustomMcpServer {
                                id,
                                name: label,
                                endpoint: valid_ep,
                                bearer_token: (!token.is_empty()).then_some(token),
                                enabled: true,
                            });
                            mcp_name.set(String::new());
                            mcp_endpoint.set(String::new());
                            mcp_bearer.set(String::new());
                            mcp_error.set(None);
                            crate::services::ai_tools::clear_mcp_cache();
                            save.call((next_state, None));
                        },
                        "Add MCP Server"
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_custom_provider(
    name: &str,
    provider_id: &str,
    base_url: &str,
    api_key: &str,
    provider_kind: &AiProviderKind,
    model_name: &str,
    state: &AiProviderState,
    editing_provider_id: Option<&str>,
) -> Result<CustomAiProvider, String> {
    let name = sanitize_provider_input(name);
    let provider_id = sanitize_provider_input(provider_id);
    let base_url = normalize_base_url(base_url);
    let api_key = sanitize_provider_input(api_key);

    if name.is_empty() {
        return Err("Name is required".to_string());
    }
    if provider_id.is_empty() {
        return Err("ID is required".to_string());
    }
    if provider_id == ppq_provider(None).id {
        return Err("ID is reserved for the built-in PPQ provider".to_string());
    }
    if provider_id == routstr_provider(None).id {
        return Err("ID is reserved for the built-in Routstr provider".to_string());
    }
    if base_url.is_empty() {
        return Err("Base URL is required".to_string());
    }
    validate_provider_base_url(&base_url)?;
    if api_key.is_empty() && !crate::services::ai_chat::is_local_or_private_base_url(&base_url) {
        return Err("API key is required".to_string());
    }

    let is_different_original = match editing_provider_id {
        Some(original) => original != provider_id,
        None => true,
    };
    let duplicate = state
        .custom_providers
        .iter()
        .any(|provider| provider.id == provider_id && is_different_original);
    if duplicate {
        return Err("ID must be unique across custom providers".to_string());
    }

    Ok(CustomAiProvider {
        id: provider_id,
        name,
        base_url,
        api_key,
        provider_kind: provider_kind.clone(),
        default_model: if model_name.trim().is_empty() {
            None
        } else {
            Some(model_name.trim().to_string())
        },
    })
}

fn validate_provider_base_url(base_url: &str) -> Result<(), String> {
    crate::services::ai_chat::validate_provider_base_url(base_url)
}

fn sanitize_display_base_url(base_url: &str) -> String {
    match Url::parse(base_url) {
        Ok(mut parsed) => {
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
            parsed.set_query(None);
            parsed.set_fragment(None);
            parsed.to_string().trim_end_matches('/').to_string()
        }
        Err(_) => LEADING_CREDENTIALS_REGEX
            .replace(base_url, "")
            .trim_end_matches('/')
            .to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_custom_provider_input() {
        let state = AiProviderState::default();
        let provider = build_custom_provider(
            " Custom ",
            " custom ",
            " https://api.example.com/v1/ ",
            " secret ",
            &AiProviderKind::OpenAiCompatible,
            "",
            &state,
            None,
        )
        .unwrap();

        assert_eq!(provider.name, "Custom");
        assert_eq!(provider.id, "custom");
        assert_eq!(provider.base_url, "https://api.example.com/v1");
        assert_eq!(provider.api_key, "secret");
        assert_eq!(provider.default_model, None);
    }

    #[test]
    fn stores_default_model_when_provided() {
        let state = AiProviderState::default();
        let provider = build_custom_provider(
            "Test",
            "test",
            "https://api.example.com/v1",
            "secret",
            &AiProviderKind::Anthropic,
            " claude-sonnet-4-20250514 ",
            &state,
            None,
        )
        .unwrap();

        assert_eq!(
            provider.default_model,
            Some("claude-sonnet-4-20250514".to_string())
        );
    }

    #[test]
    fn rejects_insecure_public_base_url() {
        let err = validate_provider_base_url("http://api.example.com/v1").unwrap_err();
        assert!(err.contains("https"));
    }

    #[test]
    fn allows_insecure_private_development_base_url() {
        assert!(validate_provider_base_url("http://127.0.0.1:11434/v1").is_ok());
        assert!(validate_provider_base_url("http://192.168.1.15:8080/v1").is_ok());
    }

    #[test]
    fn rejects_base_url_with_embedded_credentials() {
        let err = validate_provider_base_url("https://user:pass@example.com/v1").unwrap_err();
        assert!(err.contains("credentials"));
    }

    #[test]
    fn rejects_base_url_with_query_or_fragment() {
        assert!(validate_provider_base_url("https://api.example.com/v1?token=secret").is_err());
        assert!(validate_provider_base_url("https://api.example.com/v1#fragment").is_err());
    }

    #[test]
    fn allows_empty_api_key_for_local_ollama_but_requires_it_for_public_hosts() {
        let state = AiProviderState::default();
        for local_url in [
            "http://127.0.0.1:11434/v1",
            "http://localhost:11434/v1",
            "http://192.168.1.5:11434/v1",
        ] {
            let p = build_custom_provider(
                "Ollama (Local)",
                "ollama",
                local_url,
                "",
                &AiProviderKind::OpenAiCompatible,
                "llama3.2",
                &state,
                None,
            )
            .expect("empty api key should be allowed for local/LAN endpoints");
            assert!(p.api_key.is_empty());
        }

        let err = build_custom_provider(
            "OpenAI",
            "openai",
            "https://api.openai.com/v1",
            "",
            &AiProviderKind::OpenAiCompatible,
            "",
            &state,
            None,
        )
        .unwrap_err();
        assert!(err.contains("API key"));
    }
}
