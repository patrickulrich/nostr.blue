//! Local accessible toast notification system (replacement for `nostrblue-ui::toast`).
//!
//! Avoids pulling `nostrblue-ui`, `dioxus-sdk-time`, `dioxus-logger`, `tracing-wasm`,
//! `palette`, and `time` into the release WASM bundle, while keeping the exact CSS classes
//! and `Toasts` / `ToastOptions` / `consume_toast` API used throughout `nostr.blue`.

use dioxus::prelude::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

static NEXT_TOAST_ID: AtomicUsize = AtomicUsize::new(1);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToastType {
    Success,
    #[default]
    Info,
    Warning,
    Error,
}

impl ToastType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToastOptions {
    pub description: Option<String>,
    pub duration: Option<Duration>,
    pub permanent: bool,
}

impl ToastOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn duration(mut self, duration: Duration) -> Self {
        self.duration = Some(duration);
        self
    }

    #[allow(dead_code)]
    pub fn permanent(mut self, permanent: bool) -> Self {
        self.permanent = permanent;
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToastItem {
    pub id: usize,
    pub title: String,
    pub description: Option<String>,
    pub toast_type: ToastType,
    pub duration: Option<Duration>,
    pub permanent: bool,
}

#[derive(Clone, Copy, PartialEq)]
pub struct Toasts {
    items: Signal<Vec<ToastItem>>,
    default_duration: Duration,
    max_toasts: usize,
}

impl Toasts {
    pub fn show(&self, title: String, toast_type: ToastType, opts: ToastOptions) {
        let id = NEXT_TOAST_ID.fetch_add(1, Ordering::Relaxed);
        let duration = if opts.permanent {
            None
        } else {
            Some(opts.duration.unwrap_or(self.default_duration))
        };
        let item = ToastItem {
            id,
            title,
            description: opts.description,
            toast_type,
            duration,
            permanent: opts.permanent,
        };
        let mut items = self.items;
        let Ok(mut list) = items.try_write() else {
            return;
        };
        list.insert(0, item);
        if list.len() > self.max_toasts {
            list.truncate(self.max_toasts);
        }
    }

    pub fn info(&self, title: String, opts: ToastOptions) {
        self.show(title, ToastType::Info, opts);
    }

    pub fn success(&self, title: String, opts: ToastOptions) {
        self.show(title, ToastType::Success, opts);
    }

    pub fn warning(&self, title: String, opts: ToastOptions) {
        self.show(title, ToastType::Warning, opts);
    }

    pub fn error(&self, title: String, opts: ToastOptions) {
        self.show(title, ToastType::Error, opts);
    }

    pub fn remove(&self, id: usize) {
        let mut items = self.items;
        if let Ok(mut list) = items.try_write() {
            list.retain(|item| item.id != id);
        }
    }
}

/// Obtain the active [`Toasts`] handle from the nearest [`ToastProvider`].
/// Uses `consume_context` (not `use_context`) so callers may invoke it inside
/// component bodies, `use_effect` hooks, and event handlers alike.
pub fn consume_toast() -> Toasts {
    consume_context::<Toasts>()
}

pub fn show_queued_toast(toast_api: Toasts, event_label: &str) {
    toast_api.info(
        format!("{} queued", event_label),
        ToastOptions::new()
            .description("View publish queue →")
            .duration(Duration::from_secs(4)),
    );
}

#[derive(Props, Clone, PartialEq)]
pub struct ToastProviderProps {
    #[props(default = Duration::from_secs(5))]
    pub default_duration: Duration,
    #[props(default = 5)]
    pub max_toasts: usize,
    pub children: Element,
}

#[component]
pub fn ToastProvider(props: ToastProviderProps) -> Element {
    let items = use_signal(Vec::<ToastItem>::new);
    let api = Toasts {
        items,
        default_duration: props.default_duration,
        max_toasts: props.max_toasts.max(1),
    };
    use_context_provider(|| api);

    let list = items.read().clone();
    let count = list.len();

    rsx! {
        document::Link { rel: "stylesheet", href: asset!("./style.css") }
        {props.children}
        if count > 0 {
            div {
                class: "toast-container",
                role: "region",
                aria_label: "Notifications",
                ol {
                    class: "toast-list",
                    style: "--toast-count: {count}; --toast-padding: 0.75rem;",
                    for (idx, item) in list.into_iter().enumerate() {
                        ToastEntry {
                            key: "{item.id}",
                            item,
                            index: idx,
                            api,
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn ToastEntry(item: ToastItem, index: usize, api: Toasts) -> Element {
    let toast_id = item.id;
    let duration = item.duration;
    let permanent = item.permanent;

    // Auto-dismiss lives in `ToastProvider`'s root subtree so closing the modal
    // that triggered the toast never cancels its dismissal timer.
    use_future(move || async move {
        if permanent {
            return;
        }
        let Some(dur) = duration else {
            return;
        };
        let ms = dur.as_millis().clamp(1, u64::MAX as u128) as u64;
        let mut eval = document::eval(
            r#"
            const ms = await dioxus.recv();
            await new Promise((resolve) => setTimeout(resolve, ms));
            dioxus.send(true);
            "#,
        );
        if eval.send(ms).is_ok() && eval.recv::<bool>().await.is_ok() {
            api.remove(toast_id);
        }
    });

    let is_top = index == 0;
    let is_even = index.is_multiple_of(2);

    rsx! {
        li { class: "toast-item",
            div {
                class: "toast",
                role: "status",
                "aria-live": if item.toast_type == ToastType::Error { "assertive" } else { "polite" },
                "data-type": item.toast_type.as_str(),
                "data-top": if is_top { Some("true") } else { None },
                "data-toast-even": if is_even { Some("true") } else { None },
                "data-toast-odd": if !is_even { Some("true") } else { None },
                style: "--toast-index: {index};",
                div { class: "toast-content",
                    div { class: "toast-title", "{item.title}" }
                    if let Some(ref desc) = item.description {
                        div { class: "toast-description", "{desc}" }
                    }
                }
                button {
                    r#type: "button",
                    class: "toast-close",
                    aria_label: "Dismiss notification",
                    onclick: move |_| api.remove(toast_id),
                    "×"
                }
            }
        }
    }
}
