//! The share dialog.
//!
//! One dialog for everything that can be shared — a note, a video, an
//! episode, a track, a passage, a group, a repository. Its first page offers
//! the link (to copy, and — where `show_qr` is set, because the thing is met
//! in person — as a QR code), a post about it, and a private message. A post
//! is composed on a second page, with the link, the thing's own Nostr
//! reference, its media and its passage one button away.

use crate::components::icons::{
    ArrowLeftIcon, BarChartIcon, BookOpenIcon, CameraIcon, FileVideoIcon, HashIcon, Link2Icon,
    MessageCircleIcon, MusicIcon, QuranIcon, RssIcon, SendIcon, ShareIcon,
};
use crate::components::modal::{DialogDescription, DialogTitle, ModalSize};
use crate::components::{
    CopyButton, EmojiPicker, GifPicker, MediaUploader, Modal, PollCreatorModal, QrCodeSvg,
};
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::{dms, nostr_client};
use crate::utils::custom_emoji::{build_custom_emoji_tags, EmojiSelection};
use crate::utils::text::utf16_to_utf8_index;
use dioxus::prelude::*;
use nostr::nips::nip19::ToBech32;
use nostr_sdk::prelude::{Event as NostrEvent, EventBuilder, Kind, PublicKey};
use std::sync::atomic::{AtomicU32, Ordering};

/// Counts the dialogs, so that two open at once do not share an element id.
static NEXT_TEXTAREA_ID: AtomicU32 = AtomicU32::new(0);

/// What kind of thing is being shared. The words around it depend on it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ShareKind {
    Podcast,
    PodcastEpisode,
    MusicAlbum,
    MusicTrack,
    RadioStation,
    BibleVerse,
    QuranAyah,
    /// A group on a relay.
    Group,
    /// A repository.
    Repository,
    /// Anything that is a Nostr event, called what `route_for_kind` calls it.
    Event(&'static str),
}

impl ShareKind {
    /// What it is called in a sentence.
    fn label(self) -> &'static str {
        match self {
            Self::Podcast => "Podcast",
            Self::PodcastEpisode => "Episode",
            Self::MusicAlbum => "Album",
            Self::MusicTrack => "Track",
            Self::RadioStation => "Station",
            Self::BibleVerse => "Bible",
            Self::QuranAyah => "Quran",
            Self::Group => "Group",
            Self::Repository => "Repository",
            Self::Event(label) => label,
        }
    }

    /// The dialog's name on its first page.
    fn title(self) -> String {
        match self {
            Self::BibleVerse => "Share Verses".to_string(),
            Self::QuranAyah => "Share Ayahs".to_string(),
            _ => format!("Share {}", self.label()),
        }
    }

    fn placeholder(self) -> String {
        match self {
            Self::BibleVerse => "Share your thoughts about these verses...".to_string(),
            Self::QuranAyah => "Share your thoughts about these ayahs...".to_string(),
            _ => format!("Share your thoughts about this {}...", self.label().to_lowercase()),
        }
    }

    /// The passage button's name, for the kinds that carry a passage.
    fn passage_button(self) -> Option<&'static str> {
        match self {
            Self::BibleVerse => Some("Add Verse"),
            Self::QuranAyah => Some("Add Ayahs"),
            _ => None,
        }
    }

    fn dm_message(self, url: &str) -> String {
        match self {
            Self::BibleVerse => format!("Check out this Bible passage on nostr.blue: {url}"),
            Self::QuranAyah => format!("Check out this Quran passage on nostr.blue: {url}"),
            _ => format!(
                "Check out this {} on nostr.blue: {url}",
                self.label().to_lowercase()
            ),
        }
    }

    /// What stands in for a picture.
    fn icon(self) -> Element {
        match self {
            Self::Podcast | Self::PodcastEpisode => rsx! { RssIcon { class: "w-6 h-6 text-white" } },
            Self::MusicAlbum | Self::MusicTrack | Self::RadioStation => {
                rsx! { MusicIcon { class: "w-6 h-6 text-white" } }
            }
            Self::BibleVerse => rsx! { BookOpenIcon { class: "w-6 h-6 text-white" } },
            Self::QuranAyah => rsx! { QuranIcon { class: "w-6 h-6 text-white".to_string() } },
            Self::Group | Self::Repository | Self::Event(_) => {
                rsx! { ShareIcon { class: "w-6 h-6 text-white" } }
            }
        }
    }
}

