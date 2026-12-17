use crate::components::client_initializing::ClientInitializing;
use crate::components::viewers::*;
use crate::routes::Route;
use crate::stores::nostr_client::fetching::fetch_event_targeted;
use crate::utils::nips::nip19::parse_event_id;
use crate::stores::nostr_client::CLIENT_INITIALIZED;
use crate::utils::route_for_kind::content_label_for_kind;
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use crate::hooks::use_stale_guard::use_stale_guard;

#[component]
pub fn AddressViewer(address: String) -> Element {
    let mut state: Signal<AddressState> = use_signal(|| AddressState::Loading);
    let retry_nonce = use_stale_guard();

    // Read tracked: a retry bumps the guard, which re-renders this component
    // and so re-runs the effect below with the new stamp.
    let retry = retry_nonce.track();
    use_effect(use_reactive(
        (
            &address,
            &*CLIENT_INITIALIZED.read(),
            &retry,
        ),
        move |(addr, client_initialized, _retry)| {
            if !client_initialized {
                return;
            }
            state.set(AddressState::Loading);
            spawn(async move {
                match resolve_address(&addr).await {
                    Ok(resolved) => state.set(resolved),
                    Err(e) => state.set(AddressState::Error(e)),
                }
            });
        },
    ));

    use_effect(move || {
        use crate::stores::ui::back_navigation::ADDRESS_WIDE_MODE;
        *ADDRESS_WIDE_MODE.write() = match &*state.read() {
            AddressState::Video { .. }
            | AddressState::LiveStream { .. }
            | AddressState::MusicTrack { .. }
            | AddressState::Playlist { .. }
            | AddressState::RadioStation { .. }
            | AddressState::CalendarEvent { .. }
            | AddressState::Badge { .. }
            | AddressState::Pack { .. }
            | AddressState::Pinboard { .. }
            | AddressState::Publication { .. }
            | AddressState::Wiki { .. }
            | AddressState::Community { .. }
            | AddressState::Photo { .. } => true,
            #[cfg(feature = "nests")]
            AddressState::Nest { .. } => true,
            #[cfg(feature = "code_hosting")]
            AddressState::CodeRepo { .. }
            | AddressState::CodeIssue { .. }
            | AddressState::CodePull { .. } => true,
            #[cfg(feature = "marketplace")]
            AddressState::ShopProduct { .. } | AddressState::ShopCollection { .. } => true,
            #[cfg(feature = "mostro")]
            AddressState::P2POrder { .. } => true,
            #[cfg(feature = "places")]
            AddressState::Place { .. } => true,
            _ => false,
        };
    });

    let client_initialized = *CLIENT_INITIALIZED.read();
    if !client_initialized {
        return rsx! { ClientInitializing {} };
    }

    let current_state = state.cloned();
    match current_state {
        AddressState::Loading => rsx! {
            div { class: "min-h-screen flex items-center justify-center p-4",
                div { class: "text-center",
                    div { class: "text-4xl mb-4 animate-spin", "🔄" }
                    h2 { class: "text-xl font-semibold mb-2", "Loading..." }
                    p { class: "text-muted-foreground text-sm font-mono break-all", "{address}" }
                }
            }
        },
        AddressState::Error(msg) => {
            let retry_nonce_sig = retry_nonce;
            let attempt = retry_nonce.current();
            rsx! {
                div { class: "min-h-screen flex items-center justify-center p-4",
                    div { class: "text-center max-w-md",
                        div { class: "text-6xl mb-4", "❌" }
                        h2 { class: "text-2xl font-bold mb-4", "Not Found" }
                        p { class: "text-muted-foreground mb-4", "{msg}" }
                        div { class: "p-3 bg-muted rounded-lg mb-2",
                            p { class: "text-xs font-mono break-all", "{address}" }
                        }
                        if attempt > 0 {
                            p { class: "text-xs text-muted-foreground mb-6", "Attempt {attempt + 1}" }
                        } else {
                            div { class: "mb-6" }
                        }
                        div { class: "flex items-center justify-center gap-3",
                            button {
                                class: "inline-flex items-center gap-2 px-6 py-3 bg-blue-500 hover:bg-blue-600 text-white rounded-lg font-medium transition",
                                onclick: move |_| {
                                    retry_nonce_sig.bump();
                                },
                                "aria-label": "Retry",
                                title: "Retry resolving from relays",
                                svg {
                                    "aria-hidden": "true",
                                    class: "w-4 h-4",
                                    xmlns: "http://www.w3.org/2000/svg",
                                    view_box: "0 0 24 24",
                                    fill: "none",
                                    stroke: "currentColor",
                                    stroke_width: "2",
                                    stroke_linecap: "round",
                                    stroke_linejoin: "round",
                                    path { d: "M21 12a9 9 0 0 0-9-9 9.75 9.75 0 0 0-6.74 2.74L3 8" }
                                    path { d: "M3 3v5h5" }
                                    path { d: "M3 12a9 9 0 0 0 9 9 9.75 9.75 0 0 0 6.74-2.74L21 16" }
                                    path { d: "M16 16h5v5" }
                                }
                                "↻ Retry"
                            }
                            Link {
                                to: Route::Home { list: String::new() },
                                class: "inline-block px-6 py-3 border border-border hover:bg-accent rounded-lg font-medium transition",
                                "← Go Home"
                            }
                        }
                    }
                }
            }
        }
        AddressState::Redirect(route) => {
            navigator().replace(*route);
            rsx! { div { class: "min-h-screen" } }
        }
        AddressState::Profile { pubkey } => {
            rsx! { ProfileViewer { pubkey } }
        }
        AddressState::Photo { photo_id } => {
            rsx! { PhotoViewer { photo_id } }
        }
        AddressState::Video { video_id } => {
            rsx! { VideoViewer { video_id } }
        }
        AddressState::VoiceMessage { voice_id } => {
            rsx! { VoiceViewer { voice_id } }
        }
        AddressState::Note { note_id, from_voice, event } => {
            rsx! { NoteViewer { note_id, from_voice, prefetched_event: event.map(|e| *e) } }
        }
        AddressState::Poll { noteid } => {
            rsx! { PollViewer { noteid } }
        }
        AddressState::Workout { note_id } => {
            rsx! { WorkoutViewer { note_id } }
        }
        AddressState::Highlight { note_id, event } => {
            rsx! { HighlightViewer { note_id, prefetched_event: event.map(|e| *e) } }
        }
        AddressState::ExerciseTemplate { naddr } => {
            rsx! { ExerciseTemplateViewer { naddr } }
        }
        AddressState::LiveStream { note_id } => {
            rsx! { LiveStreamViewer { note_id } }
        }
        #[cfg(feature = "code_hosting")]
        AddressState::CodeIssue { note_id } => {
            rsx! { CodeIssueViewer { note_id } }
        }
        #[cfg(feature = "code_hosting")]
        AddressState::CodePull { note_id } => {
            rsx! { CodePullViewer { note_id } }
        }
        #[cfg(feature = "chess")]
        AddressState::ChessPgn { note_id } => {
            rsx! { ChessPgnViewer { note_id } }
        }
        #[cfg(feature = "code_hosting")]
        AddressState::CodeDiscussion { note_id } => {
            rsx! { CodeDiscussionViewer { note_id } }
        }
        #[cfg(feature = "code_hosting")]
        AddressState::CodeSnippet { note_id } => {
            rsx! { CodeSnippetViewer { note_id } }
        }
        AddressState::Article { naddr } => {
            rsx! { ArticleViewer { naddr } }
        }
        AddressState::LongForm { naddr } => {
            rsx! { LongFormResolver { naddr } }
        }
        #[cfg(feature = "code_hosting")]
        AddressState::CodeRepo { naddr } => {
            rsx! { CodeRepoViewer { naddr } }
        }
        AddressState::Badge { naddr } => {
            rsx! { BadgeViewer { naddr } }
        }
        AddressState::EmojiPack { naddr } => {
            rsx! { EmojiPackViewer { naddr } }
        }
        AddressState::Pack { naddr } => {
            rsx! { PackViewer { naddr } }
        }
        AddressState::Pinboard { naddr } => {
            rsx! { PinboardViewer { naddr } }
        }
        AddressState::WebBookmark { naddr } => {
            rsx! { WebBookmarkViewer { naddr } }
        }
        AddressState::Publication { naddr } => {
            rsx! { PublicationViewer { naddr } }
        }
        AddressState::CalendarEvent { naddr, from } => {
            rsx! { CalendarEventViewer { naddr, from } }
        }
        #[cfg(feature = "marketplace")]
        AddressState::ShopProduct { naddr } => {
            rsx! { ShopProductViewer { naddr } }
        }
        #[cfg(feature = "marketplace")]
        AddressState::ShopCollection { naddr } => {
            rsx! { ShopCollectionViewer { naddr } }
        }
        #[cfg(feature = "nests")]
        AddressState::Nest { naddr } => {
            rsx! { NestViewer { naddr } }
        }
        AddressState::Community { naddr } => {
            rsx! { CommunityViewer { naddr } }
        }
        #[cfg(feature = "podcasts")]
        AddressState::PodcastNostr { naddr } => {
            rsx! { PodcastNostrViewer { naddr } }
        }
        #[cfg(feature = "podcasts")]
        AddressState::PodcastEpisode { naddr } => {
            rsx! { PodcastEpisodeViewer { naddr } }
        }
        AddressState::Playlist { naddr } => {
            rsx! { PlaylistViewer { naddr } }
        }
        AddressState::BookmarkSet { naddr } => {
            rsx! { BookmarkSetViewer { naddr } }
        }
        AddressState::Citation { naddr } => {
            rsx! { CitationViewer { naddr } }
        }
        #[cfg(feature = "mostro")]
        AddressState::P2POrder { naddr } => {
            rsx! { P2POrderViewer { naddr } }
        }
        AddressState::Recipe { naddr } => {
            rsx! { RecipeViewer { naddr } }
        }
        AddressState::RadioStation { naddr } => {
            rsx! { RadioViewer { naddr } }
        }
        AddressState::MusicTrack { track_id } => {
            rsx! { MusicTrackViewer { track_id } }
        }
        AddressState::Wiki { npub, identifier } => {
            rsx! { WikiViewer { npub, identifier } }
        }
        #[cfg(feature = "code_hosting")]
        AddressState::CodeUserProfile { pubkey } => {
            rsx! { CodeProfileViewer { pubkey } }
        }
        AddressState::WikiAuthor { pubkey } => {
            rsx! { WikiAuthorViewer { pubkey } }
        }
        #[cfg(feature = "places")]
        AddressState::Place { naddr } => {
            rsx! { PlaceViewer { naddr } }
        }
        AddressState::CustomNip { naddr } => {
            rsx! { crate::routes::nips::NipDetail { nip_id: naddr } }
        }
        AddressState::Attestation { naddr } => {
            rsx! { AttestationViewer { naddr } }
        }
        AddressState::FetchingEvent => rsx! {
            div { class: "min-h-screen flex items-center justify-center p-4",
                div { class: "text-center",
                    div { class: "text-4xl mb-4 animate-spin", "🔄" }
                    h2 { class: "text-xl font-semibold mb-2", "Resolving content type..." }
                    p { class: "text-muted-foreground text-sm font-mono break-all", "{address}" }
                }
            }
        },
    }
}

