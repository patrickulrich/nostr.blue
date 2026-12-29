//! BUD-10 `blossom:` URI & External Server Import Sheet for `/blossom`.
//!
//! Uses explicit submission guards so in-flight Blossom imports cannot be
//! cancelled or duplicated by re-clicks.

use dioxus::prelude::*;

use crate::components::icons::{
    AlertTriangleIcon, CheckCircleIcon, CloudIcon, DownloadIcon, LinkIcon, XIcon,
};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
use crate::stores::media::blossom_store;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ImportTab {
    BlossomUri,
    ExternalServer,
}

#[component]
pub fn ImportSheet(on_close: EventHandler<()>, on_imported: EventHandler<()>) -> Element {
    let modal_shown = use_signal(|| true);
    let mut tab = use_signal(|| ImportTab::BlossomUri);
    let mut uri_input = use_signal(String::new);
    let mut server_input = use_signal(String::new);
    let mut summary_msg = use_signal(|| None::<Result<String, String>>);

    let mut importing_uri = use_signal(|| false);
    let mut importing_server = use_signal(|| false);

    let busy = *importing_uri.read() || *importing_server.read();

    rsx! {
        Modal {
            open: modal_shown,
            size: ModalSize::Md,
            class: "rounded-2xl overflow-hidden flex flex-col".to_string(),
            on_close: move |_| {
                if !*importing_uri.peek() && !*importing_server.peek() {
                    on_close.call(());
                }
            },

            div { class: "flex items-center justify-between px-5 py-4 border-b border-border",
                div {
                    DialogTitle { class: "text-base font-semibold text-foreground", "Import Media to Your Library" }
                    p { class: "text-xs text-muted-foreground",
                        "Pull verified blobs from a BUD-10 URI or migrate from another Blossom server"
                    }
                }
                button {
                    r#type: "button",
                    disabled: busy,
                    aria_label: "Close import dialog",
                    class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer disabled:opacity-40",
                    onclick: move |_| on_close.call(()),
                    XIcon { class: "w-4 h-4".to_string() }
                }
            }

            div { class: "p-5 space-y-4",
                // Segmented mode toggle
                div { class: "grid grid-cols-2 gap-1.5 p-1 rounded-xl bg-muted/60 border border-border",
                    button {
                        r#type: "button",
                        class: if *tab.read() == ImportTab::BlossomUri {
                            "inline-flex items-center justify-center gap-1.5 py-2 rounded-lg bg-background text-foreground shadow-xs text-xs font-semibold cursor-pointer"
                        } else {
                            "inline-flex items-center justify-center gap-1.5 py-2 rounded-lg text-muted-foreground hover:text-foreground text-xs font-medium cursor-pointer"
                        },
                        onclick: move |_| {
                            tab.set(ImportTab::BlossomUri);
                            summary_msg.set(None);
                        },
                        LinkIcon { class: "w-3.5 h-3.5".to_string() }
                        "BUD-10 URI / URL"
                    }
                    button {
                        r#type: "button",
                        class: if *tab.read() == ImportTab::ExternalServer {
                            "inline-flex items-center justify-center gap-1.5 py-2 rounded-lg bg-background text-foreground shadow-xs text-xs font-semibold cursor-pointer"
                        } else {
                            "inline-flex items-center justify-center gap-1.5 py-2 rounded-lg text-muted-foreground hover:text-foreground text-xs font-medium cursor-pointer"
                        },
                        onclick: move |_| {
                            tab.set(ImportTab::ExternalServer);
                            summary_msg.set(None);
                        },
                        CloudIcon { class: "w-3.5 h-3.5".to_string() }
                        "External Server"
                    }
                }

                if *tab.read() == ImportTab::BlossomUri {
                    div { class: "space-y-2.5",
                        label { class: "block text-xs font-medium text-foreground",
                            "Paste a blossom:<sha256> URI or direct Blossom HTTPS URL"
                        }
                        input {
                            r#type: "text",
                            class: "w-full px-3 py-2.5 rounded-xl border border-border bg-background text-xs font-mono text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                            placeholder: "blossom:b1674191...png?xs=cdn.example.com",
                            value: "{uri_input}",
                            oninput: move |e| uri_input.set(e.value()),
                        }
                        p { class: "text-[11px] text-muted-foreground",
                            "Resolves xs server hints and author kind-10063 lists, verifies SHA-256 bytes locally, and uploads/mirrors to your primary Blossom server."
                        }
                        button {
                            r#type: "button",
                            disabled: busy || uri_input.read().trim().is_empty(),
                            class: "w-full inline-flex items-center justify-center gap-1.5 px-4 py-2.5 rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                if *importing_uri.peek() || *importing_server.peek() {
                                    return;
                                }
                                let raw = uri_input.peek().trim().to_string();
                                if raw.is_empty() {
                                    return;
                                }
                                summary_msg.set(None);
                                importing_uri.set(true);
                                spawn(async move {
                                    match blossom_store::import_blossom_uri(&raw).await {
                                        Ok(url) => {
                                            summary_msg.set(Some(Ok(format!(
                                                "Verified SHA-256 and mirrored into your primary server: {url}"
                                            ))));
                                            on_imported.call(());
                                        }
                                        Err(e) => {
                                            summary_msg.set(Some(Err(e)));
                                        }
                                    }
                                    importing_uri.set(false);
                                });
                            },
                            DownloadIcon { class: "w-3.5 h-3.5".to_string() }
                            if *importing_uri.read() { "Resolving & Verifying…" } else { "Import Blob" }
                        }
                    }
                } else {
                    div { class: "space-y-2.5",
                        label { class: "block text-xs font-medium text-foreground",
                            "External Blossom Server URL"
                        }
                        input {
                            r#type: "url",
                            class: "w-full px-3 py-2.5 rounded-xl border border-border bg-background text-xs font-mono text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                            placeholder: "https://old-blossom-host.example",
                            value: "{server_input}",
                            oninput: move |e| server_input.set(e.value()),
                        }
                        p { class: "text-[11px] text-muted-foreground",
                            "Lists blobs signed by your pubkey on that server (up to 50 per batch) and mirrors any missing items onto your primary Blossom server."
                        }
                        button {
                            r#type: "button",
                            disabled: busy || server_input.read().trim().is_empty(),
                            class: "w-full inline-flex items-center justify-center gap-1.5 px-4 py-2.5 rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                if *importing_uri.peek() || *importing_server.peek() {
                                    return;
                                }
                                let raw = server_input.peek().trim().to_string();
                                if raw.is_empty() {
                                    return;
                                }
                                summary_msg.set(None);
                                importing_server.set(true);
                                spawn(async move {
                                    match blossom_store::import_from_external_server(&raw).await {
                                        Ok(sum) => {
                                            summary_msg.set(Some(Ok(format!(
                                                "Found {} blob(s) on source server: {} imported, {} already present, {} failed.",
                                                sum.found, sum.imported, sum.already_present, sum.failed
                                            ))));
                                            if sum.imported > 0 {
                                                on_imported.call(());
                                            }
                                        }
                                        Err(e) => {
                                            summary_msg.set(Some(Err(e)));
                                        }
                                    }
                                    importing_server.set(false);
                                });
                            },
                            CloudIcon { class: "w-3.5 h-3.5".to_string() }
                            if *importing_server.read() { "Importing Library…" } else { "Import Missing Blobs" }
                        }
                    }
                }

                if let Some(res) = summary_msg.read().as_ref() {
                    match res {
                        Ok(msg) => rsx! {
                            div { class: "p-3 rounded-xl bg-emerald-500/12 border border-emerald-500/25 text-emerald-700 dark:text-emerald-300 text-xs flex items-start gap-2",
                                CheckCircleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                span { class: "break-all", "{msg}" }
                            }
                        },
                        Err(err) => rsx! {
                            div { class: "p-3 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-xs flex items-start gap-2",
                                AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                span { "{err}" }
                            }
                        },
                    }
                }
            }
        }
    }
}