/// What is being shared.
#[derive(Clone, PartialEq)]
pub struct ShareTarget {
    /// Its name, as shown.
    pub title: String,
    /// The page that shows it.
    pub url: String,
    pub kind: ShareKind,
    /// A picture of it.
    pub image_url: Option<String>,
    /// A passage to quote: the text of the verses or the ayahs.
    pub text: Option<String>,
    /// The thing's own reference on Nostr (`nostr:…`), when it has one: it
    /// goes into a post with a button, and is offered beside the link.
    pub nostr_uri: Option<String>,
    /// A media file behind it, to put into a post.
    pub media_url: Option<String>,
}

impl ShareTarget {
    fn new(title: String, url: String, kind: ShareKind, image_url: Option<String>) -> Self {
        Self {
            title,
            url,
            kind,
            image_url,
            text: None,
            nostr_uri: None,
            media_url: None,
        }
    }

    /// An event. Its title, its page, its Nostr reference and its media are
    /// read off the event; `web_url` is its page, for the routes that build
    /// it themselves.
    pub fn event(event: &NostrEvent, web_url: Option<String>) -> Self {
        let tag_value = |name: &str| {
            event
                .tags
                .iter()
                .find(|tag| tag.as_slice().first().map(|s| s.as_str()) == Some(name))
                .and_then(|tag| tag.as_slice().get(1).map(|s| s.to_string()))
        };
        // The address in the first `imeta`: `url <address>` within it.
        let media_url = event
            .tags
            .iter()
            .filter(|tag| tag.as_slice().first().map(|s| s.as_str()) == Some("imeta"))
            .filter_map(|tag| {
                tag.as_slice()
                    .iter()
                    .skip(1)
                    .find_map(|part| part.as_str().strip_prefix("url ").map(str::to_string))
            })
            .next();
        let reference = if event.kind.is_addressable() {
            event
                .coordinate()
                .and_then(|coordinate| coordinate.to_bech32().ok())
                .or_else(|| event.id.to_bech32().ok())
        } else {
            event.id.to_bech32().ok()
        };
        Self {
            title: tag_value("title").unwrap_or_else(|| "Check out this content".to_string()),
            url: web_url.unwrap_or_else(|| {
                crate::utils::route_for_kind::share_url_for_event(event)
            }),
            kind: ShareKind::Event(crate::utils::route_for_kind::content_label_for_event(event)),
            image_url: tag_value("image"),
            text: None,
            nostr_uri: reference.map(|reference| format!("nostr:{reference}")),
            media_url,
        }
    }

    /// Something with a page of its own — a podcast, an episode, a track, a
    /// passage — of which the caller already knows everything. `text` is the
    /// passage.
    pub fn content(
        title: String,
        url: String,
        kind: ShareKind,
        image_url: Option<String>,
        text: Option<String>,
    ) -> Self {
        Self {
            text,
            ..Self::new(title, url, kind, image_url)
        }
    }

    /// A repository: its page on nostr.blue, and its `naddr` as the Nostr
    /// link offered beside it.
    pub fn repository(name: String, naddr: String) -> Self {
        let origin = crate::stores::settings_store::get_canonical_external_origin();
        Self {
            nostr_uri: Some(format!("nostr:{naddr}")),
            ..Self::new(name, format!("{origin}/code/repo/{naddr}"), ShareKind::Repository, None)
        }
    }