/// Resolves a kind 30023 naddr whose event is not yet in the local DB (cold
/// link). Fetches it — the relay pool persists received events, so the final
/// viewer's own fetch is an instant DB hit — then renders RecipeViewer or
/// ArticleViewer based on the event's t tags. Fetch failures fall through to
/// ArticleViewer so its not-found UI stays authoritative.
#[component]
fn LongFormResolver(naddr: String) -> Element {
    let mut resolved: Signal<Option<AddressState>> = use_signal(|| None);
    let generation = use_stale_guard();

    use_effect(use_reactive!(|naddr| {
        let current_gen = generation.bump();
        let naddr_str = naddr.clone();
        spawn(async move {
            let state = match crate::utils::nips::nip19::parse_naddr(&naddr_str) {
                Ok(parsed) => {
                    match crate::stores::nostr_client::fetch_event_by_coordinate_with_relays(
                        parsed.kind,
                        parsed.pubkey,
                        parsed.identifier,
                        parsed.relay_hints,
                    )
                    .await
                    {
                        Ok(Some(event)) => {
                            if crate::utils::recipe::is_recipe_event(&event) {
                                // Warm the recipe cache so RecipeViewer renders
                                // without re-fetching.
                                if let Some(recipe) =
                                    crate::stores::recipe_store::parse_recipe_event(&event)
                                {
                                    crate::stores::recipe_store::cache_recipe(recipe);
                                }
                                AddressState::Recipe { naddr: naddr_str.clone() }
                            } else {
                                AddressState::Article { naddr: naddr_str.clone() }
                            }
                        }
                        _ => AddressState::Article { naddr: naddr_str.clone() },
                    }
                }
                Err(_) => AddressState::Article { naddr: naddr_str.clone() },
            };
            if generation.current() == current_gen {
                resolved.set(Some(state));
            }
        });
    }));

    match resolved.cloned() {
        Some(AddressState::Recipe { naddr }) => rsx! { RecipeViewer { naddr } },
        Some(_) => rsx! { ArticleViewer { naddr } },
        None => rsx! {
            div { class: "min-h-screen flex items-center justify-center p-4",
                div { class: "text-center",
                    div { class: "text-4xl mb-4 animate-spin", "🔄" }
                    h2 { class: "text-xl font-semibold mb-2", "Resolving content type..." }
                    p { class: "text-muted-foreground text-sm font-mono break-all", "{naddr}" }
                }
            }
        },
    }
}

