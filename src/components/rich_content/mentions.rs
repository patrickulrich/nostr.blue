use crate::components::{PhotoCard, PollCard, VoiceMessageCard};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::stores::nostr_client;
use crate::stores::nostr_music::{parse_playlist_event, parse_track_event};
use crate::utils::event::build_naddr;
use crate::stores::pin_boards_store::parse_pinboard_event;
use crate::stores::profiles;
use crate::stores::publication_store::parse_publication_index;
#[cfg(feature = "code_hosting")]
use crate::utils::nip34::{Issue, PullRequest};
use crate::utils::nip52::{
    parse_availability_template, parse_calendar, parse_calendar_event, parse_calendar_rsvp,
};
use crate::utils::nip53::{parse_meeting_room_event, parse_meeting_space};
use crate::utils::nip54::parse_wiki_article;
use crate::utils::nip58::parse_badge_definition;
use crate::utils::nip99::{parse_collection, parse_product, parse_review};
use crate::utils::nkbip03::parse_citation;
use crate::utils::podcast::parse_any_episode;
use crate::utils::radio::RadioStation;
use crate::utils::recipe::{extract_metadata as extract_recipe_metadata, is_recipe_event};
use crate::stores::ui::emoji_store::parse_emoji_set;
use dioxus::prelude::*;
use nostr::nips::nip19::Nip19;
use nostr_sdk::prelude::{Event, EventId, FromBech32, Kind, Metadata, PublicKey};


use super::RichContent;
use super::minicards::*;

#[cfg(feature = "web")]
use dioxus::web::WebEventExt;


/// How long a pubkey's relay-hint resolution — hit or miss — holds it out
/// of a new one. A miss (no NIP-65 list found) is the negative cache: the
/// resolver would otherwise fall through to a 5 s indexer fetch again on
/// every cache-version bump while the profile stays unresolved.
const RELAY_RESOLVE_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(60);

/// Per-process ledger of relay-hint resolutions, keyed by pubkey hex: which
/// pubkeys have a `resolve_user_relays` task in flight, and when each pubkey
/// was last resolved. Pure state — the clock is passed in — so the rules
/// are testable without a runtime or the network.
#[derive(Debug, Default)]
struct RelayResolveLedger {
    in_flight: std::collections::HashSet<String>,
    resolved_at: std::collections::HashMap<String, universal_time::Instant>,
}

impl RelayResolveLedger {
    /// Claim `pubkey` for one resolve. `false` while one is already in
    /// flight or the last resolution is younger than `cooldown`.
    fn begin(
        &mut self,
        pubkey: &str,
        now: universal_time::Instant,
        cooldown: std::time::Duration,
    ) -> bool {
        if self.in_flight.contains(pubkey) {
            return false;
        }
        if let Some(last) = self.resolved_at.get(pubkey)
            && now.duration_since(*last) < cooldown {
                return false;
            }
        self.in_flight.insert(pubkey.to_string());
        true
    }

    /// Settle a claim. Any outcome starts the cooldown (a hit is served from
    /// the in-memory coverage tier, so re-resolving it buys nothing).
    fn finish(&mut self, pubkey: &str, now: universal_time::Instant) {
        self.in_flight.remove(pubkey);
        self.resolved_at.insert(pubkey.to_string(), now);
    }

    /// Drop the claim without starting a cooldown — for a task cancelled
    /// mid-resolve (component unmount), which learned nothing either way.
    fn abandon(&mut self, pubkey: &str) {
        self.in_flight.remove(pubkey);
    }

    /// Forget resolutions older than `cooldown` so the map stays bounded by
    /// the pubkeys resolved in the last window rather than by the session.
    fn prune(&mut self, now: universal_time::Instant, cooldown: std::time::Duration) {
        self.resolved_at
            .retain(|_, last| now.duration_since(*last) < cooldown);
    }
}

/// The ledger. A std mutex (like the other in-flight sets): wasm is
/// single-threaded and native callers only need the set membership check.
static RELAY_RESOLVES: std::sync::LazyLock<std::sync::Mutex<RelayResolveLedger>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(RelayResolveLedger::default()));

fn relay_resolve_ledger() -> std::sync::MutexGuard<'static, RelayResolveLedger> {
    RELAY_RESOLVES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Membership token for one claimed resolve: dropping it (the task was
/// cancelled by an unmount) releases the in-flight mark, so a pubkey can
/// never be stranded as "in flight" and refused forever after.
struct RelayResolveClaim(String);

impl Drop for RelayResolveClaim {
    fn drop(&mut self) {
        relay_resolve_ledger().abandon(&self.0);
    }
}

/// Try to claim `pubkey` for a background relay-hint resolve, pruning
/// expired entries while the ledger is held.
fn claim_relay_resolve(pubkey: &str) -> Option<RelayResolveClaim> {
    let now = universal_time::Instant::now();
    let mut ledger = relay_resolve_ledger();
    ledger.prune(now, RELAY_RESOLVE_COOLDOWN);
    ledger
        .begin(pubkey, now, RELAY_RESOLVE_COOLDOWN)
        .then(|| RelayResolveClaim(pubkey.to_string()))
}

#[component]
pub fn MentionRenderer(mention: String) -> Element {
    let lower = mention.to_lowercase();
    let identifier = lower.strip_prefix("nostr:").unwrap_or(&lower);
    // Relay hints from an nprofile mention are recorded in an effect, not
    // during render (record_relay_hints writes a signal), and stay in the
    // supplementary hint tier so they merge with NIP-65 rather than shadowing it.
    let hinted_relays: Option<(String, Vec<String>)> = Nip19::from_bech32(identifier)
        .ok()
        .and_then(|nip19| match nip19 {
            Nip19::Profile(profile) if !profile.relays.is_empty() => Some((
                profile.public_key.to_hex(),
                profile.relays.iter().map(|r| r.to_string()).collect(),
            )),
            _ => None,
        });
    use_effect(move || {
        if let Some((pubkey, urls)) = hinted_relays.clone() {
            crate::stores::relay::coverage::record_relay_hints(&pubkey, &urls);
        }
    });
    let pubkey_result: Option<nostr::key::PublicKey> =
        Nip19::from_bech32(identifier)
            .ok()
            .and_then(|nip19| match nip19 {
                Nip19::Pubkey(pk) => Some(pk),
                Nip19::Profile(profile) => Some(profile.public_key),
                _ => None,
            });
    let cached_metadata = pubkey_result
        .as_ref()
        .and_then(|pk| profiles::get_profile(&pk.to_hex()));
    let mut metadata = use_signal(move || cached_metadata);
    // O(1) per-pubkey reactive lookup: re-runs ONLY when this specific pubkey's
    // profile arrives in `PROFILE_REGISTRY`, never on unrelated profile inserts.
    use_effect(move || {
        if metadata.read().is_some() {
            return;
        }
        if let Some(pubkey) = &pubkey_result {
            let pubkey_hex = pubkey.to_hex();
            if let Some(m) = profiles::get_profile_tracked(&pubkey_hex) {
                metadata.set(Some(m));
                return;
            }
            profiles::queue_profile_request(pubkey_hex.clone());
            let Some(claim) = claim_relay_resolve(&pubkey_hex) else {
                return;
            };
            let pk_hex_bg = pubkey_hex;
            spawn(async move {
                let _claim = claim;
                let _ = crate::stores::relay::coverage::resolve_user_relays(
                    &pk_hex_bg,
                    crate::stores::relay::coverage::RelayPurpose::Write,
                )
                .await;
                relay_resolve_ledger().finish(&pk_hex_bg, universal_time::Instant::now());
            });
        }
    });
    if let Some(pubkey) = pubkey_result {
        let pubkey_str = pubkey.to_hex();
        let display = if let Some(meta) = metadata.read().as_ref() {
            if let Some(display_name) = &meta.display_name {
                format!("@{}", display_name)
            } else if let Some(name) = &meta.name {
                format!("@{}", name)
            } else if pubkey_str.len() > 16 {
                format!(
                    "@{}...{}",
                    &pubkey_str[..8],
                    &pubkey_str[pubkey_str.len() - 4..],
                )
            } else {
                format!("@{}", pubkey_str)
            }
        } else if pubkey_str.len() > 16 {
            format!(
                "@{}...{}",
                &pubkey_str[..8],
                &pubkey_str[pubkey_str.len() - 4..],
            )
        } else {
            format!("@{}", pubkey_str)
        };
        rsx! {
            Link {
                to: Route::AddressViewer {
                    address: crate::utils::nips::nip19_urls::profile_route_id(&pubkey.to_hex()),
                },
                class: "text-foreground hover:text-foreground/70 font-medium hover:underline",
                onclick: move |e: MouseEvent| e.stop_propagation(),
                "{display}"
            }
        }
    } else {
        rsx! {
            span { class: "text-muted-foreground font-medium", "{mention}" }
        }
    }
}

/// Try to extract event ID from a nevent string even when SDK parsing fails
/// This handles cases where the nevent has invalid relay URLs (e.g., empty strings)
/// by using lower-level bech32 decoding and manually parsing the TLV data
fn try_extract_event_id_from_nevent(identifier: &str) -> Option<EventId> {
    use bech32::Hrp;
    if !identifier.starts_with("nevent1") {
        return None;
    }
    let (hrp, data) = bech32::decode(identifier).ok()?;
    if hrp != Hrp::parse("nevent").ok()? {
        return None;
    }
    let mut pos = 0;
    while pos + 2 <= data.len() {
        let tlv_type = data[pos];
        let tlv_len = data[pos + 1] as usize;
        if pos + 2 + tlv_len > data.len() {
            break;
        }
        if tlv_type == 0 && tlv_len == 32 {
            let event_id_bytes: [u8; 32] = data[pos + 2..pos + 2 + 32].try_into().ok()?;
            return EventId::from_byte_array(event_id_bytes).into();
        }
        pos += 2 + tlv_len;
    }
    None
}

/// Resolve a bech32 event reference (`nevent1` / `note1`) to
/// `(event id, author TLV, kind TLV)`.
///
/// The author TLV drives the fetch ladder's outbox phase (author write
/// relays) and the profile-queue prefetch — dropping it (the pre-facade
/// behavior) left quote embeds unresolvable whenever the referenced author
/// posts to relays outside the reader's pool. Falls back to manual TLV
/// decoding when the SDK rejects the bech32 string (e.g. malformed relay
/// hints); that path cannot recover the author/kind TLVs.
pub(super) fn parse_event_reference(
    identifier: &str,
) -> Option<(EventId, Option<nostr::key::PublicKey>, Option<Kind>)> {
    match Nip19::from_bech32(identifier) {
        Ok(Nip19::Event(nevent)) => Some((nevent.event_id, nevent.author, nevent.kind)),
        Ok(Nip19::EventId(id)) => Some((id, None, None)),
        _ => try_extract_event_id_from_nevent(identifier).map(|id| (id, None, None)),
    }
}

/// Rebuild a canonical naddr for an addressable event, for when the
/// reference arrived as an event id / nevent.
fn naddr_for_link(event: &Event) -> String {
    let pk = event.pubkey.to_hex();
    let d = event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("d"))
        .and_then(|t| t.as_slice().get(1).cloned())
        .unwrap_or_default();
    build_naddr(event.kind.as_u16(), &pk, &d)
        .unwrap_or_else(|| event.id.to_hex())
}

