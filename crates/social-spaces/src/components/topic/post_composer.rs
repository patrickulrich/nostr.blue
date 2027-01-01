//! Topic Post Composer Component
//! Supports standard Nostr identity OR volatile RAM-only Anonymous Mode (`SessionPerThread` /
//! `FreshBurner`) with optional NIP-13 PoW, optional Subject title, NIP-7D `kind 11` threads,
//! and `>>short_id` quoting.
use crate::components::icons::{LockIcon, ShieldIcon, SparklesIcon, XIcon};
use crate::components::{MediaUploader, MentionAutocomplete};
use crate::hooks::{calculate_multi_hash, use_stale_guard, use_unsaved_changes};
use crate::platform::editor_dom;
use crate::stores::auth_store;
use crate::stores::content::topic_draft_store;
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::topic_store::{
    create_topic_post_with_options, reply_to_topic_post_with_options, AnonMode,
    TopicPost, TopicPublishOptions,
};
use dioxus::prelude::*;
use nostr::key::PublicKey;

#[component]
pub fn TopicPostComposer(
    #[props(default)] topic: Option<String>,
    #[props(default)] reply_to: Option<TopicPost>,
    #[props(default)] quote_insert: Option<Signal<Option<String>>>,
    #[props(default)] on_cancel_reply: Option<EventHandler<()>>,
    #[props(default)] on_success: Option<EventHandler<String>>,
) -> Element {
    let has_signer = *HAS_SIGNER.read();
    let active_pubkey = auth_store::AUTH_STATE.read().pubkey.clone();
    let mut content = use_signal(String::new);
    let mut subject = use_signal(String::new);
    let mut topic_input = use_signal(|| topic.clone().unwrap_or_default());
    let mut anon_mode = use_signal(move || {
        if has_signer {
            AnonMode::Off
        } else {
            AnonMode::SessionPerThread
        }
    });
    let mut pow_bits = use_signal(move || {
        if has_signer {
            0u8
        } else {
            nostrblue_protocol::topics::DEFAULT_ANON_POW_BITS
        }
    });
    let mut use_nip7d = use_signal(|| false);
    let mut submitting = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut show_media_uploader = use_signal(|| false);
    let mut media_urls: Signal<Vec<String>> = use_signal(Vec::new);
    let mut draft_restored_flag = use_signal(|| false);
    let autosave_guard = use_stale_guard();
    let textarea_id = use_signal(|| std::rc::Rc::new(format!("topic-textarea-{}", uuid::Uuid::new_v4())));

    // Append `>>short_id` when user clicks Quote on a post in the thread
    use_effect(move || {
        if let Some(mut q_sig) = quote_insert {
            let maybe_quote = q_sig.read().clone();
            if let Some(short_id) = maybe_quote {
                q_sig.set(None);
                let mut next = content.peek().clone();
                if !next.is_empty() && !next.ends_with('\n') {
                    next.push('\n');
                }
                next.push_str(&format!(">>{short_id}\n"));
                content.set(next.clone());
                let tid = textarea_id.peek().clone();
                spawn(async move {
                    editor_dom::write_value_and_caret(&tid, &next, next.len()).await;
                });
            }
        }
    });

    let content_hash = use_memo(move || {
        let c = content.read();
        let t = topic_input.read();
        let s = subject.read();
        let m = media_urls.read().join("\0");
        calculate_multi_hash(&[&c, &t, &s, &m])
    });
    let unsaved = use_unsaved_changes(content_hash);

    let is_reply = reply_to.is_some();
    let topic_locked = topic.is_some();
    let mut thread_participants = Vec::new();
    if let Some(ref parent) = reply_to
        && let Ok(pk) = PublicKey::parse(&parent.pubkey)
    {
        thread_participants.push(pk);
    }

    // Restore (and reset across account switches) drafts inside a reactive effect
    // keyed on active pubkey so Account A's draft can never leak into Account B.
    let initial_topic_for_reset = topic.clone().unwrap_or_default();
    use_effect(use_reactive(
        (&active_pubkey, &is_reply, &topic_locked, &initial_topic_for_reset),
        move |(pk_opt, reply_mode, locked, default_topic)| {
            autosave_guard.bump();
            content.set(String::new());
            subject.set(String::new());
            media_urls.write().clear();
            draft_restored_flag.set(false);
            if locked {
                topic_input.set(default_topic);
            } else {
                topic_input.set(String::new());
            }
            if !reply_mode
                && !locked
                && let Some(pk) = pk_opt
                && let Some(draft) = topic_draft_store::read_topic_draft(&pk)
                && !draft.content.is_empty()
            {
                topic_input.set(draft.topic);
                content.set(draft.content);
                draft_restored_flag.set(true);
            }
        },
    ));

    let cur_anon = *anon_mode.read();
    let cur_pow = *pow_bits.read();

    // Debounced draft autosave in an effect (never mutate storage/signals during render)
    let content_for_save = content.read().clone();
    let topic_for_save = topic_input.read().clone();
    use_effect(use_reactive(
        (&active_pubkey, &is_reply, &cur_anon, &content_for_save, &topic_for_save),
        move |(pk_opt, reply_mode, anon, c_val, t_val)| {
            let stamp = autosave_guard.bump();
            if reply_mode || anon != AnonMode::Off || c_val.trim().is_empty() {
                return;
            }
            let Some(pk) = pk_opt else {
                return;
            };
            spawn(async move {
                crate::platform::timer::sleep_ms(1500).await;
                if autosave_guard.is_stale(stamp) {
                    return;
                }
                if auth_store::get_pubkey().as_deref() != Some(pk.as_str()) {
                    return;
                }
                let now = crate::platform::timestamp::now_secs();
                topic_draft_store::save_topic_draft(
                    &pk,
                    &topic_draft_store::TopicPostDraft {
                        topic: t_val,
                        content: c_val,
                        saved_at: now,
                    },
                );
            });
        },
    ));

    rsx! {
        div { class: "bg-card border border-border/80 rounded-2xl p-4 space-y-3",
            if let Some(ref parent) = reply_to {
                div { class: "flex items-center justify-between gap-2 px-3 py-1.5 rounded-xl bg-muted/60 text-xs",
                    span { class: "text-muted-foreground truncate",
                        "Replying to "
                        span { class: "font-mono font-semibold text-primary",
                            ">>{nostrblue_protocol::topics::short_post_id(&parent.id)}"
                        }
                    }
                    if let Some(cancel) = on_cancel_reply {
                        button {
                            r#type: "button",
                            class: "p-0.5 rounded-full hover:bg-accent text-muted-foreground cursor-pointer",
                            onclick: move |_| cancel.call(()),
                            XIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }
                }
            }

            if *draft_restored_flag.read() && !content.read().trim().is_empty() {
                div { class: "text-xs text-muted-foreground italic", "Draft restored" }
            }

            // Topic & Subject fields (new root threads)
            if !is_reply {
                div { class: "grid sm:grid-cols-2 gap-2.5",
                    if !topic_locked {
                        div {
                            label { class: "block text-xs font-semibold text-muted-foreground mb-1",
                                "Board"
                            }
                            div { class: "flex items-center gap-1",
                                span { class: "text-muted-foreground font-bold", "#" }
                                input {
                                    class: "flex-1 bg-muted/50 border border-border rounded-xl px-3 py-1.5 text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                    r#type: "text",
                                    placeholder: "bitcoin, rust, cooking…",
                                    value: "{topic_input}",
                                    oninput: move |e| topic_input.set(e.value()),
                                }
                            }
                        }
                    }
                    div { class: if topic_locked { "sm:col-span-2" } else { "" },
                        label { class: "block text-xs font-semibold text-muted-foreground mb-1",
                            "Subject (optional)"
                        }
                        input {
                            class: "w-full bg-muted/50 border border-border rounded-xl px-3 py-1.5 text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                            r#type: "text",
                            placeholder: "Thread title or subject…",
                            value: "{subject}",
                            oninput: move |e| subject.set(e.value()),
                        }
                    }
                }
            }

            // Content textarea
            {
                let participants = thread_participants.clone();
                rsx! {
                    MentionAutocomplete {
                        content,
                        on_input: move |new_value: String| content.set(new_value),
                        placeholder: if is_reply {
                            "Write a reply (use >>shortid to quote)…".to_string()
                        } else {
                            "Start a thread on this board…".to_string()
                        },
                        rows: 3,
                        class: "w-full bg-muted/40 border border-border rounded-xl px-3 py-2 text-sm resize-y min-h-[84px] focus:outline-hidden focus:ring-2 focus:ring-primary/50".to_string(),
                        disabled: *submitting.read(),
                        textarea_id: Some(textarea_id),
                        thread_participants: participants,
                    }
                }
            }

            // Identity mode (Identity | Session Anon | Fresh Burner) + PoW + NIP-7D wire option
            div { class: "flex flex-wrap items-center justify-between gap-2 text-xs",
                div { class: "inline-flex items-center rounded-full bg-muted/80 p-0.5",
                    if has_signer {
                        button {
                            r#type: "button",
                            class: if cur_anon == AnonMode::Off {
                                "px-2.5 py-1 rounded-full bg-background text-foreground font-semibold shadow-xs cursor-pointer"
                            } else {
                                "px-2.5 py-1 rounded-full text-muted-foreground hover:text-foreground cursor-pointer"
                            },
                            onclick: move |_| {
                                anon_mode.set(AnonMode::Off);
                                pow_bits.set(0);
                            },
                            "My Identity"
                        }
                    }
                    button {
                        r#type: "button",
                        class: if cur_anon == AnonMode::SessionPerThread {
                            "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-background text-primary font-semibold shadow-xs cursor-pointer"
                        } else {
                            "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-muted-foreground hover:text-foreground cursor-pointer"
                        },
                        title: "Stable ephemeral RAM key for this thread",
                        onclick: move |_| {
                            anon_mode.set(AnonMode::SessionPerThread);
                            if *pow_bits.peek() == 0 {
                                pow_bits.set(nostrblue_protocol::topics::DEFAULT_ANON_POW_BITS);
                            }
                        },
                        LockIcon { class: "w-3 h-3".to_string() }
                        "Session Anon"
                    }
                    button {
                        r#type: "button",
                        class: if cur_anon == AnonMode::FreshBurner {
                            "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-background text-primary font-semibold shadow-xs cursor-pointer"
                        } else {
                            "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-muted-foreground hover:text-foreground cursor-pointer"
                        },
                        title: "Brand-new one-time key for this single post",
                        onclick: move |_| {
                            anon_mode.set(AnonMode::FreshBurner);
                            if *pow_bits.peek() == 0 {
                                pow_bits.set(nostrblue_protocol::topics::DEFAULT_ANON_POW_BITS);
                            }
                        },
                        SparklesIcon { class: "w-3 h-3".to_string() }
                        "Fresh Burner"
                    }
                }

                div { class: "flex items-center gap-2 flex-wrap",
                    if cur_anon != AnonMode::Off {
                        div { class: "inline-flex items-center gap-1 rounded-full bg-muted/70 px-2 py-0.5",
                            span { class: "text-[11px] text-muted-foreground", "PoW:" }
                            for bits in [0u8, 12, 16] {
                                button {
                                    key: "pow-{bits}",
                                    r#type: "button",
                                    class: if cur_pow == bits {
                                        "px-1.5 py-0.5 rounded-full bg-primary text-primary-foreground text-[10px] font-mono font-semibold cursor-pointer"
                                    } else {
                                        "px-1.5 py-0.5 rounded-full text-[10px] font-mono text-muted-foreground hover:text-foreground cursor-pointer"
                                    },
                                    onclick: move |_| pow_bits.set(bits),
                                    if bits == 0 { "Off" } else { "{bits}b" }
                                }
                            }
                        }
                    }
                    if !is_reply {
                        label { class: "inline-flex items-center gap-1.5 text-[11px] text-muted-foreground cursor-pointer",
                            input {
                                r#type: "checkbox",
                                checked: *use_nip7d.read(),
                                onchange: move |e| use_nip7d.set(e.checked()),
                            }
                            "NIP-7D (kind 11)"
                        }
                    }
                }
            }

            // Honest IP/Tor privacy notice when Anonymous Mode is active
            if cur_anon != AnonMode::Off {
                div { class: "flex items-start gap-2 px-3 py-2 rounded-xl bg-amber-500/10 border border-amber-500/20 text-[11px] text-amber-800 dark:text-amber-300",
                    ShieldIcon { class: "w-3.5 h-3.5 shrink-0 mt-0.5".to_string() }
                    span {
                        "Anonymous burner key lives in volatile RAM only (zero link to your Nostr identity, cleared on logout). Relays still see your network IP unless you use Tor or a VPN."
                    }
                }
            }

            // Media previews
            if !media_urls.read().is_empty() {
                div { class: "flex gap-2 flex-wrap",
                    for (idx, url) in media_urls.read().iter().enumerate() {
                        div { key: "{idx}", class: "relative group",
                            img {
                                src: "{url}",
                                class: "w-16 h-16 object-cover rounded-lg border border-border",
                            }
                            button {
                                r#type: "button",
                                class: "absolute -top-1 -right-1 w-5 h-5 bg-destructive text-white rounded-full text-xs flex items-center justify-center opacity-0 group-hover:opacity-100 transition cursor-pointer",
                                onclick: {
                                    let mut urls_signal = media_urls;
                                    move |_| {
                                        let mut urls = urls_signal.write();
                                        let mut new_urls: Vec<String> = urls.drain(..).collect();
                                        if idx < new_urls.len() {
                                            new_urls.remove(idx);
                                        }
                                        urls.extend(new_urls);
                                    }
                                },
                                "×"
                            }
                        }
                    }
                }
            }

            // Action bar
            div { class: "flex items-center justify-between gap-2",
                button {
                    r#type: "button",
                    class: if *show_media_uploader.read() {
                        "p-1.5 rounded-lg bg-primary/10 text-primary transition cursor-pointer"
                    } else {
                        "p-1.5 rounded-lg hover:bg-accent text-muted-foreground transition cursor-pointer"
                    },
                    title: "Attach image",
                    onclick: move |_| show_media_uploader.toggle(),
                    svg {
                        "aria-hidden": "true",
                        class: "w-5 h-5",
                        xmlns: "http://www.w3.org/2000/svg",
                        view_box: "0 0 24 24",
                        fill: "none",
                        stroke: "currentColor",
                        stroke_width: "2",
                        stroke_linecap: "round",
                        stroke_linejoin: "round",
                        rect { x: "3", y: "3", width: "18", height: "18", rx: "2", ry: "2" }
                        circle { cx: "9", cy: "9", r: "2" }
                        path { d: "m21 15-3.086-3.086a2 2 0 0 0-2.828 0L6 21" }
                    }
                }
                if let Some(err) = &*error.read() {
                    span { class: "text-xs text-destructive flex-1 text-center", "{err}" }
                }
                button {
                    r#type: "button",
                    class: "px-4 py-1.5 text-xs font-semibold rounded-full bg-primary text-primary-foreground hover:bg-primary/90 transition disabled:opacity-50 cursor-pointer",
                    disabled: content.read().trim().is_empty()
                        || (!is_reply && {
                            let raw = topic_input.read().trim().to_string();
                            let stripped = raw.strip_prefix('#').unwrap_or(&raw);
                            !stripped.chars().any(|c| c.is_ascii_alphanumeric())
                        })
                        || *submitting.read(),
                    onclick: move |_| {
                        let text = content.peek().trim().to_string();
                        let topic_name = if is_reply {
                            String::new()
                        } else if topic_locked {
                            topic.clone().unwrap_or_default()
                        } else {
                            let raw = topic_input.peek().trim().to_string();
                            let stripped = raw.strip_prefix('#').unwrap_or(&raw);
                            let sanitized: String = stripped
                                .to_lowercase()
                                .chars()
                                .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' })
                                .collect();
                            sanitized
                                .split('-')
                                .filter(|s| !s.is_empty())
                                .collect::<Vec<_>>()
                                .join("-")
                        };
                        if text.is_empty() {
                            return;
                        }
                        let reply = reply_to.clone();
                        let on_success = on_success;
                        let urls = media_urls.peek().clone();
                        let clear_id = (*textarea_id.peek()).clone();
                        let subj = {
                            let s = subject.peek().trim().to_string();
                            (!s.is_empty()).then_some(s)
                        };
                        let opts = TopicPublishOptions {
                            anon_mode: *anon_mode.peek(),
                            pow_bits: *pow_bits.peek(),
                            subject: subj,
                            use_nip7d_thread: *use_nip7d.peek(),
                        };

                        submitting.set(true);
                        error.set(None);

                        spawn(async move {
                            let result = if let Some(parent) = &reply {
                                reply_to_topic_post_with_options(parent, &text, urls, opts).await
                            } else {
                                create_topic_post_with_options(&topic_name, &text, urls, opts).await
                            };

                            match result {
                                Ok(event_id) => {
                                    content.set(String::new());
                                    subject.set(String::new());
                                    editor_dom::write_value_and_caret(&clear_id, "", 0).await;
                                    media_urls.write().clear();
                                    unsaved.reset();
                                    show_media_uploader.set(false);
                                    if !is_reply
                                        && let Some(pk) = auth_store::get_pubkey()
                                    {
                                        topic_draft_store::clear_topic_draft(&pk);
                                    }
                                    draft_restored_flag.set(false);
                                    if let Some(handler) = on_success {
                                        handler.call(event_id);
                                    }
                                }
                                Err(e) => error.set(Some(e)),
                            }
                            submitting.set(false);
                        });
                    },
                    if *submitting.read() {
                        if cur_pow > 0 { "Mining PoW & Posting…" } else { "Posting…" }
                    } else if is_reply {
                        if cur_anon != AnonMode::Off { "Reply Anon" } else { "Reply" }
                    } else if cur_anon != AnonMode::Off {
                        "Post Anon"
                    } else {
                        "Post Thread"
                    }
                }
            }

            if *show_media_uploader.read() {
                MediaUploader {
                    on_upload: move |url: String| {
                        media_urls.write().push(url);
                        show_media_uploader.set(false);
                    },
                    button_label: "Upload Image".to_string(),
                    show_server_selector: false,
                }
            }
        }
    }
}