#[expect(dead_code)]
#[derive(Clone, PartialEq)]
enum AddressState {
    Loading,
    FetchingEvent,
    Error(String),
    Redirect(Box<Route>),
    Profile { pubkey: String },
    Photo { photo_id: String },
    Video { video_id: String },
    VoiceMessage { voice_id: String },
    Note { note_id: String, from_voice: Option<String>, event: Option<Box<nostr::event::Event>> },
    Poll { noteid: String },
    /// NIP-101e workout record (kind 1301).
    Workout { note_id: String },
    /// NIP-84 highlight (kind 9802).
    Highlight { note_id: String, event: Option<Box<nostr::event::Event>> },
    /// NIP-101e exercise template (kind 33401).
    ExerciseTemplate { naddr: String },
    LiveStream { note_id: String },
    #[cfg(feature = "code_hosting")]
    CodeIssue { note_id: String },
    #[cfg(feature = "code_hosting")]
    CodePull { note_id: String },
    #[cfg(feature = "code_hosting")]
    CodeDiscussion { note_id: String },
    #[cfg(feature = "code_hosting")]
    CodeSnippet { note_id: String },
    Article { naddr: String },
    /// Kind 30023 whose Recipe/Article discrimination requires fetching the
    /// event (cold visit, not in the local DB).
    LongForm { naddr: String },
    #[cfg(feature = "code_hosting")]
    CodeRepo { naddr: String },
    Badge { naddr: String },
    EmojiPack { naddr: String },
    Pack { naddr: String },
    Pinboard { naddr: String },
    /// NIP-B0 web bookmark (kind 39701), referenced via nevent or naddr.
    WebBookmark { naddr: String },
    Publication { naddr: String },
    CalendarEvent { naddr: String, from: Option<String> },
    #[cfg(feature = "chess")]
    ChessPgn { note_id: String },
    #[cfg(feature = "marketplace")]
    ShopProduct { naddr: String },
    #[cfg(feature = "marketplace")]
    ShopCollection { naddr: String },
    #[cfg(feature = "nests")]
    Nest { naddr: String },
    /// NIP-51 named list (kinds 30000–30004), referenced via naddr or
    /// nevent. Bookmark sets (30003) may be playlist-shaped.
    BookmarkSet { naddr: String },
    #[cfg(feature = "podcasts")]
    PodcastNostr { naddr: String },
    #[cfg(feature = "podcasts")]
    PodcastEpisode { naddr: String },
    Playlist { naddr: String },
    Citation { naddr: String },
    #[cfg(feature = "mostro")]
    P2POrder { naddr: String },
    Recipe { naddr: String },
    RadioStation { naddr: String },
    MusicTrack { track_id: String },
    Community { naddr: String },
    Wiki { npub: String, identifier: String },
    #[cfg(feature = "code_hosting")]
    CodeUserProfile { pubkey: String },
    WikiAuthor { pubkey: String },
    #[cfg(feature = "places")]
    Place { naddr: String },
    CustomNip { naddr: String },
    Attestation { naddr: String },
}

