//! Per-show auto-download toggle for podcast show pages (native only).
//!
//! Sits next to the Share button on the RSS show page. Enabling records the
//! flag and immediately enqueues the newest `episodes_per_show` episodes
//! (Settings → Downloads); disabling stops future auto-downloads but keeps
//! already-downloaded files.

#[cfg(feature = "native")]
use crate::components::icons;
use dioxus::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub struct ShowAutoDownloadButtonProps {
    pub feed_url: String,
    pub title: Option<String>,
    pub image: Option<String>,
    /// Extra classes for the button element.
    #[props(default)]
    pub class: String,
}

#[component]
pub fn ShowAutoDownloadButton(props: ShowAutoDownloadButtonProps) -> Element {
    #[cfg(not(feature = "native"))]
    {
        let _ = props;
        return rsx! {};
    }
    #[cfg(feature = "native")]
    {
        let feed_url = props.feed_url.clone();
        let mut enabled = use_resource({
            let feed_url = feed_url.clone();
            move || {
                let feed_url = feed_url.clone();
                async move {
                    crate::stores::downloads::sync::show_auto_download_enabled(&feed_url).await
                }
            }
        });
        let mut auto_queue = use_resource({
            let feed_url = feed_url.clone();
            move || {
                let feed_url = feed_url.clone();
                async move {
                    crate::stores::downloads::sync::show_auto_queue_enabled(&feed_url).await
                }
            }
        });
        let mut busy = use_signal(|| false);
        let mut queue_busy = use_signal(|| false);
        let is_on = (*enabled.read()).unwrap_or(false);
        let is_auto_queue = (*auto_queue.read()).unwrap_or(false);
        let title_text = if is_on {
            "Auto-download ON — tap to stop downloading new episodes"
        } else {
            "Auto-download OFF — tap to download new episodes automatically"
        };
        let queue_title = if is_auto_queue {
            "Auto-queue ON — new auto-downloaded episodes are added to Up Next"
        } else {
            "Auto-queue OFF — tap to add newly auto-downloaded episodes to Up Next"
        };
        let is_busy = *busy.read();
        let is_queue_busy = *queue_busy.read();
        let btn_class = if is_on {
            format!(
                "p-2 rounded-full transition text-primary hover:bg-muted {}",
                props.class
            )
        } else {
            format!("p-2 hover:bg-muted rounded-full transition {}", props.class)
        };
        let queue_btn_class = if is_auto_queue {
            format!(
                "p-2 rounded-full transition text-primary hover:bg-muted {}",
                props.class
            )
        } else {
            format!("p-2 hover:bg-muted rounded-full transition text-muted-foreground {}", props.class)
        };
        rsx! {
            button {
                r#type: "button",
                class: "{btn_class}",
                title: "{title_text}",
                disabled: is_busy,
                onclick: {
                    let feed_url = props.feed_url.clone();
                    let title = props.title.clone();
                    let image = props.image.clone();
                    move |_| {
                        if *busy.peek() {
                            return;
                        }
                        busy.set(true);
                        let feed_url = feed_url.clone();
                        let title = title.clone();
                        let image = image.clone();
                        let next = !is_on;
                        spawn(async move {
                            let result = crate::stores::downloads::sync::toggle_show_auto_download(
                                &feed_url,
                                title.as_deref(),
                                image.as_deref(),
                                next,
                            )
                            .await;
                            if let Err(e) = result {
                                log::error!("Failed to toggle auto-download: {}", e);
                            }
                            enabled.restart();
                            busy.set(false);
                        });
                    }
                },
                if is_on {
                    icons::CheckCircleIcon { class: "w-5 h-5".to_string() }
                } else {
                    icons::DownloadIcon { class: "w-5 h-5".to_string() }
                }
            }
            if is_on {
                button {
                    r#type: "button",
                    class: "{queue_btn_class}",
                    title: "{queue_title}",
                    disabled: is_queue_busy,
                    onclick: {
                        let feed_url = props.feed_url.clone();
                        move |_| {
                            if *queue_busy.peek() {
                                return;
                            }
                            queue_busy.set(true);
                            let feed_url = feed_url.clone();
                            let next = !is_auto_queue;
                            spawn(async move {
                                if let Err(e) = crate::stores::downloads::sync::toggle_show_auto_queue(
                                    &feed_url,
                                    next,
                                )
                                .await
                                {
                                    log::error!("Failed to toggle auto-queue: {}", e);
                                }
                                auto_queue.restart();
                                queue_busy.set(false);
                            });
                        }
                    },
                    icons::ListIcon { class: "w-5 h-5" }
                }
            }
        }
    }
}