/// Maximum nested inline quote depth before collapsing to a link card.
pub const MAX_QUOTE_DEPTH: u8 = 2;

#[component]
pub fn EventMentionRenderer(
    mention: String,
    #[props(default = 0)] quote_depth: u8,
    #[props(default)] ancestor_event_ids: Vec<String>,
) -> Element {
    let lower = mention.to_lowercase();
    let identifier = lower.strip_prefix("nostr:").unwrap_or(&lower);
    let nip19_result = Nip19::from_bech32(identifier).ok();
    if matches!(&nip19_result, Some(Nip19::Coordinate(_))) {
        return rsx! {
            NaddrMentionRenderer { mention: mention.clone() }
        };
    }
    let (event_id_result, author_hint, kind_hint) = match parse_event_reference(identifier) {
        Some((id, author, kind)) => (Some(id), author, kind),
        None => (None, None, None),
    };
    let is_depth_capped_or_cycle = event_id_result.is_some_and(|id| {
        quote_depth >= MAX_QUOTE_DEPTH || ancestor_event_ids.iter().any(|a| a == &id.to_hex())
    });
    if is_depth_capped_or_cycle
        && let Some(event_id) = event_id_result {
            return rsx! {
                CollapsedEventMentionLink {
                    event_id,
                    author_hint,
                    kind_hint,
                }
            };
        }
    rsx! {
        EventMentionLoader {
            mention,
            identifier: identifier.to_string(),
            event_id_result,
            author_hint,
            kind_hint,
            quote_depth,
            ancestor_event_ids,
        }
    }
}

#[component]
fn CollapsedEventMentionLink(
    event_id: EventId,
    author_hint: Option<PublicKey>,
    kind_hint: Option<Kind>,
) -> Element {
    let event_hex = event_id.to_hex();
    let short = if event_hex.len() > 16 {
        format!(
            "{}...{}",
            &event_hex[..8],
            &event_hex[event_hex.len() - 4..]
        )
    } else {
        event_hex.clone()
    };
    let author_hex = author_hint.map(|pk| pk.to_hex());
    rsx! {
        Link {
            to: Route::AddressViewer {
                address: crate::utils::nips::nip19_urls::note_route_id_with_kind(
                    &event_hex,
                    author_hex.as_deref(),
                    kind_hint,
                ),
            },
            class: "my-2 flex items-center justify-between gap-2 rounded-lg border border-border bg-muted/40 px-3 py-2 text-xs text-muted-foreground hover:bg-accent/40 transition",
            onclick: move |e: MouseEvent| e.stop_propagation(),
            span { class: "truncate", "Quoted note ({short})" }
            span { class: "shrink-0 font-medium text-foreground", "View →" }
        }
    }
}