async fn resolve_address(address: &str) -> std::result::Result<AddressState, String> {
    if address.starts_with("nsec") || address.starts_with("ncryptsec") {
        return Err(
            "🔒 This is a private key! Never share it or paste it into websites.".to_string(),
        );
    }

    if address.starts_with("nrelay") {
        return Err("Relay URLs (nrelay) are not yet supported.".to_string());
    }

    match Nip19::from_bech32(address) {
        Ok(nip19) => dispatch_nip19(nip19, address).await,
        Err(bech32_err) => dispatch_raw_coordinate(address, bech32_err).await,
    }
}

async fn dispatch_nip19(nip19: Nip19, address: &str) -> std::result::Result<AddressState, String> {
    match nip19 {
        Nip19::Pubkey(pubkey) => {
            Ok(AddressState::Profile {
                pubkey: pubkey.to_bech32().unwrap_or_else(|_| pubkey.to_hex()),
            })
        }
        Nip19::Profile(profile) => {
            if !profile.relays.is_empty() {
                let urls: Vec<String> = profile.relays.iter().map(|r| r.to_string()).collect();
                crate::stores::relay::coverage::record_user_relays(
                    &profile.public_key.to_hex(),
                    &urls,
                );
            }
            Ok(AddressState::Profile {
                pubkey: profile.to_bech32().unwrap_or_else(|_| profile.public_key.to_hex()),
            })
        }
        Nip19::EventId(event_id) => {
            let id_str = event_id.to_bech32().unwrap_or_else(|_| event_id.to_hex());
            dispatch_event_by_kind(event_id, None, &id_str).await
        }
        Nip19::Event(nevent) => {
            if !nevent.relays.is_empty() {
                let urls: Vec<String> = nevent.relays.iter().map(|r| r.to_string()).collect();
                if let Some(author) = &nevent.author {
                    crate::stores::relay::coverage::record_user_relays(
                        &author.to_hex(),
                        &urls,
                    );
                }
            }
            let id_str = nevent.to_bech32().unwrap_or_else(|_| nevent.event_id.to_hex());
            dispatch_event_by_kind(nevent.event_id, nevent.kind, &id_str).await
        }
        Nip19::Coordinate(coord) => {
            let kind = coord.coordinate.kind.as_u16();
            let naddr = address.to_string();
            dispatch_naddr(kind, naddr, &coord).await
        }
        Nip19::Secret(_) => {
            Err("🔒 Private key detected. Keep it safe!".to_string())
        }
        Nip19::EncryptedSecret(_) => {
            Err("🔐 Encrypted private key. Import it safely via Settings.".to_string())
        }
    }
}