    /// A group: its `naddr` link is the link, as it has no page of its own.
    pub fn group(group: &crate::stores::social::group_store::Group) -> Self {
        Self::new(
            group.name.clone().unwrap_or_else(|| group.id.clone()),
            crate::stores::social::group_store::share_uri(group).unwrap_or_default(),
            ShareKind::Group,
            group.picture.clone(),
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShareMode {
    Main,
    Nostr,
    Dm,
}

/// Which link is shown and copied: the page, or the thing's Nostr reference.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Link {
    Web,
    Nostr,
}

/// The caret's place in the text area, as an offset into its text in bytes.
fn caret_offset(textarea_id: &str, text: &str) -> usize {
    utf16_to_utf8_index(text, caret_utf16(textarea_id).unwrap_or(0))
}

#[cfg(feature = "web")]
fn caret_utf16(textarea_id: &str) -> Option<usize> {
    use wasm_bindgen::JsCast;

    let window = web_sys::window()?;
    let document = window.document()?;
    let element = document.get_element_by_id(textarea_id)?;
    let textarea = element.dyn_ref::<web_sys::HtmlTextAreaElement>()?;
    textarea
        .selection_start()
        .ok()
        .flatten()
        .map(|at| at as usize)
}

#[cfg(not(feature = "web"))]
fn caret_utf16(_textarea_id: &str) -> Option<usize> {
    None
}

/// Put `text` at the caret; `spaced` sets a space before it when something is
/// already there, and one after.
fn insert(mut into: Signal<String>, mut caret: Signal<usize>, text: String, spaced: bool) {
    let mut current = into.read().clone();
    let wanted = (*caret.read()).min(current.len());
    let at = if current.is_char_boundary(wanted) {
        wanted
    } else {
        (0..=wanted)
            .rev()
            .find(|&i| current.is_char_boundary(i))
            .unwrap_or(0)
    };
    let piece = if spaced {
        let lead = if at > 0
            && current[..at]
                .chars()
                .last()
                .is_some_and(|before| !before.is_whitespace())
        {
            " "
        } else {
            ""
        };
        format!("{lead}{text} ")
    } else {
        text
    };
    current.insert_str(at, &piece);
    caret.set(at + piece.len());
    into.set(current);
}

/// Add `text` after what is written, a space apart.
fn append(mut into: Signal<String>, text: &str, mut caret: Signal<usize>) {
    let mut current = into.read().clone();
    if !current.is_empty() {
        current.push(' ');
    }
    current.push_str(text);
    caret.set(current.len());
    into.set(current);
}

/// Shares `target`. See the module.
#[component]
pub fn ShareModal(
    target: ShareTarget,
    /// Show the link as a QR code too, for the things met in person.
    #[props(default)]
    show_qr: bool,
    on_close: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let mut share_mode = use_signal(|| ShareMode::Main);
    let mut link = use_signal(|| Link::Web);
    let mut nostr_text = use_signal(String::new);
    let mut dm_recipient = use_signal(String::new);
    let mut is_publishing = use_signal(|| false);
    let mut dm_error = use_signal(|| Option::<String>::None);
    let mut nostr_error = use_signal(|| Option::<String>::None);
    let mut show_image_uploader = use_signal(|| false);
    let mut show_poll_modal = use_signal(|| false);
    let cursor_position = use_signal(|| 0usize);
    let textarea_id = use_signal(|| {
        format!(
            "share-textarea-{}",
            NEXT_TEXTAREA_ID.fetch_add(1, Ordering::Relaxed)
        )
    });
    let has_signer = *HAS_SIGNER.read();

    let shown_link = match (*link.read(), target.nostr_uri.as_deref()) {
        (Link::Nostr, Some(reference)) => reference.to_string(),
        _ => target.url.clone(),
    };
    let title = target.title.clone();
    let url = target.url.clone();
    let kind_label = target.kind.label();
    let kind_lower = kind_label.to_lowercase();
    let share_title = target.kind.title();
    let placeholder = target.kind.placeholder();
    // Owned, so that a handler can keep them.
    let passage = target.text.clone();
    let media_url = target.media_url.clone();
    let nostr_uri = target.nostr_uri.clone();

    let handle_image_uploaded = move |media_url: String| {
        if !*is_publishing.read() {
            insert(nostr_text, cursor_position, media_url, true);
        }
    };
    let handle_emoji_selected = move |selection: EmojiSelection| {
        if !*is_publishing.read() {
            insert(nostr_text, cursor_position, selection.insertion_text(), false);
        }
    };
    let handle_gif_selected = move |gif_url: String| {
        if !*is_publishing.read() {
            insert(nostr_text, cursor_position, gif_url, true);
        }
    };
    let handle_poll_created = move |nevent_ref: String| {
        insert(nostr_text, cursor_position, nevent_ref, true);
        show_poll_modal.set(false);
    };
    let handle_share_to_nostr = move |_| {
        if *is_publishing.read() || !*HAS_SIGNER.read() {
            return;
        }
        let text = nostr_text.read().trim().to_string();
        if text.is_empty() {
            return;
        }
        is_publishing.set(true);
        spawn(async move {
            // A client check first, as every publish path does.
            if nostr_client::get_client().is_none() {
                log::error!("Client not initialized");
                nostr_error.set(Some("Failed to initialize Nostr client".to_string()));
                is_publishing.set(false);
                return;
            }
            let builder =
                EventBuilder::new(Kind::TextNote, &text).tags(build_custom_emoji_tags(&text));
            let posted = match crate::stores::publish_queue::signing::sign_event_builder(builder)
                .await
            {
                Ok(event) => {
                    crate::stores::publish_queue::enqueue(
                        event,
                        crate::stores::publish_queue::types::QueueEventType::Other(
                            "share".to_string(),
                        ),
                        None,
                        std::collections::HashMap::new(),
                    )
                    .await;
                    Ok(())
                }
                Err(e) => Err(format!("Failed to post to Nostr: {e}")),
            };
            match posted {
                Ok(()) => {
                    nostr_error.set(None);
                    nostr_text.set(String::new());
                    share_mode.set(ShareMode::Main);
                    on_close.call(());
                }
                Err(error) => {
                    log::error!("{error}");
                    nostr_error.set(Some(error));
                }
            }
            is_publishing.set(false);
        });
    };
    let handle_send_dm = {
        let target = target.clone();
        move |_| {
            if *is_publishing.read() || !*HAS_SIGNER.read() {
                return;
            }
            let recipient = dm_recipient.read().trim().to_string();
            if recipient.is_empty() {
                return;
            }
            is_publishing.set(true);
            let target = target.clone();
            spawn(async move {
                let recipient_hex = match PublicKey::parse(&recipient) {
                    Ok(pubkey) => pubkey.to_hex(),
                    Err(_) => {
                        log::error!("Invalid recipient pubkey supplied");
                        dm_error.set(Some(
                            "Invalid recipient. Please enter a valid npub or hex public key."
                                .to_string(),
                        ));
                        is_publishing.set(false);
                        return;
                    }
                };
                let message = target.kind.dm_message(&target.url);
                match dms::send_dm(recipient_hex.clone(), message).await {
                    Ok(_) => {
                        dm_error.set(None);
                        dm_recipient.set(String::new());
                        share_mode.set(ShareMode::Main);
                        on_close.call(());
                    }
                    Err(e) => {
                        log::error!("Failed to send DM to {recipient_hex}: {e}");
                        dm_error.set(Some(format!("Failed to send message: {e}")));
                    }
                }
                is_publishing.set(false);
            });
        }
    };
    // After an event in the text area: the caret is where it left it.
    let sync_caret = move |textarea_id: String| {
        if !*is_publishing.read() {
            let mut caret = cursor_position;
            let text = nostr_text.read().clone();
            caret.set(caret_offset(&textarea_id, &text));
        }
    };

    rsx! {
        Modal {
            open,
            size: ModalSize::Md,
            class: "max-h-[80vh] overflow-y-auto".to_string(),
            on_close: Some(EventHandler::new(move |_| {
                if !*is_publishing.read() {
                    on_close.call(());
                }
            })),
            div { class: "sticky top-0 bg-card border-b border-border px-6 py-4 flex items-center justify-between z-10",
                div { class: "flex items-center gap-2",
                    if *share_mode.read() != ShareMode::Main {
                        button {
                            class: "text-muted-foreground hover:text-foreground transition p-1",
                            onclick: move |_| share_mode.set(ShareMode::Main),
                            ArrowLeftIcon { class: "w-4 h-4" }
                        }
                    }
                    ShareIcon { class: "w-5 h-5" }
                    DialogTitle { class: "text-lg font-semibold ml-2",
                        match *share_mode.read() {
                            ShareMode::Main => share_title.clone(),
                            ShareMode::Nostr => "Share to Nostr".to_string(),
                            ShareMode::Dm => "Send via DM".to_string(),
                        }
                    }
                }
                button {
                    class: if *is_publishing.read() {
                        "text-muted-foreground transition opacity-50 cursor-not-allowed"
                    } else {
                        "text-muted-foreground hover:text-foreground transition"
                    },
                    disabled: *is_publishing.read(),
                    aria_label: "Close share modal",
                    onclick: move |_| on_close.call(()),
                    "✕"
                }
            }
            div { class: "p-6 space-y-4",
                if *share_mode.read() == ShareMode::Main {
                    DialogDescription {
                        class: "sr-only",
                        "Sharing {title}, a {kind_label}"
                    }
                    if show_qr {
                        div { class: "flex flex-col items-center gap-3",
                            QrCodeSvg {
                                value: shown_link.clone(),
                                label: "A QR code with the link".to_string(),
                                class: "w-[200px] h-[200px]".to_string(),
                            }
                            if target.nostr_uri.is_some() {
                                div { class: "flex gap-1 border-b border-border",
                                    for (tab, name) in [(Link::Web, "Web URL"), (Link::Nostr, "Nostr")] {
                                        button {
                                            key: "{name}",
                                            r#type: "button",
                                            class: if *link.read() == tab {
                                                "px-3 py-2 text-sm font-medium text-primary border-b-2 border-primary -mb-px"
                                            } else {
                                                "px-3 py-2 text-sm text-muted-foreground hover:text-foreground transition -mb-px"
                                            },
                                            onclick: move |_| link.set(tab),
                                            "{name}"
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        div { class: "bg-accent rounded-lg p-4 flex items-center gap-3",
                            if let Some(image_url) = target.image_url.as_ref() {
                                img {
                                    src: "{image_url}",
                                    alt: "{title}",
                                    class: "w-12 h-12 rounded-lg object-cover shrink-0",
                                }
                            } else {
                                div { class: "w-12 h-12 bg-gradient-to-br from-purple-500 to-pink-500 rounded-lg flex items-center justify-center shrink-0",
                                    {target.kind.icon()}
                                }
                            }
                            div { class: "flex-1 min-w-0",
                                p { class: "font-medium truncate", "{title}" }
                                p { class: "text-sm text-muted-foreground",
                                    "nostr.blue {kind_label}"
                                }
                            }
                        }
                    }
                    div { class: "flex gap-2",
                        input {
                            class: "flex-1 px-3 py-2 bg-background border border-border rounded-lg text-sm text-muted-foreground truncate",
                            readonly: true,
                            value: "{shown_link}",
                            "aria-label": "The link",
                        }
                        CopyButton { value: shown_link.clone() }
                    }
                    div { class: "space-y-2",
                        p { class: "text-sm font-medium mb-3", "Choose how to share" }
                        button {
                            class: if has_signer { "w-full flex items-start gap-3 p-3 rounded-lg border border-border hover:bg-accent transition" } else { "w-full flex items-start gap-3 p-3 rounded-lg border border-border opacity-50 cursor-not-allowed" },
                            onclick: move |_| share_mode.set(ShareMode::Nostr),
                            disabled: !has_signer || *is_publishing.read(),
                            MessageCircleIcon { class: "w-5 h-5 text-purple-500 shrink-0 mt-0.5" }
                            div { class: "text-left",
                                p { class: "font-medium", "Share to Nostr" }
                                p { class: "text-xs text-muted-foreground",
                                    if has_signer { "Post about this {kind_lower}" } else { "Login required" }
                                }
                            }
                        }
                        button {
                            class: if has_signer { "w-full flex items-start gap-3 p-3 rounded-lg border border-border hover:bg-accent transition" } else { "w-full flex items-start gap-3 p-3 rounded-lg border border-border opacity-50 cursor-not-allowed" },
                            onclick: move |_| share_mode.set(ShareMode::Dm),
                            disabled: !has_signer || *is_publishing.read(),
                            SendIcon { class: "w-5 h-5 text-pink-500 shrink-0 mt-0.5" }
                            div { class: "text-left",
                                p { class: "font-medium", "Share via DM" }
                                p { class: "text-xs text-muted-foreground",
                                    if has_signer { "Send privately to someone" } else { "Login required" }
                                }
                            }
                        }
                    }
                }
                if *share_mode.read() == ShareMode::Nostr {
                    div { class: "space-y-3",
                        if *show_image_uploader.read() {
                            div { class: "mb-3",
                                MediaUploader {
                                    on_upload: handle_image_uploaded,
                                    button_label: "Upload Media",
                                }
                            }
                        }
                        label { class: "text-sm font-medium", "Compose your note" }
                        textarea {
                            id: "{textarea_id}",
                            class: if *is_publishing.read() {
                                "w-full min-h-[120px] p-3 bg-muted border border-border rounded-lg resize-none cursor-not-allowed opacity-70"
                            } else {
                                "w-full min-h-[120px] p-3 bg-background border border-border rounded-lg resize-none focus:outline-hidden focus:ring-2 focus:ring-primary"
                            },
                            placeholder: "{placeholder}",
                            value: "{nostr_text}",
                            disabled: *is_publishing.read(),
                            oninput: move |e| {
                                if *is_publishing.read() {
                                    return;
                                }
                                nostr_text.set(e.value().to_string());
                                nostr_error.set(None);
                                sync_caret(textarea_id.read().clone());
                            },
                            onclick: move |_| sync_caret(textarea_id.read().clone()),
                            onkeyup: move |_| sync_caret(textarea_id.read().clone()),
                        }
                        if let Some(error) = nostr_error.read().as_ref() {
                            div { class: "mt-2 p-2 bg-red-500/10 border border-red-500/20 rounded text-sm text-red-500",
                                "{error}"
                            }
                        }
                        div { class: "flex flex-wrap gap-2",
                            if let (Some(passage), Some(button)) = (passage, target.kind.passage_button()) {
                                button {
                                    class: "px-3 py-1.5 text-sm border border-border rounded-md hover:bg-accent transition flex items-center gap-1",
                                    disabled: *is_publishing.read(),
                                    onclick: move |_| {
                                        let quoted = format!("{passage}\n\n— {}", title.clone());
                                        let mut current = nostr_text.read().clone();
                                        if !current.is_empty() {
                                            current.push_str("\n\n");
                                        }
                                        current.push_str(&quoted);
                                        let mut caret = cursor_position;
                                        caret.set(current.len());
                                        nostr_text.set(current);
                                    },
                                    BookOpenIcon { class: "w-3 h-3" }
                                    "{button}"
                                }
                            }
                            button {
                                class: "px-3 py-1.5 text-sm border border-border rounded-md hover:bg-accent transition flex items-center gap-1",
                                disabled: *is_publishing.read(),
                                onclick: move |_| append(nostr_text, &url, cursor_position),
                                Link2Icon { class: "w-3 h-3" }
                                "Add Link"
                            }
                            if let Some(media_url) = media_url {
                                button {
                                    class: "px-3 py-1.5 text-sm border border-border rounded-md hover:bg-accent transition flex items-center gap-1",
                                    disabled: *is_publishing.read(),
                                    onclick: move |_| append(nostr_text, &media_url, cursor_position),
                                    FileVideoIcon { class: "w-3 h-3" }
                                    "Media URL"
                                }
                            }
                            if let Some(reference) = nostr_uri {
                                button {
                                    class: "px-3 py-1.5 text-sm border border-border rounded-md hover:bg-accent transition flex items-center gap-1",
                                    disabled: *is_publishing.read(),
                                    onclick: move |_| append(nostr_text, &reference, cursor_position),
                                    HashIcon { class: "w-3 h-3" }
                                    "Nostr Event"
                                }
                            }
                        }
                        div { class: "flex items-center gap-2",
                            button {
                                class: if *is_publishing.read() {
                                    "p-2 rounded-full opacity-50 cursor-not-allowed"
                                } else if *show_image_uploader.read() {
                                    "p-2 rounded-full bg-primary text-primary-foreground transition"
                                } else {
                                    "p-2 rounded-full hover:bg-accent transition"
                                },
                                title: "Add media",
                                aria_label: "Add media",
                                disabled: *is_publishing.read(),
                                onclick: move |_| {
                                    if !*is_publishing.read() {
                                        let shown = *show_image_uploader.read();
                                        show_image_uploader.set(!shown);
                                    }
                                },
                                CameraIcon { class: "w-5 h-5" }
                            }
                            if !*is_publishing.read() {
                                EmojiPicker {
                                    on_emoji_selected: handle_emoji_selected,
                                    icon_only: true,
                                }
                                GifPicker {
                                    on_gif_selected: handle_gif_selected,
                                    icon_only: true,
                                }
                            }
                            button {
                                class: if *is_publishing.read() {
                                    "p-2 rounded-full opacity-50 cursor-not-allowed"
                                } else {
                                    "p-2 rounded-full hover:bg-accent transition"
                                },
                                title: "Create poll",
                                aria_label: "Create poll",
                                disabled: *is_publishing.read(),
                                onclick: move |_| show_poll_modal.set(true),
                                BarChartIcon { class: "w-5 h-5" }
                            }
                        }
                        button {
                            class: if nostr_text.read().trim().is_empty() || *is_publishing.read() { "w-full px-4 py-2 bg-muted text-muted-foreground rounded-lg cursor-not-allowed flex items-center justify-center gap-2" } else { "w-full px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition flex items-center justify-center gap-2" },
                            onclick: handle_share_to_nostr,
                            disabled: nostr_text.read().trim().is_empty() || *is_publishing.read(),
                            MessageCircleIcon { class: "w-4 h-4" }
                            span {
                                if *is_publishing.read() {
                                    "Posting..."
                                } else {
                                    "Post to Nostr"
                                }
                            }
                        }
                    }
                }
                if *share_mode.read() == ShareMode::Dm {
                    div { class: "space-y-3",
                        div {
                            label { class: "text-sm font-medium", "Send to npub or hex pubkey" }
                            input {
                                class: "w-full mt-2 p-3 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary",
                                r#type: "text",
                                placeholder: "npub1... or hex pubkey",
                                value: "{dm_recipient}",
                                oninput: move |e| {
                                    dm_recipient.set(e.value().to_string());
                                    dm_error.set(None);
                                },
                            }
                            if let Some(error) = dm_error.read().as_ref() {
                                div { class: "mt-2 p-2 bg-red-500/10 border border-red-500/20 rounded text-sm text-red-500",
                                    "{error}"
                                }
                            }
                        }
                        button {
                            class: if dm_recipient.read().trim().is_empty() || *is_publishing.read() { "w-full px-4 py-2 bg-muted text-muted-foreground rounded-lg cursor-not-allowed flex items-center justify-center gap-2" } else { "w-full px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition flex items-center justify-center gap-2" },
                            onclick: handle_send_dm,
                            disabled: dm_recipient.read().trim().is_empty() || *is_publishing.read(),
                            SendIcon { class: "w-4 h-4" }
                            span {
                                if *is_publishing.read() {
                                    "Sending..."
                                } else {
                                    "Send Message"
                                }
                            }
                        }
                    }
                }
            }
        }
        PollCreatorModal { show: show_poll_modal, on_poll_created: handle_poll_created }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The words around a thing follow from its kind: an episode is an
    /// episode in the title, in the placeholder and in a message, and the two
    /// passages have their own.
    #[test]
    fn the_words_follow_from_the_kind() {
        let episode = ShareKind::PodcastEpisode;
        assert_eq!(episode.title(), "Share Episode");
        assert_eq!(episode.placeholder(), "Share your thoughts about this episode...");
        assert_eq!(
            episode.dm_message("https://nostr.blue/x"),
            "Check out this episode on nostr.blue: https://nostr.blue/x"
        );
        assert_eq!(episode.passage_button(), None);
        assert_eq!(ShareKind::Event("Video").title(), "Share Video");
        assert_eq!(ShareKind::BibleVerse.title(), "Share Verses");
        assert_eq!(ShareKind::BibleVerse.passage_button(), Some("Add Verse"));
        assert_eq!(
            ShareKind::QuranAyah.dm_message("u"),
            "Check out this Quran passage on nostr.blue: u"
        );
    }

    /// A text goes in at the caret, with a space either side when it is a
    /// link and nothing when it is an emoji — and never inside a character.
    #[test]
    fn text_goes_in_at_the_caret() {
        in_runtime(|| {
            let text = Signal::new("ab".to_string());
            let mut caret = Signal::new(1usize);
            insert(text, caret, "https://x.y".to_string(), true);
            assert_eq!(*text.read(), "a https://x.y b");
            assert_eq!(*caret.read(), "a https://x.y ".len());
            insert(text, caret, "🙂".to_string(), false);
            assert_eq!(*text.read(), "a https://x.y 🙂b");
            append(text, "nostr:note1", caret);
            assert_eq!(*text.read(), "a https://x.y 🙂b nostr:note1");
            // A caret that points into the middle of the emoji moves to its start.
            caret.set("a https://x.y 🙂".len() - 1);
            insert(text, caret, "!".to_string(), false);
            assert_eq!(*text.read(), "a https://x.y !🙂b nostr:note1");
        });
    }

    fn in_runtime(body: impl FnOnce()) {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let runtime = vdom.runtime();
        let _guard = dioxus::core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(ScopeId::ROOT, body);
    }
}
