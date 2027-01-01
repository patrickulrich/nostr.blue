//! Typed internal route path constructors decoupled from the root `Route` enum.
//!
//! Vertical crates and `nostrblue-shared-ui` use [`RoutePath`] with Dioxus
//! `Link { to: ... }` and `navigator().push(...)` instead of importing the root
//! `Route` enum or threading dozens of callback props. Every constructor here
//! is round-trip tested against `Route::from_str` in the root crate.

use dioxus::prelude::NavigationTarget;
use std::fmt;
use std::ops::Deref;

/// A validated internal app path that converts directly into Dioxus's
/// [`NavigationTarget::Internal`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RoutePath(pub String);

impl RoutePath {
    /// Construct a `RoutePath` from an internal path string (leading `/`).
    pub fn new(path: impl Into<String>) -> Self {
        Self(path.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_inner(self) -> String {
        self.0
    }
}

impl Deref for RoutePath {
    type Target = str;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<str> for RoutePath {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RoutePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<RoutePath> for String {
    fn from(p: RoutePath) -> Self {
        p.0
    }
}

impl From<RoutePath> for NavigationTarget {
    fn from(path: RoutePath) -> Self {
        NavigationTarget::Internal(path.0)
    }
}

fn enc(s: &str) -> String {
    urlencoding::encode(s).into_owned()
}

fn enc_query(s: &str) -> String {
    nostrblue_protocol::deep_links::encode_router_query_param(s)
}

fn with_optional_query(base: &str, params: &[(&str, Option<&str>)]) -> RoutePath {
    let mut qs = Vec::new();
    for (k, v) in params {
        if let Some(val) = v
            && !val.is_empty()
        {
            qs.push(format!("{k}={}", enc_query(val)));
        }
    }
    if qs.is_empty() {
        RoutePath(base.to_string())
    } else {
        RoutePath(format!("{base}?{}", qs.join("&")))
    }
}

// ─── Core Shell & Social ────────────────────────────────────────────────

pub fn home() -> RoutePath {
    RoutePath("/".to_string())
}

pub fn home_list(list: &str) -> RoutePath {
    with_optional_query("/", &[("list", Some(list))])
}

pub fn welcome() -> RoutePath {
    RoutePath("/welcome".to_string())
}

pub fn explore(dvm: Option<&str>) -> RoutePath {
    with_optional_query("/explore", &[("dvm", dvm)])
}

pub fn trending(source: Option<&str>) -> RoutePath {
    with_optional_query("/trending", &[("source", source)])
}

pub fn search(q: &str) -> RoutePath {
    with_optional_query("/search", &[("q", Some(q))])
}

pub fn profile(pubkey: &str) -> RoutePath {
    RoutePath(format!("/profile/{}", enc(pubkey)))
}

pub fn note(note_id: &str) -> RoutePath {
    RoutePath(format!("/note/{}", enc(note_id)))
}

pub fn note_from_voice(note_id: &str) -> RoutePath {
    RoutePath(format!("/note/{}?from_voice=true", enc(note_id)))
}

pub fn note_new(quote: Option<&str>) -> RoutePath {
    with_optional_query("/notes/new", &[("quote", quote)])
}

pub fn hashtag(tag: &str) -> RoutePath {
    RoutePath(format!("/t/{}", enc(tag.trim_start_matches('#'))))
}

pub fn nip19(identifier: &str) -> RoutePath {
    RoutePath(format!("/id/{}", enc(identifier)))
}

pub fn address(addr: &str) -> RoutePath {
    RoutePath(format!("/{}", enc(addr)))
}

pub fn protocol_open(uri: Option<&str>) -> RoutePath {
    with_optional_query("/open", &[("uri", uri)])
}

pub fn share_intake(
    id: Option<&str>,
    title: Option<&str>,
    text: Option<&str>,
    url: Option<&str>,
) -> RoutePath {
    with_optional_query(
        "/share",
        &[("id", id), ("title", title), ("text", text), ("url", url)],
    )
}

pub fn share_target() -> RoutePath {
    RoutePath("/share-target".to_string())
}

pub fn notifications() -> RoutePath {
    RoutePath("/notifications".to_string())
}

pub fn publish_queue() -> RoutePath {
    RoutePath("/pending".to_string())
}

pub fn bookmarks() -> RoutePath {
    RoutePath("/bookmarks".to_string())
}

pub fn dms() -> RoutePath {
    RoutePath("/dms".to_string())
}

pub fn marmot() -> RoutePath {
    RoutePath("/marmot".to_string())
}

pub fn marmot_new() -> RoutePath {
    RoutePath("/marmot/new".to_string())
}

pub fn marmot_group(group_id: &str) -> RoutePath {
    RoutePath(format!("/marmot/{}", enc(group_id)))
}

pub fn marmot_group_info(group_id: &str) -> RoutePath {
    RoutePath(format!("/marmot/{}/info", enc(group_id)))
}

pub fn marmot_devices() -> RoutePath {
    RoutePath("/marmot/devices".to_string())
}

pub fn blossom() -> RoutePath {
    RoutePath("/blossom".to_string())
}

pub fn lists() -> RoutePath {
    RoutePath("/lists".to_string())
}

pub fn list_detail(identifier: &str) -> RoutePath {
    RoutePath(format!("/lists/{}", enc(identifier)))
}

// ─── Settings & Relays ──────────────────────────────────────────────────

pub fn settings() -> RoutePath {
    RoutePath("/settings".to_string())
}

pub fn settings_account() -> RoutePath {
    RoutePath("/settings/account".to_string())
}

pub fn settings_ai() -> RoutePath {
    RoutePath("/settings/ai".to_string())
}

pub fn settings_payments() -> RoutePath {
    RoutePath("/settings/payments".to_string())
}

pub fn settings_mostro() -> RoutePath {
    RoutePath("/settings/mostro".to_string())
}

pub fn settings_relays() -> RoutePath {
    RoutePath("/settings/relays".to_string())
}

pub fn settings_downloads() -> RoutePath {
    RoutePath("/settings/downloads".to_string())
}

pub fn settings_notifications() -> RoutePath {
    RoutePath("/settings/notifications".to_string())
}

pub fn settings_messages() -> RoutePath {
    RoutePath("/settings/messages".to_string())
}

pub fn relay_explorer() -> RoutePath {
    RoutePath("/relays/explore".to_string())
}

pub fn relay_detail(relay_id: &str) -> RoutePath {
    RoutePath(format!("/relays/{}", enc(relay_id)))
}

// ─── Knowledge Base (Articles, Wiki, Publications, Citations, NIPs) ─────

pub fn articles() -> RoutePath {
    RoutePath("/articles".to_string())
}

pub fn article_detail(naddr: &str) -> RoutePath {
    RoutePath(format!("/articles/{}", enc(naddr)))
}

pub fn article_new(edit: Option<&str>) -> RoutePath {
    with_optional_query("/articles/new", &[("edit", edit)])
}

pub fn wiki_home() -> RoutePath {
    RoutePath("/wiki".to_string())
}

pub fn wiki_new(edit: Option<&str>, fork: Option<&str>, topic: Option<&str>) -> RoutePath {
    with_optional_query(
        "/wiki/new",
        &[("edit", edit), ("fork", fork), ("topic", topic)],
    )
}

pub fn wiki_detail(npub: &str, identifier: &str) -> RoutePath {
    RoutePath(format!("/wiki/{}/{}", enc(npub), enc(identifier)))
}

pub fn wiki_slug(slug: &str, prefer: Option<&str>) -> RoutePath {
    with_optional_query(&format!("/wiki/{}", enc(slug)), &[("prefer", prefer)])
}

pub fn wiki_author(pubkey: &str) -> RoutePath {
    RoutePath(format!("/wiki/author/{}", enc(pubkey)))
}

pub fn publications_home() -> RoutePath {
    RoutePath("/publications".to_string())
}

pub fn publication_new(edit: Option<&str>) -> RoutePath {
    with_optional_query("/publications/new", &[("edit", edit)])
}

pub fn publication_search(query: &str) -> RoutePath {
    with_optional_query("/publications/search", &[("query", Some(query))])
}

pub fn publication_detail(naddr: &str) -> RoutePath {
    RoutePath(format!("/publications/{}", enc(naddr)))
}

pub fn citations_home() -> RoutePath {
    RoutePath("/citations".to_string())
}

pub fn citation_detail(naddr: &str) -> RoutePath {
    RoutePath(format!("/citations/{}", enc(naddr)))
}

pub fn nips_home() -> RoutePath {
    RoutePath("/nips".to_string())
}

pub fn nip_new(edit: Option<&str>) -> RoutePath {
    with_optional_query("/nips/new", &[("edit", edit)])
}

pub fn nip_detail(nip_id: &str) -> RoutePath {
    RoutePath(format!("/nips/{}", enc(nip_id)))
}

pub fn highlights(source: Option<&str>, tag: Option<&str>) -> RoutePath {
    with_optional_query("/highlights", &[("source", source), ("tag", tag)])
}

pub fn highlight_new(
    url: Option<&str>,
    quote: Option<&str>,
    source_addr: Option<&str>,
    source_event: Option<&str>,
) -> RoutePath {
    with_optional_query(
        "/highlights/new",
        &[
            ("url", url),
            ("quote", quote),
            ("source_addr", source_addr),
            ("source_event", source_event),
        ],
    )
}

// ─── Faith / Scripture ──────────────────────────────────────────────────

pub fn faith_home(tab: Option<&str>) -> RoutePath {
    with_optional_query("/faith", &[("tab", tab)])
}

pub fn faith_bible_chapter(
    translation: &str,
    book: &str,
    chapter: u32,
    verse: Option<u32>,
) -> RoutePath {
    let base = format!(
        "/faith/bible/{}/{}/{}",
        enc(translation),
        enc(book),
        chapter
    );
    match verse {
        Some(v) => RoutePath(format!("{base}?verse={v}")),
        None => RoutePath(base),
    }
}

pub fn faith_bible_search() -> RoutePath {
    RoutePath("/faith/bible/search".to_string())
}

pub fn faith_quran_search() -> RoutePath {
    RoutePath("/faith/quran/search".to_string())
}

pub fn faith_quran_surah(surah: u32, ayah: Option<u32>) -> RoutePath {
    match ayah {
        Some(a) => RoutePath(format!("/faith/quran/{surah}?ayah={a}")),
        None => RoutePath(format!("/faith/quran/{surah}")),
    }
}

// ─── AI Chat ────────────────────────────────────────────────────────────

pub fn ai_chat() -> RoutePath {
    RoutePath("/ai-chat".to_string())
}

// ─── Audio (Music, Podcasts, Radio) ─────────────────────────────────────

pub fn music_home() -> RoutePath {
    RoutePath("/music".to_string())
}

pub fn music_tracks() -> RoutePath {
    RoutePath("/music/tracks".to_string())
}

pub fn music_albums() -> RoutePath {
    RoutePath("/music/albums".to_string())
}

pub fn music_artists() -> RoutePath {
    RoutePath("/music/artists".to_string())
}

pub fn music_playlists() -> RoutePath {
    RoutePath("/music/playlists".to_string())
}

pub fn music_radio() -> RoutePath {
    RoutePath("/music/radio".to_string())
}

pub fn music_leaderboard() -> RoutePath {
    RoutePath("/music/leaderboard".to_string())
}

pub fn music_artist(artist_id: &str) -> RoutePath {
    RoutePath(format!("/music/artist/{}", enc(artist_id)))
}

pub fn music_album(album_id: &str) -> RoutePath {
    RoutePath(format!("/music/album/{}", enc(album_id)))
}

pub fn music_search(q: &str) -> RoutePath {
    with_optional_query("/music/search", &[("q", Some(q))])
}

pub fn music_track_new() -> RoutePath {
    RoutePath("/music/track/new".to_string())
}

pub fn music_playlist_new() -> RoutePath {
    RoutePath("/music/playlist/new".to_string())
}

pub fn music_playlist_detail(naddr: &str) -> RoutePath {
    RoutePath(format!("/music/playlist/{}", enc(naddr)))
}

pub fn music_rss_album(feed_id: u64) -> RoutePath {
    RoutePath(format!("/music/rss/album/{feed_id}"))
}

pub fn music_rss_artist(artist: &str) -> RoutePath {
    with_optional_query("/music/rss/artist", &[("artist", Some(artist))])
}

pub fn music_track_detail(track_id: &str) -> RoutePath {
    music_track_detail_at(track_id, None)
}

pub fn music_track_detail_at(track_id: &str, t: Option<u64>) -> RoutePath {
    let base = format!("/music/track/{}", enc(track_id));
    let t_str = t.map(|s| s.to_string());
    with_optional_query(&base, &[("t", t_str.as_deref())])
}

pub fn podcast_home() -> RoutePath {
    RoutePath("/podcast".to_string())
}

pub fn podcast_trending() -> RoutePath {
    RoutePath("/podcast/trending".to_string())
}

pub fn podcast_episode_new() -> RoutePath {
    RoutePath("/podcast/episode/new".to_string())
}

pub fn podcast_nostr_detail(naddr: &str) -> RoutePath {
    RoutePath(format!("/podcast/nostr/{}", enc(naddr)))
}

pub fn podcast_rss_feed_detail(podcast_id: &str) -> RoutePath {
    RoutePath(format!("/podcast/rss/{}", enc(podcast_id)))
}

pub fn podcast_nostr_episode_detail(naddr: &str) -> RoutePath {
    podcast_nostr_episode_detail_at(naddr, None)
}

pub fn podcast_nostr_episode_detail_at(naddr: &str, t: Option<u64>) -> RoutePath {
    let base = format!("/podcast/nostr/episode/{}", enc(naddr));
    let t_str = t.map(|s| s.to_string());
    with_optional_query(&base, &[("t", t_str.as_deref())])
}

pub fn podcast_rss_episode_detail(podcast_id: &str, episode_id: &str) -> RoutePath {
    podcast_rss_episode_detail_at(podcast_id, episode_id, None)
}

pub fn podcast_rss_episode_detail_at(
    podcast_id: &str,
    episode_id: &str,
    t: Option<u64>,
) -> RoutePath {
    let base = format!(
        "/podcast/rss/episode/{}/{}",
        enc(podcast_id),
        enc(episode_id)
    );
    let t_str = t.map(|s| s.to_string());
    with_optional_query(&base, &[("t", t_str.as_deref())])
}

pub fn radio_home() -> RoutePath {
    RoutePath("/radio".to_string())
}

pub fn radio_station_new(edit_naddr: Option<&str>) -> RoutePath {
    with_optional_query("/radio/new", &[("edit_naddr", edit_naddr)])
}

pub fn radio_station(naddr: &str) -> RoutePath {
    RoutePath(format!("/radio/{}", enc(naddr)))
}

// ─── Video & Live ───────────────────────────────────────────────────────

pub fn videos() -> RoutePath {
    RoutePath("/videos".to_string())
}

pub fn videos_verts() -> RoutePath {
    RoutePath("/videos/verts".to_string())
}

pub fn video_detail(video_id: &str) -> RoutePath {
    RoutePath(format!("/videos/{}", enc(video_id)))
}

pub fn videos_live() -> RoutePath {
    RoutePath("/videos/live".to_string())
}

pub fn videos_live_tag(tag: &str) -> RoutePath {
    RoutePath(format!("/videos/live/tag/{}", enc(tag)))
}

pub fn live_stream_new() -> RoutePath {
    RoutePath("/videos/live/new".to_string())
}

pub fn live_stream_detail(note_id: &str) -> RoutePath {
    RoutePath(format!("/videos/live/{}", enc(note_id)))
}

pub fn video_new_landscape() -> RoutePath {
    RoutePath("/videos/new/landscape".to_string())
}

pub fn video_new_portrait() -> RoutePath {
    RoutePath("/videos/new/portrait".to_string())
}

// ─── Marketplace (Shop) ─────────────────────────────────────────────────

pub fn shop_home() -> RoutePath {
    RoutePath("/marketplace".to_string())
}

pub fn shop_home_with_query(qs: &str) -> RoutePath {
    let trimmed = qs.trim().trim_start_matches('?');
    if trimmed.is_empty() {
        shop_home()
    } else {
        RoutePath(format!("/marketplace?{trimmed}"))
    }
}

pub fn shop_product_detail(naddr: &str) -> RoutePath {
    RoutePath(format!("/marketplace/product/{}", enc(naddr)))
}

pub fn shop_product_new() -> RoutePath {
    RoutePath("/marketplace/product/new".to_string())
}

pub fn shop_product_edit(naddr: &str) -> RoutePath {
    RoutePath(format!("/marketplace/product/edit/{}", enc(naddr)))
}

pub fn shop_cart() -> RoutePath {
    RoutePath("/marketplace/cart".to_string())
}

pub fn shop_checkout() -> RoutePath {
    RoutePath("/marketplace/checkout".to_string())
}

pub fn shop_orders() -> RoutePath {
    RoutePath("/marketplace/orders".to_string())
}

pub fn shop_merchant() -> RoutePath {
    RoutePath("/marketplace/merchant".to_string())
}

pub fn shop_merchant_orders() -> RoutePath {
    RoutePath("/marketplace/merchant/orders".to_string())
}

pub fn shop_collection(naddr: &str) -> RoutePath {
    RoutePath(format!("/marketplace/collection/{}", enc(naddr)))
}

pub fn shop_collection_new() -> RoutePath {
    RoutePath("/marketplace/collection/new".to_string())
}

pub fn shop_shipping_new() -> RoutePath {
    RoutePath("/marketplace/shipping/new".to_string())
}

pub fn shop_shipping_policy() -> RoutePath {
    RoutePath("/marketplace/shipping/policy".to_string())
}

pub fn shop_search(q: &str) -> RoutePath {
    with_optional_query("/marketplace/search", &[("q", Some(q))])
}

pub fn shop_merchants() -> RoutePath {
    RoutePath("/marketplace/merchants".to_string())
}

pub fn shop_storefront(npub: &str) -> RoutePath {
    RoutePath(format!("/marketplace/store/{}", enc(npub)))
}

pub fn shop_collections() -> RoutePath {
    RoutePath("/marketplace/collections".to_string())
}

pub fn shop_events() -> RoutePath {
    RoutePath("/marketplace/events".to_string())
}

pub fn shop_event_new() -> RoutePath {
    RoutePath("/marketplace/events/new".to_string())
}

pub fn shop_event_detail(naddr: &str) -> RoutePath {
    RoutePath(format!("/marketplace/events/{}", enc(naddr)))
}

pub fn shop_legacy() -> RoutePath {
    RoutePath("/marketplace/legacy".to_string())
}

pub fn shop_legacy_stall(naddr: &str) -> RoutePath {
    RoutePath(format!("/marketplace/legacy/stall/{}", enc(naddr)))
}

// ─── Code Hosting (NIP-34) ──────────────────────────────────────────────

pub fn code_home() -> RoutePath {
    RoutePath("/code".to_string())
}

pub fn code_new() -> RoutePath {
    RoutePath("/code/new".to_string())
}

pub fn code_stars() -> RoutePath {
    RoutePath("/code/stars".to_string())
}

pub fn code_bounties() -> RoutePath {
    RoutePath("/code/bounties".to_string())
}

pub fn code_settings() -> RoutePath {
    RoutePath("/code/settings".to_string())
}

pub fn code_global_issues() -> RoutePath {
    RoutePath("/code/issues".to_string())
}

pub fn code_global_pulls() -> RoutePath {
    RoutePath("/code/pulls".to_string())
}

pub fn code_notifications() -> RoutePath {
    RoutePath("/code/notifications".to_string())
}

pub fn code_explore() -> RoutePath {
    RoutePath("/code/explore".to_string())
}

pub fn code_repositories() -> RoutePath {
    RoutePath("/code/repositories".to_string())
}

pub fn code_snippets() -> RoutePath {
    RoutePath("/code/snippets".to_string())
}

pub fn code_snippet_new() -> RoutePath {
    RoutePath("/code/snippets/new".to_string())
}

pub fn code_snippet_detail(note_id: &str) -> RoutePath {
    RoutePath(format!("/code/snippet/{}", enc(note_id)))
}

pub fn code_import() -> RoutePath {
    RoutePath("/code/import".to_string())
}

pub fn code_search(q: &str) -> RoutePath {
    with_optional_query("/code/search", &[("q", Some(q))])
}

pub fn code_repo(naddr: &str) -> RoutePath {
    RoutePath(format!("/code/repo/{}", enc(naddr)))
}

pub fn code_repo_sub(naddr: &str, sub: &str) -> RoutePath {
    RoutePath(format!("/code/repo/{}/{}", enc(naddr), sub))
}

pub fn code_repo_commit(naddr: &str, sha: &str) -> RoutePath {
    RoutePath(format!("/code/repo/{}/commit/{}", enc(naddr), enc(sha)))
}

pub fn code_repo_path(naddr: &str, kind: &str, git_ref: &str, path: &[String]) -> RoutePath {
    // Normalize `git_ref` so callers passing either a logical ref (`feature/my-branch`)
    // or a pre-encoded segment (`feature%2Fmy-branch`) always produce a single-encoded
    // route segment (`feature%2Fmy-branch`), never double- or triple-encoding `%2F`.
    let decoded_ref = urlencoding::decode(git_ref)
        .map(|s| s.into_owned())
        .unwrap_or_else(|_| git_ref.to_string());
    let trimmed_ref = decoded_ref.trim();
    let canonical_ref = if trimmed_ref.is_empty() {
        "HEAD"
    } else {
        trimmed_ref
    };
    let mut url = format!("/code/repo/{}/{}/{}", enc(naddr), kind, enc(canonical_ref));
    for seg in path {
        url.push('/');
        url.push_str(&enc(seg));
    }
    RoutePath(url)
}

pub fn code_issue_detail(note_id: &str) -> RoutePath {
    RoutePath(format!("/code/issue/{}", enc(note_id)))
}

pub fn code_pull_detail(note_id: &str) -> RoutePath {
    RoutePath(format!("/code/pull/{}", enc(note_id)))
}

pub fn code_discussion_detail(note_id: &str) -> RoutePath {
    RoutePath(format!("/code/discussion/{}", enc(note_id)))
}

pub fn code_user_profile(pubkey: &str) -> RoutePath {
    RoutePath(format!("/code/profile/{}", enc(pubkey)))
}

pub fn code_pages() -> RoutePath {
    RoutePath("/code/pages".to_string())
}

// ─── Mostro P2P ─────────────────────────────────────────────────────────

pub fn mostro_home() -> RoutePath {
    RoutePath("/mostro".to_string())
}

pub fn mostro_order_detail(naddr: &str) -> RoutePath {
    RoutePath(format!("/mostro/order/{}", enc(naddr)))
}

pub fn mostro_trade_detail(order_id: &str) -> RoutePath {
    RoutePath(format!("/mostro/trade/{}", enc(order_id)))
}

pub fn mostro_create_order(relist: Option<&str>) -> RoutePath {
    mostro_create_order_with_currency(relist, None)
}

pub fn mostro_create_order_with_currency(
    relist: Option<&str>,
    currency: Option<&str>,
) -> RoutePath {
    with_optional_query("/mostro/create", &[("relist", relist), ("currency", currency)])
}

pub fn mostro_my_trades() -> RoutePath {
    RoutePath("/mostro/trades".to_string())
}

pub fn mostro_node_info() -> RoutePath {
    RoutePath("/mostro/node".to_string())
}

pub fn mostro_notifications() -> RoutePath {
    RoutePath("/mostro/notifications".to_string())
}

pub fn mostro_admin_disputes() -> RoutePath {
    RoutePath("/mostro/admin/disputes".to_string())
}

pub fn mostro_admin_solvers() -> RoutePath {
    RoutePath("/mostro/admin/solvers".to_string())
}

pub fn mostro_admin_dispute_detail(dispute_id: &str) -> RoutePath {
    RoutePath(format!("/mostro/admin/dispute/{}", enc(dispute_id)))
}

// ─── Social Spaces (Chats, Communities, Groups, Topics) ─────────────────

pub fn chats() -> RoutePath {
    RoutePath("/chats".to_string())
}

pub fn chat_new() -> RoutePath {
    RoutePath("/chats/new".to_string())
}

pub fn chat_detail(channel_id: &str) -> RoutePath {
    RoutePath(format!("/chats/{}", enc(channel_id)))
}

pub fn communities() -> RoutePath {
    RoutePath("/communities".to_string())
}

pub fn community_new(naddr: Option<&str>) -> RoutePath {
    with_optional_query("/communities/new", &[("naddr", naddr)])
}

pub fn community_page(naddr: &str) -> RoutePath {
    RoutePath(format!("/community/{}", enc(naddr)))
}

pub fn community_post_detail(naddr: &str, event_id: &str) -> RoutePath {
    RoutePath(format!(
        "/community/{}/post/{}",
        enc(naddr),
        enc(event_id)
    ))
}

pub fn groups() -> RoutePath {
    RoutePath("/groups".to_string())
}

pub fn group_new(relay: Option<&str>, parent: Option<&str>) -> RoutePath {
    with_optional_query("/groups/new", &[("relay", relay), ("parent", parent)])
}

pub fn group_detail(encoded_relay: &str, group_id: &str, invite: Option<&str>) -> RoutePath {
    with_optional_query(
        &format!("/group/{}/{}", enc(encoded_relay), enc(group_id)),
        &[("invite", invite)],
    )
}

pub fn topics_home() -> RoutePath {
    RoutePath("/topics".to_string())
}

pub fn topics_popular() -> RoutePath {
    RoutePath("/topics/popular".to_string())
}

pub fn topics_browse() -> RoutePath {
    RoutePath("/topics/browse".to_string())
}

pub fn topic_new_post() -> RoutePath {
    RoutePath("/topics/new".to_string())
}

pub fn topic_create() -> RoutePath {
    RoutePath("/topics/create".to_string())
}

pub fn topic_search() -> RoutePath {
    RoutePath("/topics/search".to_string())
}

pub fn topic_discover() -> RoutePath {
    RoutePath("/topics/discover".to_string())
}

pub fn topic_feed(topic: &str) -> RoutePath {
    RoutePath(format!("/topics/t/{}", enc(topic)))
}

pub fn topic_post_detail(topic: &str, post_id: &str) -> RoutePath {
    RoutePath(format!(
        "/topics/t/{}/post/{}",
        enc(topic),
        enc(post_id)
    ))
}

// ─── Events, Calendar, Places & Maps ────────────────────────────────────

pub fn events() -> RoutePath {
    RoutePath("/events".to_string())
}

pub fn calendar() -> RoutePath {
    RoutePath("/calendar".to_string())
}

pub fn calendar_event_detail(naddr: &str, from: Option<&str>) -> RoutePath {
    with_optional_query(&format!("/calendar/{}", enc(naddr)), &[("from", from)])
}

pub fn calendar_event_new(
    edit_naddr: Option<&str>,
    g: Option<&str>,
    date: Option<&str>,
    time: Option<&str>,
    duplicate: Option<&str>,
) -> RoutePath {
    with_optional_query(
        "/calendar/new",
        &[
            ("edit_naddr", edit_naddr),
            ("g", g),
            ("date", date),
            ("time", time),
            ("duplicate", duplicate),
        ],
    )
}

pub fn maps() -> RoutePath {
    RoutePath("/maps".to_string())
}

pub fn maps_with_query(query: &crate::map_query::MapQuery) -> RoutePath {
    let qs = query.to_string();
    if qs.is_empty() {
        RoutePath("/maps".to_string())
    } else {
        RoutePath(format!("/maps?{qs}"))
    }
}

pub fn places_home() -> RoutePath {
    RoutePath("/places".to_string())
}

pub fn osm_place(osm_type: &str, osm_id: u64) -> RoutePath {
    RoutePath(format!("/places/osm/{}/{}", enc(osm_type), osm_id))
}

pub fn place_guide(naddr: &str) -> RoutePath {
    RoutePath(format!("/places/list/{}", enc(naddr)))
}

pub fn places_map() -> RoutePath {
    RoutePath("/places/map".to_string())
}

pub fn deflock_home() -> RoutePath {
    RoutePath("/deflock".to_string())
}

// ─── Wallets ────────────────────────────────────────────────────────────

pub fn wallet_hub(
    asset: Option<&str>,
    wallet: Option<&str>,
    tab: Option<&str>,
    uri: Option<&str>,
) -> RoutePath {
    with_optional_query(
        "/wallet",
        &[("asset", asset), ("wallet", wallet), ("tab", tab), ("uri", uri)],
    )
}

pub fn cashu_wallet() -> RoutePath {
    wallet_hub(Some("btc"), Some("cashu"), None, None)
}

pub fn scruple_wallet(tab: Option<&str>, uri: Option<&str>) -> RoutePath {
    wallet_hub(Some("xsl"), None, tab, uri)
}

pub fn bch_wallet(tab: Option<&str>) -> RoutePath {
    wallet_hub(Some("bch"), None, tab, None)
}

pub fn spark_wallet(tab: Option<&str>) -> RoutePath {
    wallet_hub(Some("btc"), Some("spark"), tab, None)
}

// ─── Other Verticals (Recipes, Pinboards, Badges, Packs, Polls, etc.) ───

pub fn recipes_home() -> RoutePath {
    RoutePath("/recipes".to_string())
}

pub fn recipe_detail(naddr: &str) -> RoutePath {
    RoutePath(format!("/recipes/{}", enc(naddr)))
}

pub fn pinboards_home() -> RoutePath {
    RoutePath("/pinboards".to_string())
}

pub fn pinboard_new() -> RoutePath {
    RoutePath("/pinboards/new".to_string())
}

pub fn pinboard_detail(naddr: &str) -> RoutePath {
    RoutePath(format!("/pinboards/{}", enc(naddr)))
}

pub fn badges_home() -> RoutePath {
    RoutePath("/badges".to_string())
}

pub fn badge_detail(naddr: &str) -> RoutePath {
    RoutePath(format!("/badges/{}", enc(naddr)))
}

pub fn packs_home() -> RoutePath {
    RoutePath("/packs".to_string())
}

pub fn pack_detail(naddr: &str) -> RoutePath {
    RoutePath(format!("/packs/{}", enc(naddr)))
}

pub fn photos() -> RoutePath {
    RoutePath("/photos".to_string())
}

pub fn photo_detail(photo_id: &str) -> RoutePath {
    RoutePath(format!("/photos/{}", enc(photo_id)))
}

pub fn polls() -> RoutePath {
    RoutePath("/polls".to_string())
}

pub fn poll_view(noteid: &str) -> RoutePath {
    RoutePath(format!("/polls/{}", enc(noteid)))
}

pub fn sites_home() -> RoutePath {
    RoutePath("/sites".to_string())
}

pub fn site_browser(address: &str) -> RoutePath {
    RoutePath(format!("/sites/open/{}", enc(address)))
}

pub fn nests_home() -> RoutePath {
    RoutePath("/nests".to_string())
}

pub fn nest_detail(naddr: &str) -> RoutePath {
    RoutePath(format!("/nests/{}", enc(naddr)))
}

pub fn games_hub() -> RoutePath {
    RoutePath("/games".to_string())
}

pub fn game_detail(naddr: &str) -> RoutePath {
    RoutePath(format!("/games/view/{}", enc(naddr)))
}

pub fn chess_home() -> RoutePath {
    RoutePath("/games/chess".to_string())
}

pub fn chess_game_detail(game_id: &str) -> RoutePath {
    RoutePath(format!("/games/chess/{}", enc(game_id)))
}

pub fn weather_home() -> RoutePath {
    RoutePath("/weather".to_string())
}

pub fn zap_goals_home() -> RoutePath {
    RoutePath("/zapgoals".to_string())
}

pub fn attestations(author: Option<&str>) -> RoutePath {
    with_optional_query("/attestations", &[("author", author)])
}

pub fn voice_messages() -> RoutePath {
    RoutePath("/voicemessages".to_string())
}

pub fn voice_message_detail(voice_id: &str) -> RoutePath {
    RoutePath(format!("/voicemessages/{}", enc(voice_id)))
}

pub fn workouts() -> RoutePath {
    RoutePath("/workouts".to_string())
}

pub fn workout_detail(note_id: &str) -> RoutePath {
    RoutePath(format!("/workouts/{}", enc(note_id)))
}

/// Default Bible translation ID shared with highlight cards and scripture links.
pub const DEFAULT_BIBLE_TRANSLATION: &str = "BSB";

/// Canonical external `/faith/bible/...` share URL with optional `?verse=N`.
pub fn get_nostr_blue_bible_verse_url(
    translation: &str,
    book: &str,
    chapter: u32,
    verse: Option<u32>,
) -> String {
    let base = format!(
        "https://nostr.blue/faith/bible/{}/{}/{}",
        enc(translation),
        enc(book),
        chapter,
    );
    match verse {
        Some(v) => format!("{base}?verse={v}"),
        None => base,
    }
}

/// Canonical external `/faith/quran/{surah}` share URL with optional `?ayah=N`.
pub fn get_nostr_blue_quran_faith_url(surah: u32, ayah: Option<u32>) -> String {
    match ayah {
        Some(a) => format!("https://nostr.blue/faith/quran/{surah}?ayah={a}"),
        None => format!("https://nostr.blue/faith/quran/{surah}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_repo_path_encodes_slashed_git_ref_exactly_once() {
        let logical = "feature/sub/branch";
        let path = vec!["src".to_string(), "main.rs".to_string()];

        let route = code_repo_path("naddr1example", "tree", logical, &path);
        assert_eq!(
            route.as_str(),
            "/code/repo/naddr1example/tree/feature%2Fsub%2Fbranch/src/main.rs"
        );
        assert!(!route.as_str().contains("%252F"));

        // Extracting the single route segment and decoding once (matching Dioxus router)
        // recovers the exact logical branch name, and re-emitting stays single-encoded.
        let segment = route
            .as_str()
            .split('/')
            .nth(5)
            .expect("git_ref segment present");
        let decoded = urlencoding::decode(segment).expect("valid utf-8");
        assert_eq!(decoded, logical);

        // Even if an upstream caller passes a pre-encoded segment, `code_repo_path`
        // must not double-encode `%2F` into `%252F`.
        let from_encoded = code_repo_path("naddr1example", "tree", segment, &path);
        assert_eq!(from_encoded, route);

        let empty_ref = code_repo_path("naddr1example", "tree", "  ", &[]);
        assert_eq!(empty_ref.as_str(), "/code/repo/naddr1example/tree/HEAD");
    }
}