async fn dispatch_raw_coordinate(
    address: &str,
    bech32_err: nostr::error::Error,
) -> std::result::Result<AddressState, String> {
    match crate::utils::nips::nip19::parse_naddr(address) {
        Ok(parsed) => {
            let pubkey = PublicKey::from_hex(&parsed.pubkey)
                .map_err(|e| format!("Invalid pubkey in coordinate: {}", e))?;
            let coord = Coordinate::new(Kind::from(parsed.kind), pubkey)
                .identifier(parsed.identifier);
            // Normalize to a bech32 naddr: downstream viewers (and share
            // links built from them) expect `naddr1…`, not a raw
            // `kind:pubkey:d` coordinate — a raw fallback produces
            // unresolvable links.
            let naddr = coord
                .to_bech32()
                .unwrap_or_else(|_| address.to_string());
            let nip19_coord = Nip19Coordinate::new(coord, vec![]);
            dispatch_naddr(parsed.kind, naddr, &nip19_coord).await
        }
        Err(_) => Err(format!(
            "Failed to decode '{}': {}",
            &address[..address.len().min(20)],
            bech32_err
        )),
    }
}

async fn dispatch_naddr(kind: u16, naddr: String, coord: &Nip19Coordinate) -> std::result::Result<AddressState, String> {
    match kind {
        30009 => Ok(AddressState::Badge { naddr }),
        30023 => dispatch_long_form(naddr, coord).await,
        30040 => Ok(AddressState::Publication { naddr }),
        #[cfg(feature = "podcasts")]
        30054 => Ok(AddressState::PodcastEpisode { naddr }),
        #[cfg(feature = "podcasts")]
        30078 => Ok(AddressState::PodcastNostr { naddr }),
        // NIP-F4 podcast metadata (replaceable kind 10154, empty d-tag naddr)
        #[cfg(feature = "podcasts")]
        10154 => Ok(AddressState::PodcastNostr { naddr }),
        30311 => Ok(AddressState::LiveStream { note_id: naddr }),
        #[cfg(feature = "nests")]
        30312 => Ok(AddressState::Nest { naddr }),
        #[cfg(feature = "marketplace")]
        30402 => Ok(AddressState::ShopProduct { naddr }),
        #[cfg(feature = "marketplace")]
        30405 => Ok(AddressState::ShopCollection { naddr }),
        #[cfg(feature = "code_hosting")]
        30617 => Ok(AddressState::CodeRepo { naddr }),
        30818 => {
            let npub = coord.coordinate.public_key.to_bech32().unwrap_or_else(|_| coord.coordinate.public_key.to_hex());
            let identifier = coord.coordinate.identifier.to_string();
            Ok(AddressState::Wiki { npub, identifier })
        }
        30030 => Ok(AddressState::EmojiPack { naddr }),
        31922 | 31923 => Ok(AddressState::CalendarEvent { naddr, from: None }),
        30313 => Ok(AddressState::CalendarEvent { naddr, from: None }),
        31237 => Ok(AddressState::RadioStation { naddr }),
        // NIP-51 named lists: bookmark sets (30003) may carry music
        // playlists (`t: playlist` + a-tags to kind 36787) — the viewer
        // fetches and branches on shape.
        30000..=30004 => Ok(AddressState::BookmarkSet { naddr }),
        34139 => Ok(AddressState::Playlist { naddr }),
        34235 | 34236 => Ok(AddressState::Video { video_id: naddr }),
        36787 => Ok(AddressState::MusicTrack { track_id: naddr }),
        30067 => Ok(AddressState::Pinboard { naddr }),
        // NIP-B0 web bookmark — instant dispatch; the viewer fetches by
        // coordinate (DB-first) itself.
        39701 => Ok(AddressState::WebBookmark { naddr }),
        30817 => Ok(AddressState::CustomNip { naddr }),
        31871 | 31872 | 31873 | 31874 | 11871 | 30392..=30395 => {
            Ok(AddressState::Attestation { naddr })
        }
        #[cfg(feature = "mostro")]
        38383 => Ok(AddressState::P2POrder { naddr }),
        39089 => Ok(AddressState::Pack { naddr }),
        34550 => Ok(AddressState::Community { naddr }),
        #[cfg(feature = "places")]
        37515 => Ok(AddressState::Place { naddr }),
        33401 => Ok(AddressState::ExerciseTemplate { naddr }),
        _ => Err(format!(
            "Addressable event kind {} ({}) is not yet supported.",
            kind,
            content_label_for_kind(kind)
        )),
    }
}

