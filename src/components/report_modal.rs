use crate::stores::nostr_client;
use dioxus::prelude::*;
use crate::components::modal::DialogTitle;
use crate::components::Modal;
use crate::components::modal::ModalSize;
#[derive(Props, Clone, PartialEq)]
pub struct ReportModalProps {
    pub event_id: String,
    pub author_pubkey: String,
    /// BUD-09: blob hashes referenced by the content; the report is also
    /// sent to the `/report` endpoint of every configured Blossom server.
    #[props(default)]
    pub blob_hashes: Vec<String>,
    /// Optional NIP-72 community coordinate (`34550:<pubkey>:<d>`) attached as an `a` tag
    /// so community moderators see the report in their Mod Center queue.
    #[props(default)]
    pub community_a_tag: Option<String>,
    pub on_close: EventHandler<()>,
}
#[component]
pub fn ReportModal(props: ReportModalProps) -> Element {
    let open = use_signal(|| true);
    let mut selected_type = use_signal(|| "spam".to_string());
    let mut details = use_signal(String::new);
    let mut also_block_user = use_signal(|| false);
    let mut loading = use_signal(|| false);
    let mut error_msg = use_signal(|| None::<String>);
    let mut success = use_signal(|| false);
    let event_id = props.event_id.clone();
    let author_pubkey = props.author_pubkey.clone();
    let on_close = props.on_close;
    let report_types = [
        ("spam", "Spam"),
        ("nudity", "Nudity / NSFW"),
        ("profanity", "Hateful Speech"),
        ("illegal", "Illegal Content"),
        ("malware", "Malware / Virus"),
        ("other", "Other"),
    ];
    let handle_report = move |_| {
        let event_id = event_id.clone();
        let author_pubkey = author_pubkey.clone();
        let blob_hashes = props.blob_hashes.clone();
        let community_a_tag = props.community_a_tag.clone();
        let on_close = on_close;
        let report_type = selected_type.read().clone();
        let report_details = details.read().clone();
        let block_author = *also_block_user.read();
        loading.set(true);
        error_msg.set(None);
        spawn(async move {
            let details_opt = if report_details.is_empty() {
                None
            } else {
                Some(report_details)
            };
            let extra_tags = community_a_tag
                .map(|a| vec![nostr::event::Tag::custom("a", vec![a])])
                .unwrap_or_default();
            match nostr_client::report_post_with_extra_tags(
                event_id.clone(),
                author_pubkey.clone(),
                report_type,
                details_opt,
                blob_hashes,
                extra_tags,
            )
            .await
            {
                Ok(_) => {
                    // Actually hide the reported post in the user's private mute list
                    // (and optionally block its author) so the UI confirmation matches reality.
                    if let Err(e) = nostr_client::mute_post(event_id).await {
                        log::warn!("Reported post, but failed to add to mute list: {}", e);
                    }
                    if block_author
                        && let Err(e) = nostr_client::block_user(author_pubkey).await {
                            log::warn!("Reported post, but failed to block author: {}", e);
                        }
                    log::info!("Post reported successfully");
                    success.set(true);
                    loading.set(false);
                    spawn(async move {
                        crate::platform::timer::sleep(std::time::Duration::from_secs(2)).await;
                        on_close.call(());
                    });
                }
                Err(e) => {
                    log::error!("Failed to report post: {}", e);
                    error_msg.set(Some(format!("Failed to report: {}", e)));
                    loading.set(false);
                }
            }
        });
    };
    rsx! {
        Modal {
            open: open,
            size: ModalSize::Md,
            class: "bg-background p-6 mx-4".to_string(),
            on_close: Some(EventHandler::new(move |_| {
                on_close.call(());
            })),
            div { class: "flex justify-between items-center mb-4",
                DialogTitle { class: "text-xl font-bold", "Report Post" }
                button {
                    class: "text-muted-foreground hover:text-foreground",
                    onclick: move |_| on_close.call(()),
                    "✕"
                }
            }
            if *success.read() {
                div { class: "mb-4 p-3 bg-green-500/10 border border-green-500/20 rounded-lg text-green-600",
                    "✓ Report submitted successfully. The post has been hidden."
                }
            }
            if !*success.read() {
                div { class: "space-y-4",
                    div {
                        label { class: "block text-sm font-medium mb-2", "Reason for reporting" }
                        select {
                            class: "w-full px-3 py-2 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary",
                            value: "{selected_type}",
                            onchange: move |e| selected_type.set(e.value().clone()),
                            for (value , label) in report_types.iter() {
                                option { value: "{value}", "{label}" }
                            }
                        }
                    }
                    div {
                        label { class: "block text-sm font-medium mb-2",
                            "Additional details (optional)"
                        }
                        textarea {
                            class: "w-full px-3 py-2 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary resize-none",
                            rows: 3,
                            placeholder: "Provide additional context about why you're reporting this post...",
                            value: "{details}",
                            oninput: move |e| details.set(e.value().clone()),
                        }
                    }
                    label { class: "flex items-center gap-2 text-sm text-muted-foreground cursor-pointer select-none",
                        input {
                            r#type: "checkbox",
                            class: "rounded border-border",
                            checked: *also_block_user.read(),
                            onchange: move |e| also_block_user.set(e.checked()),
                        }
                        "Also block this author"
                    }
                    if let Some(err) = error_msg.read().as_ref() {
                        div { class: "text-red-500 text-sm", "{err}" }
                    }
                    div { class: "flex gap-2 justify-end pt-2",
                        button {
                            class: "px-4 py-2 text-sm text-muted-foreground hover:text-foreground",
                            disabled: *loading.read(),
                            onclick: move |_| on_close.call(()),
                            "Cancel"
                        }
                        button {
                            class: "px-4 py-2 text-sm bg-red-500 hover:bg-red-600 text-white rounded-lg disabled:opacity-50 disabled:cursor-not-allowed",
                            disabled: *loading.read(),
                            onclick: handle_report,
                            if *loading.read() {
                                "Reporting..."
                            } else {
                                "Submit Report"
                            }
                        }
                    }
                }
            }
        }
    }
}
