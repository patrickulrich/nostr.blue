//! OPML 2.0 Import & Export Modal for Podcast Subscriptions.
//!
//! - Import: upload `.opml`/`.xml` file or paste OPML XML, preview parsed feeds,
//!   select which shows to subscribe to, and batch-import (auto-skipping music/musicL).
//! - Export: batch-resolves subscribed GUIDs to RSS feed URLs and saves a clean
//!   OPML 2.0 XML file via `platform::download::save_file`.

use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::{icons, Modal};
use crate::hooks::{use_file_picker, FilePicked, FileSpec};
use crate::services::podcast_index;
use crate::stores::{nostr_client, podcast_subscription};
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;
use nostrblue_protocol::audio::opml::{parse_opml, OpmlFeed};
use std::collections::HashSet;

#[cfg(feature = "mobile_platform")]
const OPML_FILE_SPEC: FileSpec = FileSpec {
    // Android SAF often reports `.opml` files as `application/octet-stream` or
    // `text/plain` without preserving extensions; `parse_opml` validates XML.
    accept: "*/*",
    max_bytes: 5 * 1024 * 1024,
};

#[cfg(not(feature = "mobile_platform"))]
const OPML_FILE_SPEC: FileSpec = FileSpec {
    accept: ".opml,.xml,text/xml,application/xml,text/x-opml",
    max_bytes: 5 * 1024 * 1024,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum OpmlTab {
    Import,
    Export,
}

#[component]
pub fn OpmlModal(on_close: EventHandler<()>) -> Element {
    let open = use_signal(|| true);
    let mut tab = use_signal(|| OpmlTab::Import);
    let xml_text = use_signal(String::new);
    let parsed_feeds = use_signal(Vec::<OpmlFeed>::new);
    let mut selected_urls = use_signal(HashSet::<String>::new);
    let parse_error = use_signal(|| None::<String>);
    let mut importing = use_signal(|| false);
    let mut import_report = use_signal(|| None::<podcast_subscription::OpmlImportReport>);
    let mut exporting = use_signal(|| false);
    let mut export_status = use_signal(|| None::<String>);
    let opml_picker = use_file_picker();

    let parse_input = move |raw: String| {
        let mut xml_text = xml_text;
        let mut import_report = import_report;
        let mut parsed_feeds = parsed_feeds;
        let mut selected_urls = selected_urls;
        let mut parse_error = parse_error;
        xml_text.set(raw.clone());
        import_report.set(None);
        if raw.trim().is_empty() {
            parsed_feeds.set(Vec::new());
            selected_urls.set(HashSet::new());
            parse_error.set(None);
            return;
        }
        match parse_opml(&raw) {
            Ok(feeds) => {
                let all_urls: HashSet<String> = feeds.iter().map(|f| f.xml_url.clone()).collect();
                selected_urls.set(all_urls);
                parsed_feeds.set(feeds);
                parse_error.set(None);
            }
            Err(e) => {
                parsed_feeds.set(Vec::new());
                selected_urls.set(HashSet::new());
                parse_error.set(Some(e));
            }
        }
    };

    let handle_picked_opml = move |result: FilePicked| {
        let mut parsed_feeds = parsed_feeds;
        let mut selected_urls = selected_urls;
        let mut parse_error = parse_error;
        match result {
            Ok(file) => match String::from_utf8(file.bytes) {
                Ok(text) => parse_input(text),
                Err(_) => {
                    parsed_feeds.set(Vec::new());
                    selected_urls.set(HashSet::new());
                    parse_error.set(Some(
                        "Selected file is not valid UTF-8 OPML/XML text.".to_string(),
                    ));
                }
            },
            Err(err) => {
                let lower = err.to_ascii_lowercase();
                if !lower.contains("cancel") {
                    parse_error.set(Some(format!("Could not read OPML file: {err}")));
                }
            }
        }
    };

    let run_import = move |_| {
        let selected = selected_urls.read().clone();
        let chosen: Vec<OpmlFeed> = parsed_feeds
            .read()
            .iter()
            .filter(|f| selected.contains(&f.xml_url))
            .cloned()
            .collect();
        if chosen.is_empty() || *importing.read() {
            return;
        }
        importing.set(true);
        import_report.set(None);
        spawn(async move {
            let report = podcast_subscription::import_opml_feeds(&chosen).await;
            import_report.set(Some(report));
            importing.set(false);
        });
    };

    let run_export = move |_| {
        if *exporting.read() {
            return;
        }
        exporting.set(true);
        export_status.set(None);
        spawn(async move {
            let subs = podcast_subscription::get_rss_subscriptions();
            let mut opml_feeds: Vec<OpmlFeed> = Vec::new();
            let mut missing_guids: Vec<String> = Vec::new();
            for sub in &subs {
                if let Some(ref url) = sub.feed_url {
                    opml_feeds.push(OpmlFeed {
                        title: sub
                            .title
                            .clone()
                            .or_else(|| sub.podcast_guid.clone())
                            .unwrap_or_else(|| url.clone()),
                        xml_url: url.clone(),
                        html_url: None,
                        category: None,
                        medium: Some("podcast".to_string()),
                    });
                } else if let Some(ref guid) = sub.podcast_guid {
                    missing_guids.push(guid.clone());
                }
            }
            if !missing_guids.is_empty()
                && nostr_client::has_signer()
                && let Ok(batch) = podcast_index::get_podcasts_batch_by_guid(&missing_guids).await
            {
                for guid in missing_guids {
                    let key = guid.trim().to_ascii_lowercase();
                    if let Some(feed) = batch.get(&key)
                        && !feed.url.is_empty()
                    {
                        opml_feeds.push(OpmlFeed {
                            title: feed.title.clone(),
                            xml_url: feed.url.clone(),
                            html_url: feed.link.clone(),
                            category: None,
                            medium: feed.medium.clone(),
                        });
                    }
                }
            }
            if opml_feeds.is_empty() {
                export_status.set(Some("No RSS podcast subscriptions found to export.".into()));
                exporting.set(false);
                return;
            }
            let xml = podcast_subscription::export_subscriptions_opml(&opml_feeds);
            match crate::platform::download::save_file(
                "nostr-blue-podcasts.opml",
                &xml,
                "text/x-opml",
            ) {
                Ok(()) => {
                    export_status.set(Some(format!(
                        "Exported {} podcast(s) to nostr-blue-podcasts.opml.",
                        opml_feeds.len()
                    )));
                }
                Err(e) => {
                    export_status.set(Some(format!("Export failed: {e}")));
                }
            }
            exporting.set(false);
        });
    };

    let current_tab = *tab.read();
    let feeds_snapshot = parsed_feeds.read().clone();
    let selected_count = selected_urls.read().len();
    let sub_count = podcast_subscription::get_rss_subscriptions().len();

    rsx! {
        Modal {
            open: open,
            size: ModalSize::Lg,
            class: "rounded-xl overflow-hidden".to_string(),
            on_close: move |_| on_close.call(()),
            div { class: "p-4 border-b border-border flex items-center justify-between",
                DialogTitle { class: "text-lg font-bold", "OPML Import & Export" }
                button {
                    r#type: "button",
                    class: "p-2 hover:bg-accent rounded-lg transition",
                    onclick: move |_| on_close.call(()),
                    icons::XMarkAlt3Icon { class: "w-5 h-5".to_string() }
                }
            }
            div { class: "flex border-b border-border px-4 gap-4",
                button {
                    r#type: "button",
                    class: if current_tab == OpmlTab::Import {
                        "py-2.5 text-sm font-medium text-primary border-b-2 border-primary"
                    } else {
                        "py-2.5 text-sm font-medium text-muted-foreground hover:text-foreground border-b-2 border-transparent"
                    },
                    onclick: move |_| tab.set(OpmlTab::Import),
                    "Import OPML"
                }
                button {
                    r#type: "button",
                    class: if current_tab == OpmlTab::Export {
                        "py-2.5 text-sm font-medium text-primary border-b-2 border-primary"
                    } else {
                        "py-2.5 text-sm font-medium text-muted-foreground hover:text-foreground border-b-2 border-transparent"
                    },
                    onclick: move |_| tab.set(OpmlTab::Export),
                    "Export OPML ({sub_count})"
                }
            }

            div { class: "p-4 space-y-4 max-h-[70vh] overflow-y-auto scrollbar-styled",
                if current_tab == OpmlTab::Import {
                    div { class: "space-y-3",
                        div { class: "flex flex-wrap items-center justify-between gap-2",
                            p { class: "text-xs text-muted-foreground",
                                "Upload an OPML 2.0 file or paste its XML below. Music feeds are automatically skipped."
                            }
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 rounded-lg text-xs font-medium bg-secondary hover:bg-accent cursor-pointer shrink-0 disabled:opacity-50",
                                disabled: *importing.read(),
                                onclick: move |_| opml_picker.pick(OPML_FILE_SPEC, handle_picked_opml),
                                "Choose .opml File"
                            }
                            input {
                                id: "{opml_picker.input_id()}",
                                r#type: "file",
                                accept: OPML_FILE_SPEC.accept,
                                class: "hidden",
                                disabled: *importing.read(),
                                onchange: move |_| opml_picker.take_input(OPML_FILE_SPEC, handle_picked_opml),
                            }
                        }
                        textarea {
                            rows: "4",
                            class: "w-full px-3 py-2 text-xs font-mono bg-muted rounded-lg border border-border focus:outline-hidden focus:ring-2 focus:ring-primary",
                            placeholder: "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<opml version=\"2.0\">...",
                            value: "{xml_text}",
                            disabled: *importing.read(),
                            oninput: move |e| parse_input(e.value()),
                        }
                        if let Some(err) = parse_error.read().as_ref() {
                            div { class: "p-3 rounded-lg bg-destructive/10 text-destructive text-xs",
                                "{err}"
                            }
                        }
                        if !feeds_snapshot.is_empty() {
                            div { class: "border border-border rounded-lg overflow-hidden",
                                div { class: "px-3 py-2 bg-muted/40 border-b border-border flex items-center justify-between text-xs",
                                    span { class: "font-medium",
                                        "{selected_count} of {feeds_snapshot.len()} podcast(s) selected"
                                    }
                                    div { class: "flex gap-2",
                                        button {
                                            r#type: "button",
                                            class: "text-primary hover:underline",
                                            onclick: {
                                                let feeds = feeds_snapshot.clone();
                                                move |_| {
                                                    selected_urls.set(feeds.iter().map(|f| f.xml_url.clone()).collect());
                                                }
                                            },
                                            "Select all"
                                        }
                                        button {
                                            r#type: "button",
                                            class: "text-muted-foreground hover:underline",
                                            onclick: move |_| selected_urls.set(HashSet::new()),
                                            "None"
                                        }
                                    }
                                }
                                div { class: "max-h-52 overflow-y-auto scrollbar-styled divide-y divide-border/60",
                                    for feed in &feeds_snapshot {
                                        {
                                            let url = feed.xml_url.clone();
                                            let checked = selected_urls.read().contains(&url);
                                            rsx! {
                                                label {
                                                    key: "{url}",
                                                    class: "flex items-center gap-2.5 px-3 py-2 hover:bg-muted/40 cursor-pointer text-xs",
                                                    input {
                                                        r#type: "checkbox",
                                                        checked: checked,
                                                        onchange: {
                                                            let url = url.clone();
                                                            move |_| {
                                                                let mut set = selected_urls.write();
                                                                if set.contains(&url) {
                                                                    set.remove(&url);
                                                                } else {
                                                                    set.insert(url.clone());
                                                                }
                                                            }
                                                        },
                                                    }
                                                    div { class: "flex-1 min-w-0",
                                                        div { class: "font-medium text-foreground truncate", "{feed.title}" }
                                                        div { class: "text-muted-foreground truncate", "{feed.xml_url}" }
                                                    }
                                                    if let Some(ref cat) = feed.category {
                                                        span { class: "px-1.5 py-0.5 rounded bg-muted text-muted-foreground shrink-0",
                                                            "{cat}"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(report) = import_report.read().as_ref() {
                            div { class: "p-3 rounded-lg bg-primary/10 border border-primary/20 text-xs space-y-1",
                                div { class: "font-medium text-foreground",
                                    "Import finished: {report.subscribed} subscribed · {report.already_subscribed} already subscribed · {report.failed.len()} failed"
                                }
                                for (name, err) in &report.failed {
                                    div { class: "text-destructive", "{name}: {err}" }
                                }
                            }
                        }
                        div { class: "flex justify-end gap-2 pt-2",
                            button {
                                r#type: "button",
                                class: "px-4 py-2 rounded-lg text-sm hover:bg-accent transition",
                                onclick: move |_| on_close.call(()),
                                {tr("common.close")}
                            }
                            button {
                                r#type: "button",
                                class: "px-4 py-2 rounded-lg text-sm font-medium bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 transition",
                                disabled: *importing.read() || selected_count == 0,
                                onclick: run_import,
                                if *importing.read() {
                                    "Importing..."
                                } else {
                                    "Import {selected_count} Podcast(s)"
                                }
                            }
                        }
                    }
                } else {
                    div { class: "space-y-4 py-2",
                        p { class: "text-sm text-muted-foreground",
                            "Export your {sub_count} RSS podcast subscription(s) as a standard OPML 2.0 file compatible with any podcast app. Music feeds are automatically excluded."
                        }
                        if let Some(msg) = export_status.read().as_ref() {
                            div { class: "p-3 rounded-lg bg-muted text-xs text-foreground",
                                "{msg}"
                            }
                        }
                        div { class: "flex justify-end gap-2",
                            button {
                                r#type: "button",
                                class: "px-4 py-2 rounded-lg text-sm hover:bg-accent transition",
                                onclick: move |_| on_close.call(()),
                                {tr("common.close")}
                            }
                            button {
                                r#type: "button",
                                class: "px-4 py-2 rounded-lg text-sm font-medium bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 transition inline-flex items-center gap-1.5",
                                disabled: *exporting.read() || sub_count == 0,
                                onclick: run_export,
                                icons::DownloadIcon { class: "w-4 h-4" }
                                if *exporting.read() { "Exporting..." } else { "Download OPML 2.0" }
                            }
                        }
                    }
                }
            }
        }
    }
}