fn is_recipe_identifier(identifier: &str) -> bool {
    identifier.starts_with("recipe:") || identifier.contains("nostrcooking")
}

/// Dispatch a kind 30023 naddr to Recipe or Article.
///
/// Recipes are kind 30023 events carrying a `nostrcooking`/`zapcooking` `t`
/// tag (see `is_recipe_event`); the d-tag alone cannot distinguish them from
/// plain NIP-23 articles, and an naddr carries only kind+pubkey+identifier:
/// 1. Identifiers that unambiguously denote recipes dispatch instantly.
/// 2. Otherwise consult the local DB by coordinate (instant; covers in-app
///    navigation since viewed events are already persisted).
/// 3. On a DB miss (cold link), defer to `LongFormResolver`.
async fn dispatch_long_form(
    naddr: String,
    coord: &Nip19Coordinate,
) -> std::result::Result<AddressState, String> {
    let identifier = coord.coordinate.identifier.as_str();
    if is_recipe_identifier(identifier) {
        return Ok(AddressState::Recipe { naddr });
    }
    if let Some(client) = crate::stores::nostr_client::get_client() {
        let filter = Filter::new()
            .kind(Kind::LongFormTextNote)
            .author(coord.coordinate.public_key)
            .identifier(identifier.to_string())
            .limit(1);
        if let Ok(events) = client.database().query(filter).await
            && let Some(event) = events.into_iter().next() {
                return Ok(long_form_state_for_event(&event, naddr));
            }
    }
    Ok(AddressState::LongForm { naddr })
}

/// Decide Recipe vs Article for an in-hand kind 30023 event.
fn long_form_state_for_event(event: &nostr::event::Event, naddr: String) -> AddressState {
    if crate::utils::recipe::is_recipe_event(event) {
        AddressState::Recipe { naddr }
    } else {
        AddressState::Article { naddr }
    }
}

async fn dispatch_event_by_kind(
    event_id: EventId,
    known_kind: Option<Kind>,
    id_str: &str,
) -> std::result::Result<AddressState, String> {
    // Always try the DB first (cheap primary-key lookup). This catches events
    // that were already persisted via feeds/the sidebar even when the nevent
    // carried a kind hint, so the detail view gets a prefetched event instead
    // of re-fetching cold.
    if let Some(client) = crate::stores::nostr_client::get_client()
        && let Ok(Some(event)) = client.database().event_by_id(&event_id).await {
            return dispatch_by_event_kind(event.kind.as_u16(), id_str, Some(event));
        }

    // DB miss. If we know the kind, render the appropriate viewer immediately;
    // it will fetch the event itself.
    if let Some(kind) = known_kind {
        // Kind 30023 needs the event itself: recipe discrimination reads the
        // t tags and the naddr is rebuilt from the coordinate. NoteViewer
        // would fetch by id anyway — same cost, wrong view.
        if kind.as_u16() == 30023
            && let Some(parsed) = parse_event_id(&event_id.to_hex()) {
                return match fetch_event_targeted(parsed, std::time::Duration::from_secs(12))
                    .await
                {
                    Ok(Some(event)) => dispatch_by_event_kind(30023, id_str, Some(event)),
                    Ok(None) => Err("Event not found".to_string()),
                    Err(e) => Err(e),
                };
            }
        return dispatch_by_event_kind(kind.as_u16(), id_str, None);
    }

    // Unknown kind: discover via a targeted relay fetch.
    if let Some(parsed) = parse_event_id(&event_id.to_hex()) {
        match fetch_event_targeted(parsed, std::time::Duration::from_secs(12)).await {
            Ok(Some(event)) => {
                let kind = event.kind.as_u16();
                dispatch_by_event_kind(kind, id_str, Some(event))
            }
            Ok(None) => Err("Event not found".to_string()),
            Err(e) => Err(e),
        }
    } else {
        Ok(AddressState::Note {
            note_id: id_str.to_string(),
            from_voice: None,
            event: None,
        })
    }
}