#[component]
fn EventMentionLoader(
    mention: String,
    identifier: String,
    event_id_result: Option<EventId>,
    author_hint: Option<PublicKey>,
    kind_hint: Option<Kind>,
    quote_depth: u8,
    ancestor_event_ids: Vec<String>,
) -> Element {
    let mut embedded_event = use_signal(|| None::<Event>);
    let mut author_metadata = use_signal(|| None::<Metadata>);
    let mut loading = use_signal(|| event_id_result.is_some());
    let mut loaded_identifier = use_signal(|| identifier.clone());
    let mut acquired_ref = use_signal(|| None::<EventId>);
    let stale = crate::hooks::use_stale_guard();

    // O(1) reactive lookup in `event_cache::NOTES` populated by the single
    // batched `EVENT_REF_FINDER` coalescer (local DB -> batched `ids` REQ).
    let cached_entity = event_id_result.and_then(|id| crate::stores::event_cache::get_note(&id));

    use_drop(move || {
        if let Some(prev_id) = acquired_ref.try_write().ok().and_then(|mut w| w.take()) {
            crate::stores::subscription_coordinator::release_event_ref(&prev_id);
        }
    });

    // Coalesced quote resolution:
    // Register `event_id` (plus any `nevent1` author/relay TLV hints) with
    // `EVENT_REF_FINDER` so a whole page of quoted notes collapses into ONE
    // local DB query + ONE batched `ids` REQ into `event_cache::NOTES`.
    let id_prop = identifier.clone();
    use_effect(use_reactive!(|id_prop, event_id_result| {
        if *loaded_identifier.peek() != id_prop {
            loaded_identifier.set(id_prop.clone());
            embedded_event.set(None);
            author_metadata.set(None);
            loading.set(event_id_result.is_some());
        }
        let relay_hints: Vec<String> = nostr::nips::nip19::Nip19Event::from_bech32(&id_prop)
            .ok()
            .map(|ne| ne.relays.into_iter().map(|r| r.to_string()).collect())
            .unwrap_or_default();
        let prev_acq = *acquired_ref.peek();
        if prev_acq != event_id_result {
            if let Some(prev_id) = prev_acq {
                crate::stores::subscription_coordinator::release_event_ref(&prev_id);
            }
            if let Some(eid) = event_id_result {
                crate::stores::subscription_coordinator::acquire_event_ref_with_hints(
                    eid,
                    author_hint,
                    relay_hints.clone(),
                );
            }
            acquired_ref.set(event_id_result);
        }
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let user_relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        if has_signer && !user_relays_applied {
            return;
        }
        let Some(eid) = event_id_result else {
            return;
        };
        if crate::stores::event_cache::peek_note(&eid).is_some()
            || embedded_event.peek().is_some()
        {
            loading.set(false);
            return;
        }
        loading.set(true);
        let req = stale.bump();
        spawn(async move {
            // Stop showing the skeleton if the coalesced batch did not locate
            // the referenced event on any reachable relay within 3 seconds.
            crate::platform::timer::sleep_ms(3000).await;
            if !stale.is_stale(req) {
                loading.set(false);
            }
        });
    }));
    let resolved_event: Option<Event> = cached_entity
        .as_ref()
        .map(|entity| (*entity.event).clone())
        .or_else(|| embedded_event.read().clone());
    // O(1) per-pubkey reactive author lookup for embedded event mentions.
    let resolved_author_hex = resolved_event
        .as_ref()
        .map(|ev| ev.pubkey.to_hex())
        .or_else(|| author_hint.map(|pk| pk.to_hex()));
    use_effect(use_reactive!(|resolved_author_hex| {
        if author_metadata.read().is_some() {
            return;
        }
        let Some(pk_hex) = resolved_author_hex else {
            return;
        };
        if let Some(meta) = profiles::get_profile_tracked(&pk_hex) {
            author_metadata.set(Some(meta));
            return;
        }
        profiles::queue_profile_request(pk_hex);
    }));
    if let Some(event_id) = event_id_result {
        let event_clone = resolved_event;
        let metadata_clone = author_metadata.read().clone();
        if let Some(event) = event_clone {
            if let Some(el) = nostrblue_shared_ui::try_render_event_embed(
                nostrblue_shared_ui::EventEmbedProps {
                    event: event.clone(),
                    note_id: event_id.to_hex(),
                    depth: quote_depth,
                },
            ) {
                return el;
            }
            let event_kind = event.kind.as_u16();
            match event_kind {
                20 => {
                    rsx! {
                        PhotoCard { event }
                    }
                }
                21 | 22 => {
                    rsx! {
                        crate::routes::video_live_split::VideoCardLazy { event: Box::new(event) }
                    }
                }
                1222 | 1244 => {
                    rsx! {
                        VoiceMessageCard { event }
                    }
                }
                1068 => {
                    rsx! {
                        div { onclick: move |e: MouseEvent| e.stop_propagation(),
                            PollCard { event }
                        }
                    }
                }
                #[cfg(feature = "code_hosting")]
                1337 => {
                    rsx! {
                        crate::routes::code_split::CodeSnippetEmbedLazy { event: Box::new(event) }
                    }
                }
                #[cfg(feature = "code_hosting")]
                1621 => {
                    if let Some(issue) = Issue::from_event(&event) {
                        rsx! {
                            {render_issue_minicard(&issue)}
                        }
                    } else {
                        rsx! {
                            EmbeddedNoteCard {
                                event: event.clone(),
                                metadata: metadata_clone.clone(),
                                quote_depth,
                                ancestor_event_ids: ancestor_event_ids.clone(),
                            }
                        }
                    }
                }
                #[cfg(feature = "code_hosting")]
                1622 => {
                    if let Some(pr) = PullRequest::from_event(&event) {
                        rsx! {
                            {render_pr_minicard(&pr)}
                        }
                    } else {
                        rsx! {
                            EmbeddedNoteCard {
                                event: event.clone(),
                                metadata: metadata_clone.clone(),
                                quote_depth,
                                ancestor_event_ids: ancestor_event_ids.clone(),
                            }
                        }
                    }
                }
                6 => {
                    rsx! {
                        {render_repost_minicard(&event)}
                    }
                }
                1111 => {
                    rsx! {
                        {render_comment_minicard(&event, metadata_clone.as_ref())}
                    }
                }
                15128 | 35128 | 5128 | 15129 | 35129 | 5129 => {
                    if let Some(manifest) = nostrblue_protocol::nsite::parse_manifest_event(&event) {
                        rsx! {
                            div { onclick: move |e: MouseEvent| e.stop_propagation(),
                                crate::components::NsiteCard {
                                    manifest,
                                    compact: true,
                                }
                            }
                        }
                    } else {
                        rsx! {
                            EmbeddedNoteCard {
                                event: event.clone(),
                                metadata: metadata_clone.clone(),
                                quote_depth,
                                ancestor_event_ids: ancestor_event_ids.clone(),
                            }
                        }
                    }
                }
                30..=33 => {
                    if let Ok(citation) = parse_citation(&event) {
                        rsx! {
                            {render_citation_minicard(&citation)}
                        }
                    } else {
                        rsx! {
                            EmbeddedNoteCard {
                                event: event.clone(),
                                metadata: metadata_clone.clone(),
                                quote_depth,
                                ancestor_event_ids: ancestor_event_ids.clone(),
                            }
                        }
                    }
                }
                40 => {
                    // NIP-28 channel creation
                    rsx! {
                        {render_channel_minicard(&event, &event.id.to_hex())}
                    }
                }
                64 => {
                    rsx! {
                        {render_chess_pgn_minicard(&event)}
                    }
                }
                31237 => {
                    if let Ok(station) = RadioStation::from_event(&event) {
                        let naddr_link = crate::utils::audio::radio::station_share_naddr(
                            &station,
                            &station.coordinate,
                        );
                        rsx! {
                            {render_radio_station_minicard(&station, &naddr_link)}
                        }
                    } else {
                        rsx! {
                            EmbeddedNoteCard {
                                event: event.clone(),
                                metadata: metadata_clone.clone(),
                                quote_depth,
                                ancestor_event_ids: ancestor_event_ids.clone(),
                            }
                        }
                    }
                }
                // Music playlists (34139) and tracks (36787) referenced by
                // event id / nevent render the same minicards the naddr path
                // uses — the addressable coordinate is rebuilt from the
                // fetched event so links stay canonical.
                34139 => {
                    if let Ok(playlist) = parse_playlist_event(&event) {
                        let naddr_link = playlist
                            .naddr
                            .clone()
                            .unwrap_or_else(|| naddr_for_link(&event));
                        rsx! {
                            {render_playlist_minicard(&playlist, &naddr_link)}
                        }
                    } else {
                        rsx! {
                            EmbeddedNoteCard {
                                event: event.clone(),
                                metadata: metadata_clone.clone(),
                                quote_depth,
                                ancestor_event_ids: ancestor_event_ids.clone(),
                            }
                        }
                    }
                }
                36787 => {
                    if let Ok(track) = parse_track_event(&event) {
                        let naddr_link = naddr_for_link(&event);
                        rsx! {
                            {render_track_minicard(&track, &naddr_link)}
                        }
                    } else {
                        rsx! {
                            EmbeddedNoteCard {
                                event: event.clone(),
                                metadata: metadata_clone.clone(),
                                quote_depth,
                                ancestor_event_ids: ancestor_event_ids.clone(),
                            }
                        }
                    }
                }
                // NIP-51 named lists via nevent.
                30000..=30004 => {
                    if let Ok(playlist) = parse_playlist_event(&event) {
                        let naddr_link = playlist
                            .naddr
                            .clone()
                            .unwrap_or_else(|| naddr_for_link(&event));
                        rsx! {
                            {render_playlist_minicard(&playlist, &naddr_link)}
                        }
                    } else {
                        let naddr_link = naddr_for_link(&event);
                        rsx! {
                            {render_bookmark_set_minicard(&event, &naddr_link)}
                        }
                    }
                }
                // NIP-B0 web bookmark — render the bookmark minicard (domain
                // + title + description) instead of the generic note embed.
                39701 => {
                    rsx! {
                        {render_webbookmark_minicard(&event)}
                    }
                }
                31922 | 31923 => {
                    if parse_calendar_event(&event).is_ok() {
                        rsx! {
                            crate::routes::events_places_split::CalendarEventEmbedCardLazy {
                                event: Box::new(event),
                                compact: false,
                                show_rsvp_row: true,
                                show_save: true,
                            }
                        }
                    } else {
                        rsx! {
                            EmbeddedNoteCard {
                                event: event.clone(),
                                metadata: metadata_clone.clone(),
                                quote_depth,
                                ancestor_event_ids: ancestor_event_ids.clone(),
                            }
                        }
                    }
                }
                31924 => {
                    if parse_calendar(&event).is_ok() {
                        rsx! {
                            crate::routes::events_places_split::CalendarCollectionCardLazy {
                                event: Box::new(event),
                            }
                        }
                    } else {
                        rsx! {
                            EmbeddedNoteCard {
                                event: event.clone(),
                                metadata: metadata_clone.clone(),
                                quote_depth,
                                ancestor_event_ids: ancestor_event_ids.clone(),
                            }
                        }
                    }
                }
                31925 => {
                    if parse_calendar_rsvp(&event).is_ok() {
                        rsx! {
                            crate::routes::events_places_split::CalendarRsvpCardLazy {
                                event: Box::new(event),
                            }
                        }
                    } else {
                        rsx! {
                            EmbeddedNoteCard {
                                event: event.clone(),
                                metadata: metadata_clone.clone(),
                                quote_depth,
                                ancestor_event_ids: ancestor_event_ids.clone(),
                            }
                        }
                    }
                }
                31926 => {
                    if parse_availability_template(&event).is_ok() {
                        rsx! {
                            crate::routes::events_places_split::AvailabilityEmbedCardLazy {
                                event: Box::new(event),
                            }
                        }
                    } else {
                        rsx! {
                            EmbeddedNoteCard {
                                event: event.clone(),
                                metadata: metadata_clone.clone(),
                                quote_depth,
                                ancestor_event_ids: ancestor_event_ids.clone(),
                            }
                        }
                    }
                }
                30312 => {
                    if parse_meeting_space(&event).is_ok() {
                        rsx! {
                            crate::routes::events_places_split::MeetingSpaceEmbedCardLazy {
                                event: Box::new(event),
                            }
                        }
                    } else {
                        rsx! {
                            EmbeddedNoteCard {
                                event: event.clone(),
                                metadata: metadata_clone.clone(),
                                quote_depth,
                                ancestor_event_ids: ancestor_event_ids.clone(),
                            }
                        }
                    }
                }
                30313 => {
                    if parse_meeting_room_event(&event).is_ok() {
                        rsx! {
                            crate::routes::events_places_split::MeetingRoomEmbedCardLazy {
                                event: Box::new(event),
                            }
                        }
                    } else {
                        rsx! {
                            EmbeddedNoteCard {
                                event: event.clone(),
                                metadata: metadata_clone.clone(),
                                quote_depth,
                                ancestor_event_ids: ancestor_event_ids.clone(),
                            }
                        }
                    }
                }
                34550 => {
                    if event.tags.identifier().is_some() {
                        rsx! {
                            crate::routes::social_spaces_split::CommunityEmbedEventLazy {
                                event: Box::new(event),
                            }
                        }
                    } else {
                        rsx! {
                            EmbeddedNoteCard {
                                event: event.clone(),
                                metadata: metadata_clone.clone(),
                                quote_depth,
                                ancestor_event_ids: ancestor_event_ids.clone(),
                            }
                        }
                    }
                }
                31871 | 31872 | 31873 | 31874 | 11871 | 30392..=30395 => {
                    rsx! {
                        crate::components::attestations::AttestationInlineCard {
                            event: event.clone(),
                        }
                    }
                }
                9802 => {
                    if let Some(hl) = crate::utils::nip84::parse_highlight(&event) {
                        let color = hl.color.unwrap_or_default();
                        let border_cls = if hl.color.is_some() || hl.scripture_ref.is_some() {
                            color.border_class()
                        } else {
                            "border-primary"
                        };
                        let viewer_addr = crate::utils::nips::nip19_urls::note_route_id_with_kind(
                            &event.id.to_hex(),
                            Some(&event.pubkey.to_hex()),
                            Some(event.kind),
                        );
                        let author_label = metadata_clone
                            .as_ref()
                            .and_then(crate::stores::profiles::display_name_or_name)
                            .unwrap_or_else(|| crate::utils::truncate_pubkey(&hl.pubkey));
                        let quote_preview = if hl.content.chars().count() > 280 {
                            let cut: String = hl.content.chars().take(280).collect();
                            format!("{}…", cut.trim_end())
                        } else {
                            hl.content.clone()
                        };
                        rsx! {
                            div {
                                class: "my-2 rounded-xl border border-border bg-card hover:border-primary/40 transition p-3.5 cursor-pointer",
                                "data-embedded-note": "true",
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    navigator().push(Route::AddressViewer {
                                        address: viewer_addr.clone(),
                                    });
                                },
                                div { class: "flex items-center justify-between gap-2 mb-2 text-xs text-muted-foreground",
                                    span { class: "font-medium text-foreground truncate",
                                        "✨ Highlight by {author_label}"
                                    }
                                    if let Some(ref ctx) = hl.context {
                                        span { class: "truncate shrink-0 max-w-[55%] text-primary font-medium",
                                            "{ctx}"
                                        }
                                    }
                                }
                                div { class: "border-l-4 {border_cls} pl-3 py-0.5",
                                    p { class: "font-serif text-sm sm:text-base leading-relaxed text-foreground",
                                        "“{quote_preview}”"
                                    }
                                }
                                if let Some(ref comment) = hl.comment {
                                    if !comment.trim().is_empty() {
                                        p { class: "mt-2 text-xs text-muted-foreground line-clamp-3",
                                            "{comment}"
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        rsx! {
                            EmbeddedNoteCard {
                                event: event.clone(),
                                metadata: metadata_clone.clone(),
                                quote_depth,
                                ancestor_event_ids: ancestor_event_ids.clone(),
                            }
                        }
                    }
                }
                _ => {
                    rsx! {
                        EmbeddedNoteCard {
                            event: event.clone(),
                            metadata: metadata_clone.clone(),
                            quote_depth,
                            ancestor_event_ids: ancestor_event_ids.clone(),
                        }
                    }
                }
            }
        } else if *loading.read() {
            // Skeleton parity with NaddrMentionRenderer: the old code showed
            // the bare `note:…` link for the whole (multi-second) fetch.
            rsx! {
                div { class: "my-2 bg-card border border-border rounded-lg p-4 animate-pulse",
                    div { class: "h-4 bg-muted rounded w-3/4 mb-2" }
                    div { class: "h-3 bg-muted rounded w-1/2" }
                }
            }
        } else {
            let event_str = event_id.to_hex();
            let short = if event_str.len() > 16 {
                format!(
                    "note:{}...{}",
                    &event_str[..8],
                    &event_str[event_str.len() - 4..],
                )
            } else {
                format!("note:{}", event_str)
            };
            // Route the fallback link with the author TLV too, so the viewer
            // page can outbox-resolve instead of broadcast-only.
            let author_hex: Option<String> = author_hint.map(|pk| pk.to_hex());
            rsx! {
                Link {
                    to: Route::AddressViewer {
                        address: crate::utils::nips::nip19_urls::note_route_id_with_kind(
                            &event_id.to_hex(),
                            author_hex.as_deref(),
                            kind_hint,
                        ),
                    },
                    class: "text-foreground hover:text-foreground/70 font-medium hover:underline",
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    "{short}"
                }
            }
        }
    } else {
        rsx! {
            span { class: "text-muted-foreground font-medium", "{mention}" }
        }
    }
}

#[component]
pub(super) fn EmbeddedNoteCard(
    event: Event,
    metadata: Option<Metadata>,
    quote_depth: u8,
    ancestor_event_ids: Vec<String>,
) -> Element {
    let event_id = event.id.to_hex();
    let mut next_ancestors = ancestor_event_ids;
    next_ancestors.push(event_id.clone());
    let next_depth = quote_depth.saturating_add(1);
    let content = event.content.clone();
    let tags: Vec<nostr::event::Tag> = event.tags.iter().cloned().collect();
    let pubkey = event.pubkey;
    let pubkey_str = pubkey.to_hex();
    let hashtags: Vec<String> = event
        .tags
        .iter()
        .filter(|tag| tag.kind() == "t")
        .filter_map(|tag| tag.content().map(str::to_string))
        .collect();
    let content_filter = crate::hooks::use_content_filter(
        event_id.clone(),
        pubkey_str.clone(),
        content.clone(),
        hashtags,
        None,
        None,
        None,
    );
    if content_filter.hidden() {
        let label = content_filter
            .hidden_reason()
            .map(|r| r.label())
            .unwrap_or("Hidden quoted note");
        let cf = content_filter.clone();
        return rsx! {
            div {
                class: "my-2 flex items-center justify-between gap-2 rounded-lg border border-border bg-muted/40 px-3 py-2 text-xs text-muted-foreground",
                "data-embedded-note": "true",
                onclick: move |e: MouseEvent| e.stop_propagation(),
                span { "{label}" }
                button {
                    r#type: "button",
                    class: "shrink-0 font-medium text-foreground hover:underline",
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        cf.show_anyway();
                    },
                    "Show anyway"
                }
            }
        };
    }
    let event_id_nav = event_id.clone();
    let event_id_click = event_id.clone();
    let pubkey_str_click = pubkey_str.clone();
    let kind_nav = event.kind;
    let kind_click = event.kind;
    let display_name = if let Some(ref meta) = metadata {
        meta.display_name
            .clone()
            .or_else(|| meta.name.clone())
            .unwrap_or_else(|| {
                format!(
                    "{}...{}",
                    &pubkey_str[..8],
                    &pubkey_str[pubkey_str.len() - 4..]
                )
            })
    } else {
        format!(
            "{}...{}",
            &pubkey_str[..8],
            &pubkey_str[pubkey_str.len() - 4..]
        )
    };
    let content_warning = crate::utils::nip36::get_content_warning(&event.tags);
    let inner_content = rsx! {
        RichContent {
            content,
            tags,
            collapsible: true,
            interactive_media: true,
            author_pubkey: Some(pubkey_str.clone()),
            quote_depth: next_depth,
            ancestor_event_ids: next_ancestors,
        }
    };
    rsx! {
        div {
            class: "block my-2 bg-card border border-border rounded-lg p-4 hover:bg-accent/10 transition cursor-pointer",
            "data-embedded-note": "true",
            "data-card-root": "true",
            role: "link",
            tabindex: "0",
            onkeydown: move |evt: KeyboardEvent| {
                let activate = matches!(evt.key(), Key::Enter);
                if !activate { return; }
                evt.stop_propagation();
                #[cfg(feature = "web")]
                {
                    if crate::platform::dom::target_matches(
                        evt.data.as_web_event().as_ref(),
                        crate::platform::dom::CONTROL_IN_CARD_SELECTOR,
                    ) {
                        return;
                    }
                }
                evt.prevent_default();
                navigator().push(Route::AddressViewer {
                    address: crate::utils::nips::nip19_urls::note_route_id_with_kind(&event_id_nav, Some(&pubkey_str), Some(kind_nav)),
                });
            },
            onclick: move |_evt: MouseEvent| {
                _evt.stop_propagation();
                #[cfg(feature = "web")]
                {
                    if crate::platform::dom::target_matches(
                        _evt.data.as_web_event().as_ref(),
                        crate::platform::dom::CONTROL_IN_CARD_SELECTOR,
                    ) {
                        return;
                    }
                }
                navigator().push(Route::AddressViewer {
                    address: crate::utils::nips::nip19_urls::note_route_id_with_kind(&event_id_click, Some(&pubkey_str_click), Some(kind_click)),
                });
            },
            div { class: "flex items-center gap-2 mb-2",
                crate::components::UserAvatar {
                    picture: metadata.as_ref().and_then(|m| m.picture.clone()),
                    name: display_name.clone(),
                    class: "w-8 h-8 rounded-full".to_string(),
                    disc_class: "bg-accent text-foreground text-xs font-bold".to_string(),
                    alt: "Avatar".to_string(),
                    author_pubkey: Some(pubkey_str.clone()),
                }
                span { class: "font-semibold text-sm", "{display_name}" }
            }
            if let Some(reason) = content_warning {
                crate::components::SensitiveContent {
                    reason,
                    {inner_content}
                }
            } else {
                {inner_content}
            }
        }
    }
}

#[component]
pub fn NaddrMentionRenderer(mention: String) -> Element {
    let lower = mention.to_lowercase();
    let identifier = lower.strip_prefix("nostr:").unwrap_or(&lower);
    let parsed_coord = nostr::nips::nip19::Nip19Coordinate::from_bech32(identifier).ok();
    let coord_key = parsed_coord.as_ref().map(|coord| {
        crate::stores::event_cache::CoordinateKey::new(
            coord.kind.as_u16(),
            coord.public_key,
            coord.identifier.clone(),
        )
    });
    let coord_data = parsed_coord.as_ref().map(|coord| {
        let relay_hints: Vec<String> = coord.relays.iter().map(|r| r.to_string()).collect();
        (
            coord.public_key.to_hex(),
            coord.identifier.clone(),
            coord.kind.as_u16(),
            relay_hints,
        )
    });
    let mut article_event = use_signal(|| None::<Event>);
    let mut author_metadata = use_signal(|| None::<Metadata>);
    let mut loading = use_signal(|| coord_key.is_some());
    let mut acquired_coord: Signal<Option<crate::stores::event_cache::CoordinateKey>> =
        use_signal(|| None);
    let guard = use_stale_guard();

    // O(1) reactive lookup in `event_cache::ADDRESSABLES` populated by the
    // shared `COORD_REF_FINDER` coalescer.
    let cached_entity = coord_key
        .as_ref()
        .and_then(crate::stores::event_cache::get_addressable);

    use_drop(move || {
        if let Some(prev) = acquired_coord
            .try_write()
            .ok()
            .and_then(|mut w| w.take())
        {
            crate::stores::subscription_coordinator::release_coord_ref(&prev);
        }
    });

    let identifier_owned = identifier.to_string();
    use_effect(use_reactive(&identifier_owned, move |ident_str: String| {
        let stamp = guard.bump();
        let parsed = nostr::nips::nip19::Nip19Coordinate::from_bech32(&ident_str).ok();
        let next_key = parsed.as_ref().map(|coord| {
            crate::stores::event_cache::CoordinateKey::new(
                coord.kind.as_u16(),
                coord.public_key,
                coord.identifier.clone(),
            )
        });
        let relay_hints: Vec<String> = parsed
            .as_ref()
            .map(|c| c.relays.iter().map(|r| r.to_string()).collect())
            .unwrap_or_default();
        article_event.set(None);
        author_metadata.set(None);
        let prev = acquired_coord.peek().clone();
        if prev != next_key {
            if let Some(old) = prev {
                crate::stores::subscription_coordinator::release_coord_ref(&old);
            }
            if let Some(ref key) = next_key {
                crate::stores::subscription_coordinator::acquire_coord_ref(
                    key.clone(),
                    relay_hints,
                );
            }
            acquired_coord.set(next_key.clone());
        }
        let Some(key) = next_key else {
            loading.set(false);
            return;
        };
        if crate::stores::event_cache::peek_addressable(&key).is_some() {
            loading.set(false);
            return;
        }
        loading.set(true);
        let is_attestation = matches!(
            key.kind,
            31871 | 31872 | 31873 | 31874 | 11871 | 30392..=30395
        );
        let is_nsite_or_game = matches!(
            key.kind,
            15128 | 35128 | 15129 | 35129 | 31990
        );
        spawn(async move {
            if is_attestation {
                crate::platform::timer::sleep_ms(600).await;
                if guard.is_stale(stamp) {
                    return;
                }
                if crate::stores::event_cache::peek_addressable(&key).is_none()
                    && let Ok(Some(ev)) =
                        crate::stores::social::attestation_store::fetch_attestation_event_by_naddr(
                            &ident_str,
                        )
                        .await
                {
                    crate::stores::event_cache::ingest_event(&ev);
                    if !guard.is_stale(stamp) {
                        article_event.set(Some(ev));
                    }
                }
            } else if is_nsite_or_game {
                crate::platform::timer::sleep_ms(500).await;
                if guard.is_stale(stamp) {
                    return;
                }
                if crate::stores::event_cache::peek_addressable(&key).is_none() {
                    let mut filter = nostr_sdk::prelude::Filter::new()
                        .kind(nostr_sdk::prelude::Kind::Custom(key.kind))
                        .author(key.pubkey)
                        .limit(1);
                    if !key.identifier.is_empty() {
                        filter = filter.identifier(key.identifier.clone());
                    }
                    if let Ok(evs) =
                        nostr_client::fetch(filter, nostr_client::FetchProfile::Fast).await
                        && let Some(ev) = evs.into_iter().max_by_key(|e| e.created_at)
                    {
                        crate::stores::event_cache::ingest_event(&ev);
                        if !guard.is_stale(stamp) {
                            article_event.set(Some(ev));
                        }
                    }
                }
            } else {
                crate::platform::timer::sleep_ms(3000).await;
            }
            if !guard.is_stale(stamp) {
                loading.set(false);
            }
        });
    }));

    let resolved_event: Option<Event> = cached_entity
        .as_ref()
        .map(|entity| (*entity.event).clone())
        .or_else(|| article_event.read().clone());
    let resolved_author_hex = resolved_event
        .as_ref()
        .map(|ev| {
            if ev.kind.as_u16() == 30311
                && let Some(parsed) = nostrblue_protocol::nips::nip53::parse_live_stream(ev)
            {
                parsed.primary_author_pubkey().to_string()
            } else {
                ev.pubkey.to_hex()
            }
        })
        .or_else(|| coord_data.as_ref().map(|(pk, _, _, _)| pk.clone()));
    use_effect(use_reactive!(|resolved_author_hex| {
        let Some(pk_hex) = resolved_author_hex else {
            return;
        };
        if let Some(meta) = profiles::get_profile_tracked(&pk_hex) {
            if *author_metadata.peek() != Some(meta.clone()) {
                author_metadata.set(Some(meta));
            }
            return;
        }
        profiles::queue_profile_request(pk_hex);
    }));
    if let Some(ref coord_ref) = coord_data {
        let (_pubkey, _ident, kind, _relays) = coord_ref;
        let kind = *kind;
        let naddr_for_link = identifier.to_string();
        let event_clone = resolved_event;
        let metadata_clone = author_metadata.read().clone();
        if let Some(event) = event_clone {
            if let Some(el) = nostrblue_shared_ui::try_render_naddr_embed(
                nostrblue_shared_ui::NaddrEmbedProps {
                    event: event.clone(),
                    naddr: naddr_for_link.clone(),
                    depth: 0,
                },
            ) {
                return el;
            }
            const LIVE_EVENT: u16 = 30311;
            const ARTICLE: u16 = 30023;
            #[cfg(feature = "code_hosting")]
            const GIT_REPO: u16 = 30617;
            #[cfg(feature = "mostro")]
            const P2P_ORDER: u16 = 38383;
            const DATE_CALENDAR: u16 = 31922;
            const TIME_CALENDAR: u16 = 31923;
            const CALENDAR_COLLECTION: u16 = 31924;
            const CALENDAR_RSVP: u16 = 31925;
            const AVAILABILITY_TEMPLATE: u16 = 31926;
            const MEETING_SPACE: u16 = 30312;
            const MEETING_ROOM: u16 = 30313;
            const PODCAST_EPISODE: u16 = 30054;
            const PODCAST_EPISODE_F4: u16 = 54;
            const WIKI_ARTICLE: u16 = 30818;
            const CUSTOM_NIP: u16 = 30817;
            const PUBLICATION_INDEX: u16 = 30040;
            const PUBLICATION_SECTION: u16 = 30041;
            const DIRECTORY: u16 = 30045;
            const PINBOARD: u16 = 30067;
            const BADGE_DEFINITION: u16 = 30009;
            const PRODUCT: u16 = 30402;
            const COLLECTION: u16 = 30405;
            #[cfg(feature = "marketplace")]
            const EVENT_MARKET: u16 = 30409;
            #[cfg(feature = "marketplace")]
            const NIP15_STALL: u16 = 30017;
            #[cfg(feature = "marketplace")]
            const NIP15_PRODUCT: u16 = 30018;
            #[cfg(feature = "marketplace")]
            const NIP15_MARKETPLACE: u16 = 30019;
            #[cfg(feature = "marketplace")]
            const NIP15_AUCTION: u16 = 30020;
            const REVIEW: u16 = 31555;
            const MUSIC_TRACK: u16 = 36787;
            const PLAYLIST: u16 = 34139;
            const EMOJI_PACK: u16 = 30030;
            const RADIO_STATION: u16 = 31237;
            const COMMUNITY_DEFINITION: u16 = 34550;
            const WEB_BOOKMARK: u16 = 39701;
            const NSITE_ROOT: u16 = 15128;
            const NSITE_NAMED: u16 = 35128;
            const NAPPLET_ROOT: u16 = 15129;
            const NAPPLET_NAMED: u16 = 35129;
            const GAME_LISTING: u16 = 31990;
            // NIP-51 named lists (people/pins/relays/bookmark sets/curations).
            const NAMED_LIST_KIND_START: u16 = 30000;
            const NAMED_LIST_KIND_END: u16 = 30004;
            match kind {
                LIVE_EVENT => {
                    rsx! {
                        div { onclick: move |e: MouseEvent| e.stop_propagation(),
                            crate::routes::video_live_split::LiveStreamCardLazy {
                                event: Box::new(event),
                            }
                        }
                    }
                }
                ARTICLE => {
                    if is_recipe_event(&event) {
                        let recipe_meta = extract_recipe_metadata(&event);
                        let naddr_clone = naddr_for_link.clone();
                        rsx! {
                            {render_recipe_minicard(&recipe_meta, &naddr_clone, &event)}
                        }
                    } else {
                        rsx! {
                            {render_embedded_article(&event, metadata_clone.as_ref(), &naddr_for_link)}
                        }
                    }
                }
                DATE_CALENDAR | TIME_CALENDAR => {
                    if parse_calendar_event(&event).is_ok() {
                        rsx! {
                            crate::routes::events_places_split::CalendarEventEmbedCardLazy {
                                event: Box::new(event),
                                compact: false,
                                show_rsvp_row: true,
                                show_save: true,
                            }
                        }
                    } else {
                        rsx! {
                            {render_embedded_article(&event, metadata_clone.as_ref(), &naddr_for_link)}
                        }
                    }
                }
                CALENDAR_COLLECTION => {
                    if parse_calendar(&event).is_ok() {
                        rsx! {
                            crate::routes::events_places_split::CalendarCollectionCardLazy {
                                event: Box::new(event),
                            }
                        }
                    } else {
                        rsx! {
                            {render_embedded_article(&event, metadata_clone.as_ref(), &naddr_for_link)}
                        }
                    }
                }
                CALENDAR_RSVP => {
                    if parse_calendar_rsvp(&event).is_ok() {
                        rsx! {
                            crate::routes::events_places_split::CalendarRsvpCardLazy {
                                event: Box::new(event),
                            }
                        }
                    } else {
                        rsx! {
                            {render_embedded_article(&event, metadata_clone.as_ref(), &naddr_for_link)}
                        }
                    }
                }
                AVAILABILITY_TEMPLATE => {
                    if parse_availability_template(&event).is_ok() {
                        rsx! {
                            crate::routes::events_places_split::AvailabilityEmbedCardLazy {
                                event: Box::new(event),
                            }
                        }
                    } else {
                        rsx! {
                            {render_embedded_article(&event, metadata_clone.as_ref(), &naddr_for_link)}
                        }
                    }
                }
                MEETING_SPACE => {
                    if parse_meeting_space(&event).is_ok() {
                        rsx! {
                            crate::routes::events_places_split::MeetingSpaceEmbedCardLazy {
                                event: Box::new(event),
                            }
                        }
                    } else {
                        rsx! {
                            {render_embedded_article(&event, metadata_clone.as_ref(), &naddr_for_link)}
                        }
                    }
                }
                COMMUNITY_DEFINITION => {
                    if event.tags.identifier().is_some() {
                        rsx! {
                            crate::routes::social_spaces_split::CommunityEmbedEventLazy {
                                event: Box::new(event),
                            }
                        }
                    } else {
                        rsx! {
                            {render_embedded_article(&event, metadata_clone.as_ref(), &naddr_for_link)}
                        }
                    }
                }
                NSITE_ROOT | NSITE_NAMED | NAPPLET_ROOT | NAPPLET_NAMED => {
                    if let Some(manifest) = nostrblue_protocol::nsite::parse_manifest_event(&event) {
                        rsx! {
                            div { onclick: move |e: MouseEvent| e.stop_propagation(),
                                crate::components::NsiteCard {
                                    manifest,
                                    compact: true,
                                }
                            }
                        }
                    } else {
                        rsx! {
                            {render_embedded_article(&event, metadata_clone.as_ref(), &naddr_for_link)}
                        }
                    }
                }
                GAME_LISTING => {
                    if let Some(game) = nostrblue_protocol::games::parse_game_listing(&event) {
                        let detail_naddr = game.naddr.clone();
                        let nsite_addr = game.nsite_address.clone();
                        rsx! {
                            div {
                                onclick: move |e: MouseEvent| e.stop_propagation(),
                                class: "my-2 rounded-2xl border border-border bg-card p-3.5 flex items-center justify-between gap-3",
                                div { class: "flex items-center gap-3 min-w-0",
                                    span { class: "w-10 h-10 rounded-xl bg-violet-500/12 text-violet-600 dark:text-violet-400 flex items-center justify-center shrink-0",
                                        crate::components::icons::GamepadIcon { class: "w-5 h-5".to_string() }
                                    }
                                    div { class: "min-w-0",
                                        Link {
                                            to: Route::GameDetail { naddr: detail_naddr.clone() },
                                            class: "text-sm font-bold text-foreground hover:text-primary truncate block",
                                            "{game.name}"
                                        }
                                        if let Some(ref about) = game.about {
                                            p { class: "text-xs text-muted-foreground line-clamp-1", "{about}" }
                                        }
                                    }
                                }
                                div { class: "flex items-center gap-1.5 shrink-0",
                                    if let Some(addr) = nsite_addr {
                                        Link {
                                            to: Route::SiteBrowser { address: addr },
                                            class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition",
                                            crate::components::icons::PlayIcon { class: "w-3.5 h-3.5".to_string() }
                                            "Play in App"
                                        }
                                    } else {
                                        Link {
                                            to: Route::GameDetail { naddr: detail_naddr },
                                            class: "px-3 py-1.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition",
                                            "View Game"
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        rsx! {
                            {render_embedded_article(&event, metadata_clone.as_ref(), &naddr_for_link)}
                        }
                    }
                }
                MEETING_ROOM => {
                    if parse_meeting_room_event(&event).is_ok() {
                        rsx! {
                            crate::routes::events_places_split::MeetingRoomEmbedCardLazy {
                                event: Box::new(event),
                            }
                        }
                    } else {
                        rsx! {
                            {render_embedded_article(&event, metadata_clone.as_ref(), &naddr_for_link)}
                        }
                    }
                }
                #[cfg(feature = "code_hosting")]
                GIT_REPO => {
                    if event.tags.identifier().is_some() {
                        rsx! {
                            div { onclick: move |e: MouseEvent| e.stop_propagation(),
                                crate::routes::code_split::CodeRepoCardCompactLazy {
                                    event: Box::new(event),
                                }
                            }
                        }
                    } else {
                        rsx! {
                            {render_embedded_article(&event, metadata_clone.as_ref(), &naddr_for_link)}
                        }
                    }
                }
                PODCAST_EPISODE | PODCAST_EPISODE_F4 => {
                    if let Ok(episode) = parse_any_episode(&event) {
                        let episode_title = episode.title.clone();
                        // F4 episodes (kind 54) are event-id-addressed → the
                        // episode detail page. Legacy (kind 30054) is a show
                        // coordinate → the show page. Routing both to the show
                        // page made F4 episodes fail to parse there.
                        #[cfg(feature = "podcasts")]
                        let dest = if kind == PODCAST_EPISODE_F4 {
                            Route::PodcastNostrEpisodeDetail {
                                naddr: naddr_for_link.clone(),
                                t: None,
                            }
                        } else {
                            Route::PodcastNostrDetail {
                                naddr: naddr_for_link.clone(),
                            }
                        };
                        #[cfg(not(feature = "podcasts"))]
                        let dest = Route::AddressViewer {
                            address: naddr_for_link.clone(),
                        };
                        rsx! {
                            Link {
                                to: dest,
                                class: "bg-card border border-border rounded-lg p-4 flex items-center gap-2 hover:bg-accent/50 transition",
                                onclick: move |e: MouseEvent| e.stop_propagation(),
                                svg {
                                    "aria-hidden": "true",
                                    class: "w-8 h-8 text-muted-foreground shrink-0",
                                    xmlns: "http://www.w3.org/2000/svg",
                                    fill: "none",
                                    view_box: "0 0 24 24",
                                    stroke: "currentColor",
                                    stroke_width: "2",
                                    path {
                                        stroke_linecap: "round",
                                        stroke_linejoin: "round",
                                        d: "M19 11a7 7 0 01-7 7m0 0a7 7 0 01-7-7m7 7v4m0 0H8m4 0h4m-4-8a3 3 0 01-3-3V5a3 3 0 116 0v6a3 3 0 01-3 3z",
                                    }
                                }
                                div { class: "flex-1 min-w-0",
                                    p { class: "font-medium truncate", "{episode_title}" }
                                    p { class: "text-xs text-muted-foreground", "Podcast Episode" }
                                }
                            }
                        }
                    } else {
                        rsx! {
                            {render_embedded_article(&event, metadata_clone.as_ref(), &naddr_for_link)}
                        }
                    }
                }
                #[cfg(feature = "mostro")]
                P2P_ORDER => {
                    rsx! {
                        crate::routes::mostro_split::P2POrderEmbedLazy { event: event.clone() }
                    }
                }
                WIKI_ARTICLE => {
                    if let Ok(wiki) = parse_wiki_article(&event) {
                        let naddr_clone = naddr_for_link.clone();
                        rsx! {
                            {render_wiki_minicard(&wiki, &naddr_clone, &event)}
                        }
                    } else {
                        rsx! {
                            {render_embedded_article(&event, metadata_clone.as_ref(), &naddr_for_link)}
                        }
                    }
                }
                PRODUCT => {
                    if let Ok(product) = parse_product(&event) {
                        let naddr_clone = naddr_for_link.clone();
                        rsx! {
                            {render_product_minicard(&product, &naddr_clone, &event)}
                        }
                    } else {
                        rsx! {
                            {render_embedded_article(&event, metadata_clone.as_ref(), &naddr_for_link)}
                        }
                    }
                }
                BADGE_DEFINITION => {
                    if let Ok(badge) = parse_badge_definition(&event) {
                        let naddr_clone = naddr_for_link.clone();
                        rsx! {
                            {render_badge_minicard(&badge, &naddr_clone)}
                        }
                    } else {
                        rsx! {
                            {render_embedded_article(&event, metadata_clone.as_ref(), &naddr_for_link)}
                        }
                    }
                }
                MUSIC_TRACK => {
                    if let Ok(track) = parse_track_event(&event) {
                        let naddr_clone = naddr_for_link.clone();
                        rsx! {
                            {render_track_minicard(&track, &naddr_clone)}
                        }
                    } else {
                        rsx! {
                            {render_embedded_article(&event, metadata_clone.as_ref(), &naddr_for_link)}
                        }
                    }
                }
                PLAYLIST => {
                    if let Ok(playlist) = parse_playlist_event(&event) {
                        let naddr_clone = naddr_for_link.clone();
                        rsx! {
                            {render_playlist_minicard(&playlist, &naddr_clone)}
                        }
                    } else {
                        rsx! {
                            {render_embedded_article(&event, metadata_clone.as_ref(), &naddr_for_link)}
                        }
                    }
                }
                // NIP-51 named lists (30000–30004): playlist-shaped bookmark
                // sets (kind 30003 with `t: playlist` + a-tags to 36787)
                // render as playlist minicards; other lists get a generic
                // list card instead of the misleading article embed.
                NAMED_LIST_KIND_START..=NAMED_LIST_KIND_END => {
                    if let Ok(playlist) = parse_playlist_event(&event) {
                        let naddr_clone = naddr_for_link.clone();
                        rsx! {
                            {render_playlist_minicard(&playlist, &naddr_clone)}
                        }
                    } else {
                        rsx! {
                            {render_bookmark_set_minicard(&event, &naddr_for_link)}
                        }
                    }
                }
                PUBLICATION_INDEX => {
                    if let Some(pub_index) = parse_publication_index(&event) {
                        let naddr_clone = naddr_for_link.clone();
                        rsx! {
                            {render_publication_minicard(&pub_index, &naddr_clone)}
                        }
                    } else {
                        rsx! {
                            {render_embedded_article(&event, metadata_clone.as_ref(), &naddr_for_link)}
                        }
                    }
                }
                PUBLICATION_SECTION => {
                    let title = event
                        .tags
                        .iter()
                        .find(|t| t.kind() == "title")
                        .and_then(|t| t.content().map(str::to_string))
                        .or_else(|| event.tags.identifier().as_deref().map(str::to_string))
                        .unwrap_or_else(|| "Publication Section".to_string());
                    let naddr_clone = naddr_for_link.clone();
                    rsx! {
                        Link {
                            to: Route::AddressViewer { address: naddr_clone },
                            class: "my-2 bg-card border border-border rounded-xl p-3.5 flex items-center gap-3 hover:bg-accent/50 transition",
                            onclick: move |e: MouseEvent| e.stop_propagation(),
                            div { class: "w-10 h-10 rounded-lg bg-primary/12 text-primary flex items-center justify-center shrink-0",
                                crate::components::icons::BookOpenIcon { class: "w-5 h-5" }
                            }
                            div { class: "flex-1 min-w-0",
                                p { class: "text-[11px] font-semibold uppercase tracking-wide text-primary", "Publication Section · 30041" }
                                p { class: "font-semibold text-sm text-foreground truncate", "{title}" }
                            }
                        }
                    }
                }
                DIRECTORY => {
                    let dir = crate::utils::nkbip04::parse_directory(&event).ok();
                    let title = dir
                        .as_ref()
                        .map(|d| d.display_name().to_string())
                        .unwrap_or_else(|| "Directory".to_string());
                    let count = dir.as_ref().map(|d| d.entries.len()).unwrap_or(0);
                    let naddr_clone = naddr_for_link.clone();
                    rsx! {
                        Link {
                            to: Route::AddressViewer { address: naddr_clone },
                            class: "my-2 bg-card border border-border rounded-xl p-3.5 flex items-center gap-3 hover:bg-accent/50 transition",
                            onclick: move |e: MouseEvent| e.stop_propagation(),
                            div { class: "w-10 h-10 rounded-lg bg-primary/12 text-primary flex items-center justify-center shrink-0",
                                crate::components::icons::FolderIcon { class: "w-5 h-5" }
                            }
                            div { class: "flex-1 min-w-0",
                                p { class: "text-[11px] font-semibold uppercase tracking-wide text-primary", "Directory · NKBIP-04" }
                                p { class: "font-semibold text-sm text-foreground truncate", "{title}" }
                                p { class: "text-xs text-muted-foreground", "{count} items" }
                            }
                        }
                    }
                }
                CUSTOM_NIP => {
                    let title = event
                        .tags
                        .iter()
                        .find(|t| t.kind() == "title")
                        .and_then(|t| t.content().map(str::to_string))
                        .or_else(|| event.tags.identifier().as_deref().map(str::to_string))
                        .unwrap_or_else(|| "Protocol Specification".to_string());
                    let kinds: Vec<String> = event
                        .tags
                        .iter()
                        .filter(|t| t.kind() == "k")
                        .filter_map(|t| t.content().map(str::to_string))
                        .take(3)
                        .collect();
                    let naddr_clone = naddr_for_link.clone();
                    rsx! {
                        Link {
                            to: Route::AddressViewer { address: naddr_clone },
                            class: "my-2 bg-card border border-border rounded-xl p-3.5 flex items-center gap-3 hover:bg-accent/50 transition",
                            onclick: move |e: MouseEvent| e.stop_propagation(),
                            div { class: "w-10 h-10 rounded-lg bg-primary/12 text-primary flex items-center justify-center shrink-0",
                                crate::components::icons::FileTextIcon { class: "w-5 h-5" }
                            }
                            div { class: "flex-1 min-w-0",
                                p { class: "text-[11px] font-semibold uppercase tracking-wide text-primary", "Protocol Spec · Kind 30817" }
                                p { class: "font-semibold text-sm text-foreground truncate", "{title}" }
                                if !kinds.is_empty() {
                                    p { class: "text-xs font-mono text-muted-foreground truncate", "Kinds: {kinds.join(\", \")}" }
                                }
                            }
                        }
                    }
                }
                PINBOARD => {
                    if let Some(board) = parse_pinboard_event(&event, None) {
                        let naddr_clone = naddr_for_link.clone();
                        rsx! {
                            {render_pinboard_minicard(&board, &naddr_clone)}
                        }
                    } else {
                        rsx! {
                            {render_embedded_article(&event, metadata_clone.as_ref(), &naddr_for_link)}
                        }
                    }
                }
                EMOJI_PACK => {
                    if let Some(pack) = parse_emoji_set(&event) {
                        let naddr_clone = naddr_for_link.clone();
                        rsx! {
                            {render_emoji_pack_minicard(&pack, &naddr_clone)}
                        }
                    } else {
                        rsx! {
                            {render_embedded_article(&event, metadata_clone.as_ref(), &naddr_for_link)}
                        }
                    }
                }
                COLLECTION => {
                    if let Ok(collection) = parse_collection(&event) {
                        let naddr_clone = naddr_for_link.clone();
                        rsx! {
                            {render_collection_minicard(&collection, &naddr_clone)}
                        }
                    } else {
                        rsx! {
                            {render_embedded_article(&event, metadata_clone.as_ref(), &naddr_for_link)}
                        }
                    }
                }
                #[cfg(feature = "marketplace")]
                EVENT_MARKET => {
                    if let Ok(market) = nostrblue_protocol::nip99_commerce::parse_event_market_roster(&event) {
                        let naddr_clone = naddr_for_link.clone();
                        let title = if market.title.trim().is_empty() {
                            format!("Event Market ({})", market.d_tag)
                        } else {
                            market.title.clone()
                        };
                        let location = market.location.clone();
                        let banner = market
                            .banner
                            .clone()
                            .filter(|u| crate::utils::validation::is_valid_http_url(u));
                        let vendor_count = market.merchant_pubkeys.len();
                        rsx! {
                            Link {
                                to: Route::ShopEventDetail { naddr: naddr_clone },
                                class: "my-2 bg-card border border-border rounded-xl p-3 flex items-center gap-3 hover:bg-accent/50 transition",
                                onclick: move |e: MouseEvent| e.stop_propagation(),
                                if let Some(ref img) = banner {
                                    img {
                                        src: "{img}",
                                        alt: "{title}",
                                        class: "w-12 h-12 rounded-lg object-cover shrink-0 bg-muted",
                                        loading: "lazy",
                                    }
                                } else {
                                    div { class: "w-10 h-10 rounded-lg bg-primary/12 text-primary flex items-center justify-center shrink-0",
                                        crate::components::icons::CalendarDaysIcon { class: "w-5 h-5" }
                                    }
                                }
                                div { class: "flex-1 min-w-0",
                                    div { class: "flex items-center gap-2",
                                        p { class: "text-[11px] font-semibold uppercase tracking-wide text-primary", "Event Market" }
                                        if vendor_count > 0 {
                                            span { class: "text-[10px] text-muted-foreground", "{vendor_count} vendors" }
                                        }
                                    }
                                    p { class: "font-semibold text-sm text-foreground truncate", "{title}" }
                                    if let Some(ref loc) = location {
                                        p { class: "text-xs text-muted-foreground truncate", "{loc}" }
                                    }
                                }
                            }
                        }
                    } else {
                        rsx! {
                            {render_embedded_article(&event, metadata_clone.as_ref(), &naddr_for_link)}
                        }
                    }
                }
                #[cfg(feature = "marketplace")]
                NIP15_STALL => {
                    if nostrblue_protocol::nip15::parse_stall(&event).is_ok() {
                        rsx! {
                            div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
                                crate::routes::shop_split::Nip15StallCardLazy {
                                    event: Box::new(event),
                                }
                            }
                        }
                    } else {
                        rsx! {
                            {render_embedded_article(&event, metadata_clone.as_ref(), &naddr_for_link)}
                        }
                    }
                }
                #[cfg(feature = "marketplace")]
                NIP15_PRODUCT => {
                    if nostrblue_protocol::nip15::parse_product(&event).is_ok() {
                        rsx! {
                            div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
                                crate::routes::shop_split::Nip15ProductCardLazy {
                                    event: Box::new(event),
                                }
                            }
                        }
                    } else {
                        rsx! {
                            {render_embedded_article(&event, metadata_clone.as_ref(), &naddr_for_link)}
                        }
                    }
                }
                #[cfg(feature = "marketplace")]
                NIP15_MARKETPLACE => {
                    if nostrblue_protocol::nip15::parse_marketplace(&event).is_ok() {
                        rsx! {
                            div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
                                crate::routes::shop_split::Nip15MarketplaceCardLazy {
                                    event: Box::new(event),
                                }
                            }
                        }
                    } else {
                        rsx! {
                            {render_embedded_article(&event, metadata_clone.as_ref(), &naddr_for_link)}
                        }
                    }
                }
                #[cfg(feature = "marketplace")]
                NIP15_AUCTION => {
                    if nostrblue_protocol::nip15::parse_auction(&event).is_ok() {
                        rsx! {
                            div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
                                crate::routes::shop_split::Nip15AuctionCardLazy {
                                    event: Box::new(event),
                                }
                            }
                        }
                    } else {
                        rsx! {
                            {render_embedded_article(&event, metadata_clone.as_ref(), &naddr_for_link)}
                        }
                    }
                }
                REVIEW => {
                    if let Ok(review) = parse_review(&event) {
                        let naddr_clone = naddr_for_link.clone();
                        rsx! {
                            {render_review_minicard(&review, &naddr_clone)}
                        }
                    } else {
                        rsx! {
                            {render_embedded_article(&event, metadata_clone.as_ref(), &naddr_for_link)}
                        }
                    }
                }
                RADIO_STATION => {
                    if let Ok(station) = RadioStation::from_event(&event) {
                        let naddr_clone = naddr_for_link.clone();
                        rsx! {
                            {render_radio_station_minicard(&station, &naddr_clone)}
                        }
                    } else {
                        rsx! {
                            {render_embedded_article(&event, metadata_clone.as_ref(), &naddr_for_link)}
                        }
                    }
                }
                // NIP-B0 web bookmark — bookmark minicard instead of the
                // generic article embed.
                WEB_BOOKMARK => {
                    rsx! {
                        {render_webbookmark_minicard(&event)}
                    }
                }
                31871 | 31872 | 31873 | 31874 | 11871 | 30392..=30395 => {
                    rsx! {
                        crate::components::attestations::AttestationInlineCard {
                            event: event.clone(),
                            naddr: Some(naddr_for_link.clone()),
                        }
                    }
                }
                _ => {
                    rsx! {
                        {render_embedded_article(&event, metadata_clone.as_ref(), &naddr_for_link)}
                    }
                }
            }
        } else if *loading.read() {
            rsx! {
                div { class: "my-2 bg-card border border-border rounded-lg p-4 animate-pulse",
                    div { class: "h-4 bg-muted rounded w-3/4 mb-2" }
                    div { class: "h-3 bg-muted rounded w-1/2" }
                }
            }
        } else {
            let fallback_class =
                "text-foreground hover:text-foreground/70 font-medium hover:underline";
            let (pubkey_hex, ident, ..) = coord_ref;
            let route = if let Ok(pk) = nostr::key::PublicKey::from_hex(pubkey_hex) {
                crate::utils::route_for_kind::route_for_naddr(
                    kind,
                    naddr_for_link.clone(),
                    pk,
                    ident.clone(),
                )
            } else {
                None
            };
            if let Some(route) = route {
                let label = crate::utils::route_for_kind::content_label_for_kind(kind);
                rsx! {
                    Link {
                        to: route,
                        class: fallback_class,
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        "{label}"
                    }
                }
            } else {
                rsx! {
                    span { class: "text-muted-foreground font-medium", "📄 {mention}" }
                }
            }
        }
    } else {
        rsx! {
            span { class: "text-muted-foreground font-medium", "{mention}" }
        }
    }
}

 fn route_by_event_id_and_kind(hex: &str, kind: Kind, author_hex: Option<&str>) -> Route {
    if kind.as_u16() == 40 {
        return Route::ChatDetail {
            channel_id: hex.to_string(),
        };
    }
    Route::AddressViewer {
        address: crate::utils::nips::nip19_urls::note_route_id_with_kind(hex, author_hex, Some(kind)),
    }
 }

#[component]
pub fn TextLinkNaddr(mention: String) -> Element {
    let lower = mention.to_lowercase();
    let identifier = lower.strip_prefix("nostr:").unwrap_or(&lower);
    let coord_data =
        nostr::nips::nip19::Nip19Coordinate::from_bech32(identifier).ok().map(|coord| {
            (
                coord.kind.as_u16(),
                coord.public_key.to_owned(),
                coord.identifier.clone(),
            )
        });
    if let Some((kind, pubkey, ident)) = coord_data {
        let naddr = identifier.to_string();
        if let Some(route) =
            crate::utils::route_for_kind::route_for_naddr(kind, naddr, pubkey, ident)
        {
            let label = crate::utils::route_for_kind::content_label_for_kind(kind);
            return rsx! {
                Link {
                    to: route,
                    class: "text-foreground hover:text-muted-foreground underline",
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    "{label}"
                }
            };
        }
    }
    rsx! { span { class: "text-muted-foreground", "{mention}" } }
}

#[component]
pub fn TextLinkMention(mention: String) -> Element {
    let lower = mention.to_lowercase();
    let identifier = lower.strip_prefix("nostr:").unwrap_or(&lower);
    let nip19_result = Nip19::from_bech32(identifier).ok();
    let is_coordinate = matches!(&nip19_result, Some(Nip19::Coordinate(_)));

    let parsed: Option<(EventId, Option<Kind>, Option<nostr::key::PublicKey>)> = if is_coordinate {
        None
    } else {
        nip19_result
            .and_then(|n| match n {
                Nip19::Event(ne) => Some((ne.event_id, ne.kind, ne.author)),
                Nip19::EventId(id) => Some((id, None, None)),
                _ => None,
            })
            .or_else(|| try_extract_event_id_from_nevent(identifier).map(|id| (id, None, None)))
    };

    let lookup_eid = parsed.and_then(|(eid, tlv_kind, _)| tlv_kind.is_none().then_some(eid));
    let mut resolved = use_signal(|| None::<(Route, &'static str)>);
    let stale = crate::hooks::use_stale_guard::use_stale_guard();

    use_effect(use_reactive(&lookup_eid, move |eid_opt| {
        let stamp = stale.bump();
        resolved.set(None);
        let Some(eid) = eid_opt else {
            return;
        };
        spawn(async move {
            if let Some(client) = nostr_client::get_client()
                && let Ok(Some(event)) = client.database().event_by_id(&eid).await
                && !stale.is_stale(stamp)
            {
                let route = crate::utils::route_for_kind::route_for_event(&event);
                let label = crate::utils::route_for_kind::content_label_for_event(&event);
                resolved.set(Some((route, label)));
            }
        });
    }));

    if is_coordinate {
        return rsx! { TextLinkNaddr { mention: mention.clone() } };
    }

    let Some((event_id, tlv_kind, author)) = parsed else {
        return rsx! { span { class: "text-muted-foreground", "{mention}" } };
    };

    let event_id_hex = event_id.to_hex();
    let author_hex = author.as_ref().map(|p| p.to_hex());

    if let Some(kind) = tlv_kind {
        let route =
            route_by_event_id_and_kind(&event_id_hex, kind, author_hex.as_deref());
        let label = crate::utils::route_for_kind::content_label_for_kind(kind.as_u16());
        return rsx! {
            Link {
                to: route,
                class: "text-foreground hover:text-muted-foreground underline",
                onclick: move |e: MouseEvent| e.stop_propagation(),
                "{label}"
            }
        };
    }

    if let Some((route, label)) = resolved.cloned() {
        rsx! {
            Link {
                to: route,
                class: "text-foreground hover:text-muted-foreground underline",
                onclick: move |e: MouseEvent| e.stop_propagation(),
                "{label}"
            }
        }
    } else {
        let short = if event_id_hex.len() > 16 {
            format!(
                "{}...{}",
                &event_id_hex[..8],
                &event_id_hex[event_id_hex.len() - 4..]
            )
        } else {
            event_id_hex.clone()
        };
        rsx! {
            Link {
                to: Route::AddressViewer {
                    address: crate::utils::nips::nip19_urls::note_route_id(
                        &event_id_hex,
                        author_hex.as_deref(),
                    ),
                },
                class: "text-foreground hover:text-muted-foreground underline",
                onclick: move |e: MouseEvent| e.stop_propagation(),
                "{short}"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::nips::nip19::{Nip19Event, ToBech32};

    fn test_pubkey() -> nostr::key::PublicKey {
        nostr::key::PublicKey::from_hex(
            "4bc7982c4ee4078b2ada5340ae673f18d3b6a664b1f97e8d6799e6074cb5c39d",
        )
        .unwrap()
    }

    /// Regression: the nevent author TLV must survive parsing — the fetch
    /// ladder's outbox phase (and the profile prefetch) route by it.
    #[test]
    fn parse_event_reference_preserves_nevent_author_and_kind() {
        let id = EventId::from_byte_array([7u8; 32]);
        let pk = test_pubkey();
        let nevent = Nip19Event::new(id)
            .author(pk)
            .kind(Kind::TextNote)
            .to_bech32()
            .unwrap();
        let (parsed_id, parsed_author, parsed_kind) =
            parse_event_reference(&nevent).expect("nevent1 should parse");
        assert_eq!(parsed_id, id);
        assert_eq!(parsed_author, Some(pk));
        assert_eq!(parsed_kind, Some(Kind::TextNote));
    }

    #[test]
    fn parse_event_reference_accepts_note1_without_author() {
        let id = EventId::from_byte_array([9u8; 32]);
        let note = Nip19::EventId(id).to_bech32().unwrap();
        let (parsed_id, parsed_author, parsed_kind) =
            parse_event_reference(&note).expect("note1 should parse");
        assert_eq!(parsed_id, id);
        assert_eq!(parsed_author, None);
        assert_eq!(parsed_kind, None);
    }

    #[test]
    fn parse_event_reference_rejects_non_event_bech32() {
        let npub = test_pubkey().to_bech32().unwrap();
        assert!(parse_event_reference(&npub).is_none());
        assert!(parse_event_reference("not-bech32").is_none());
    }

    /// In-flight guard + negative cache: a second claim for the same pubkey
    /// is refused while one is in flight, and a settle starts a cooldown
    /// that keeps the cache-version bumps (which re-run the effect while
    /// the profile is unresolved) from re-spawning the resolve.
    #[test]
    fn relay_resolve_ledger_guards_in_flight_and_cools_down_after_a_settle() {
        let cooldown = std::time::Duration::from_secs(60);
        let t0 = universal_time::Instant::now();
        let mut ledger = RelayResolveLedger::default();

        assert!(ledger.begin("pk-a", t0, cooldown), "first claim wins");
        assert!(
            !ledger.begin("pk-a", t0, cooldown),
            "no second task while one is in flight"
        );
        assert!(ledger.begin("pk-b", t0, cooldown), "other pubkeys are independent");

        ledger.finish("pk-a", t0);
        assert!(!ledger.begin("pk-a", t0, cooldown), "cooldown just started");
        assert!(
            !ledger.begin("pk-a", t0 + cooldown - std::time::Duration::from_millis(1), cooldown),
            "still inside the cooldown"
        );
        assert!(
            ledger.begin("pk-a", t0 + cooldown, cooldown),
            "eligible again once the cooldown lapses"
        );
    }

    /// A cancelled task (claim dropped mid-resolve) learned nothing: the
    /// pubkey is released with no cooldown, so the next effect run retries.
    #[test]
    fn relay_resolve_ledger_abandon_releases_without_a_cooldown() {
        let cooldown = std::time::Duration::from_secs(60);
        let t0 = universal_time::Instant::now();
        let mut ledger = RelayResolveLedger::default();
        assert!(ledger.begin("pk-a", t0, cooldown));
        ledger.abandon("pk-a");
        assert!(
            ledger.begin("pk-a", t0, cooldown),
            "no cooldown after a cancel"
        );
    }

    /// Pruning forgets only resolutions older than the cooldown, so the
    /// ledger is bounded by the pubkeys resolved in the last window.
    #[test]
    fn relay_resolve_ledger_prune_keeps_the_live_window() {
        let cooldown = std::time::Duration::from_secs(60);
        let t0 = universal_time::Instant::now();
        let mut ledger = RelayResolveLedger::default();
        ledger.begin("old", t0, cooldown);
        ledger.finish("old", t0);
        ledger.begin("new", t0 + cooldown, cooldown);
        ledger.finish("new", t0 + cooldown);
        ledger.prune(t0 + cooldown, cooldown);
        assert!(
            !ledger.begin("new", t0 + cooldown, cooldown),
            "a settle inside the window survives the prune"
        );
        assert!(
            ledger.begin("old", t0 + cooldown, cooldown),
            "an expired entry is gone"
        );
    }
}