fn dispatch_by_event_kind(
    kind: u16,
    id_str: &str,
    event: Option<nostr::event::Event>,
) -> std::result::Result<AddressState, String> {
    match kind {
        1 | 6 | 1059 | 1111 => Ok(AddressState::Note {
            note_id: id_str.to_string(),
            from_voice: None,
            event: event.map(Box::new),
        }),
        20 => Ok(AddressState::Photo {
            photo_id: id_str.to_string(),
        }),
        21 | 22 | 34235 | 34236 => Ok(AddressState::Video {
            video_id: id_str.to_string(),
        }),
        1222 | 1244 => Ok(AddressState::VoiceMessage {
            voice_id: id_str.to_string(),
        }),
        1068 | crate::utils::nips::zap_poll::KIND_ZAP_POLL => Ok(AddressState::Poll {
            noteid: id_str.to_string(),
        }),
        1301 => Ok(AddressState::Workout {
            note_id: id_str.to_string(),
        }),
        9802 => Ok(AddressState::Highlight {
            note_id: id_str.to_string(),
            event: event.map(Box::new),
        }),
        #[cfg(feature = "code_hosting")]
        1621 => Ok(AddressState::CodeIssue {
            note_id: id_str.to_string(),
        }),
        #[cfg(feature = "code_hosting")]
        1622 => Ok(AddressState::CodePull {
            note_id: id_str.to_string(),
        }),
        #[cfg(feature = "chess")]
        64 => Ok(AddressState::ChessPgn {
            note_id: id_str.to_string(),
        }),
        36787 => Ok(AddressState::MusicTrack {
            track_id: id_str.to_string(),
        }),
        // NIP-23 long-form (and nostr.cooking recipes, also kind 30023).
        // Recipe vs plain article is decided by the event's t tags; the naddr
        // is rebuilt from the coordinate since nevents reference the event id,
        // not the d-tag.
        30023 => match event {
            Some(event) => {
                let identifier = event.tags.identifier().unwrap_or_default().to_string();
                let naddr = Coordinate::new(Kind::LongFormTextNote, event.pubkey)
                    .identifier(identifier)
                    .to_bech32()
                    .unwrap_or_else(|_| id_str.to_string());
                Ok(long_form_state_for_event(&event, naddr))
            }
            None => Ok(AddressState::Note {
                note_id: id_str.to_string(),
                from_voice: None,
                event: None,
            }),
        },
        // NKBIP-03 citations (regular kinds 30-33) are referenced via nevent,
        // so they arrive here rather than in `dispatch_naddr`.
        30..=33 => Ok(AddressState::Citation { naddr: id_str.to_string() }),
        // NIP-F4 podcast episode (regular kind 54) reached via nevent/note.
        #[cfg(feature = "podcasts")]
        54 => Ok(AddressState::PodcastEpisode {
            naddr: id_str.to_string(),
        }),
        31871 | 31872 | 31873 | 31874 | 11871 | 30392..=30395 => {
            let naddr = event
                .as_ref()
                .and_then(|ev| ev.coordinate())
                .and_then(|c| c.to_bech32().ok())
                .unwrap_or_else(|| id_str.to_string());
            Ok(AddressState::Attestation { naddr })
        }
        // NIP-B0 web bookmark (addressable, referenced via nevent). Rebuild
        // the naddr from the event's coordinate so the viewer fetches by
        // address (replaceable-aware) instead of freezing this event
        // version. Without an in-hand event (kind-hinted nevent, DB miss),
        // fall back to NoteViewer — it fetches by id and the content still
        // renders.
        39701 => match event {
            Some(event) => {
                let identifier = event.tags.identifier().unwrap_or_default().to_string();
                let naddr = Coordinate::new(Kind::WebBookmark, event.pubkey)
                    .identifier(identifier)
                    .to_bech32()
                    .unwrap_or_else(|_| id_str.to_string());
                Ok(AddressState::WebBookmark { naddr })
            }
            None => Ok(AddressState::Note {
                note_id: id_str.to_string(),
                from_voice: None,
                event: None,
            }),
        },
        _ => Ok(AddressState::Note {
            note_id: id_str.to_string(),
            from_voice: None,
            event: event.map(Box::new),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn long_form_event(identifier: &str, hashtags: &[&str]) -> nostr::event::Event {
        let keys = Keys::generate();
        let mut tags = vec![Tag::identifier(identifier)];
        for tag in hashtags {
            tags.push(Tag::hashtag(*tag));
        }
        EventBuilder::new(Kind::LongFormTextNote, "## Ingredients\n\n- flour\n\n## Directions\n\n1. Mix")
            .tags(tags)
            .finalize(&keys)
            .unwrap()
    }

    fn test_coord(identifier: &str) -> Nip19Coordinate {
        let keys = Keys::generate();
        Nip19Coordinate::new(
            Coordinate::new(Kind::LongFormTextNote, keys.public_key())
                .identifier(identifier.to_string()),
            vec![],
        )
    }

    #[test]
    fn dispatch_30023_with_cooking_tag_routes_to_recipe() {
        let event = long_form_event("grandmas-pie", &["nostrcooking", "nostrcooking-dessert"]);
        let state = dispatch_by_event_kind(30023, "nevent1placeholder", Some(event)).unwrap();
        assert!(matches!(state, AddressState::Recipe { .. }));
        if let AddressState::Recipe { naddr } = state {
            let parsed = crate::utils::nips::nip19::parse_naddr(&naddr).unwrap();
            assert_eq!(parsed.kind, 30023);
            assert_eq!(parsed.identifier, "grandmas-pie");
        }
    }

    #[test]
    fn dispatch_30023_with_zapcooking_tag_routes_to_recipe() {
        let event = long_form_event("soup", &["zapcooking"]);
        let state = dispatch_by_event_kind(30023, "nevent1placeholder", Some(event)).unwrap();
        assert!(matches!(state, AddressState::Recipe { .. }));
    }

    #[test]
    fn dispatch_30023_without_cooking_tag_routes_to_article() {
        let event = long_form_event("my-article", &["bitcoin"]);
        let state = dispatch_by_event_kind(30023, "nevent1placeholder", Some(event)).unwrap();
        assert!(matches!(state, AddressState::Article { .. }));
        if let AddressState::Article { naddr } = state {
            let parsed = crate::utils::nips::nip19::parse_naddr(&naddr).unwrap();
            assert_eq!(parsed.identifier, "my-article");
        }
    }

    #[tokio::test]
    async fn dispatch_naddr_recipe_identifier_fast_path() {
        let coord = test_coord("recipe:pasta");
        let state = dispatch_naddr(30023, "naddr1placeholder".to_string(), &coord)
            .await
            .unwrap();
        assert!(matches!(state, AddressState::Recipe { .. }));
    }

    #[tokio::test]
    async fn dispatch_naddr_cold_db_defers_to_long_form_resolver() {
        // get_client() reads a GlobalSignal, which requires a Dioxus runtime.
        // Enter an empty VirtualDom's runtime; NOSTR_CLIENT defaults to None
        // there, so the DB lookup misses and dispatch defers to the resolver.
        let vdom = dioxus::prelude::VirtualDom::new(|| rsx! { div {} });
        let _guard = dioxus::core::RuntimeGuard::new(vdom.runtime());
        let coord = test_coord("grandmas-pie");
        let state = dispatch_naddr(30023, "naddr1placeholder".to_string(), &coord)
            .await
            .unwrap();
        assert!(matches!(state, AddressState::LongForm { .. }));
    }

    fn webbookmark_event(identifier: &str) -> nostr::event::Event {
        let keys = Keys::generate();
        let tags = vec![Tag::identifier(identifier), Tag::custom("title", ["A title"])];
        EventBuilder::new(Kind::WebBookmark, "A description")
            .tags(tags)
            .finalize(&keys)
            .unwrap()
    }

    #[test]
    fn dispatch_39701_event_routes_to_webbookmark_viewer_with_rebuilt_naddr() {
        // A nevent reference to a kind 39701 bookmark (the nevent carries no
        // kind TLV, so dispatch happens on the fetched event) must land in
        // the WebBookmark viewer, addressed by the rebuilt coordinate naddr.
        let event = webbookmark_event("alice.blog/post");
        let state = dispatch_by_event_kind(39701, "nevent1placeholder", Some(event)).unwrap();
        match state {
            AddressState::WebBookmark { naddr } => {
                let parsed = crate::utils::nips::nip19::parse_naddr(&naddr).unwrap();
                assert_eq!(parsed.kind, 39701);
                assert_eq!(parsed.identifier, "alice.blog/post");
            }
            other => {
                let _ = other;
                panic!("expected AddressState::WebBookmark for kind 39701");
            }
        }
    }

    #[test]
    fn dispatch_39701_without_event_falls_back_to_note() {
        // Kind-hinted nevent with a DB miss: no coordinate available, so the
        // NoteViewer fetches by id (content still renders).
        let state = dispatch_by_event_kind(39701, "nevent1placeholder", None).unwrap();
        assert!(matches!(state, AddressState::Note { .. }));
    }

    #[tokio::test]
    async fn dispatch_naddr_39701_routes_to_webbookmark() {
        // naddr links to bookmarks dispatch instantly (no fetch needed at
        // dispatch time) — previously this errored with "Addressable event
        // kind 39701 (Content) is not yet supported."
        let coord = test_coord("alice.blog/post");
        let state = dispatch_naddr(39701, "naddr1placeholder".to_string(), &coord)
            .await
            .unwrap();
        assert!(matches!(state, AddressState::WebBookmark { .. }));
    }
}
