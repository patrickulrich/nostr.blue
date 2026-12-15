use dioxus::prelude::*;
mod nav_link;
mod redirects;
mod sidebar_icons;
use nav_link::NavLink;
use redirects::*;
use sidebar_icons::render_sidebar_icon;
pub mod about;
pub mod about_donate;
pub mod address_viewer;
pub mod ai_chat;
pub mod articles;
pub mod badges;
pub mod bible;
pub mod blossom;
pub mod quran;
pub mod bookmarks;
#[cfg(feature = "cashu")]
pub mod cashu_wallet;
pub mod chats;
pub mod citations;
pub mod code;
pub mod community;
pub mod cookies;
pub mod csae;
pub mod dms;
pub mod dvm;
pub mod events;
pub mod explore;
pub mod groups;
pub mod hashtag;
pub mod highlights;
pub mod home;
mod list_detail;
mod lists;
pub mod music;
pub mod nests;
pub mod games;
pub mod nips;
pub mod note_new;
pub mod notifications;
pub mod mostro;
pub mod packs;
pub mod photo_new;
pub mod photos;
pub mod story_new;
pub mod pin;
pub mod podcast;
pub mod polls;
pub mod publish_queue;
pub mod privacy;
pub mod workouts;
pub mod radio;
pub mod recipes;
pub mod relay_detail;
pub mod relay_explorer;
pub mod search;
pub mod settings;
pub mod shop;
pub mod terms;
pub mod topics;
pub mod trending;
pub mod video;
pub mod video_new_landscape;
pub mod video_new_portrait;
pub mod voice;
pub mod weather;
pub mod webbookmarks;
pub mod welcome;
pub mod wiki;
pub mod zapgoals;
pub mod places;
pub mod deflock;
use about::About;
use about_donate::AboutDonate;
use address_viewer::AddressViewer;
use ai_chat::AIChat;
use articles::{ArticleNew, Articles, PublicationNew, PublicationSearch, PublicationsHome};
use badges::{BadgeNew, BadgesHome};
use bible::{BibleChapter, BibleHome, BibleSearch};
use quran::{QuranHome, QuranSearch, QuranSurah};
use blossom::BlossomPage;
use bookmarks::Bookmarks;
    #[cfg(feature = "cashu")]
    use cashu_wallet::CashuWallet;
use chats::{ChatDetail, ChatNew, Chats};
use citations::{CitationsHome};
use code::{
    CodeBounties, CodeDiscussionNew, CodeExplore, CodeGlobalIssues, CodeGlobalPulls, CodeHome, CodeImport, CodeIssueNew, CodeNew, CodeNotifications, CodePages, CodePullNew, CodeRepoArchitecture, CodeRepoBlame, CodeRepoBlob, CodeRepoCommit, CodeRepoCommits, CodeRepoCompare, CodeRepoDiscussions, CodeRepoEditFile, CodeRepoInsights, CodeRepoIssues, CodeRepoNewFile, CodeRepoPages, CodeRepoProjects, CodeRepoPulls, CodeRepoReleases, CodeRepoSettings, CodeRepoTree, CodeRepoUpload, CodeRepositories, CodeSearch, CodeSettings, CodeSnippetNew, CodeSnippets, CodeStars,
};
use community::{Communities, CommunityNew};
use games::{ChessGameDetail, ChessGameNew, ChessHome, ChessPgnViewer, GamesHub};
use groups::{GroupDetail, Groups};
use cookies::Cookies;
use csae::Csae;
use dms::DMs;
use dvm::DVM;
use events::{Calendar, CalendarEventDetail, CalendarEventNew, Events};
use explore::Explore;
use hashtag::Hashtag;
use highlights::Highlights;
use home::Home;
use list_detail::ListDetail;
use lists::Lists;
use music::{
    MusicAlbum, MusicAlbums, MusicArtist, MusicArtists, MusicHome, MusicLeaderboard, MusicPlaylistNew, MusicPlaylists, MusicRadio, MusicRssAlbum, MusicRssArtist, MusicSearch, MusicTrackDetail, MusicTrackNew, MusicTracks,
};
use nests::{NestCreate, NestServers, NestsHome};
use nips::{NipDetail, NipNew, NipsHome};
use note_new::NoteNew;
use notifications::Notifications;
use mostro::{
    MostroAdminDisputeDetail, MostroAdminDisputes, MostroAdminSolvers, MostroCreateOrder,
    MostroHome, MostroMyTrades, MostroNotifications, MostroOrderDetail, MostroTradeDetail,
};
use packs::{PackNew, PacksHome};
use photo_new::PhotoNew;
use photos::{Photos};
use story_new::StoryNew;
use pin::{PinBoardEdit, PinBoardNew, PinBoardsHome, PinNew, UserPins};
use podcast::{PodcastHome, PodcastRssEpisodeDetail, PodcastRssFeedDetail, PodcastTrending};
use polls::{PollNew, Polls};
use publish_queue::PublishQueue;
use workouts::{WorkoutDetail, WorkoutNew, WorkoutsHome as Workouts};
use privacy::Privacy;
use radio::{RadioHome, RadioStationNew};
use recipes::{RecipeChef, RecipeFork, RecipeNew, RecipesAll, RecipesByTag, RecipesHome};
use relay_detail::RelayDetail;
use relay_explorer::RelayExplorer;
use search::Search;
use settings::{Settings, SettingsAi, SettingsBlocklist, SettingsDownloads, SettingsMuted, SettingsMostro, SettingsRelays};
use shop::{
    ShopCart, ShopCheckout, ShopCollectionNew, ShopHome, ShopMerchant, ShopMerchantOrders, ShopOrders, ShopProductEdit, ShopProductNew, ShopSearch, ShopShippingNew,
};
use terms::Terms;
use topics::{TopicCreate, TopicDiscover, TopicFeed, TopicNewPost, TopicPostDetail, TopicSearch, TopicsBrowse, TopicsHome, TopicsPopular};
use trending::Trending;
use video::{LiveStreamNew, Videos, VideosLive, VideosLiveTag, VideosVerts};
use video_new_landscape::VideoNewLandscape;
use video_new_portrait::VideoNewPortrait;
use voice::{VoiceMessageNew, VoiceMessages};
use weather::{WeatherDetail, WeatherHome, WeatherSearch};
use webbookmarks::WebBookmarks;
use welcome::Welcome;
use wiki::{WikiDetail, WikiHome, WikiNew, WikiSlug};
use zapgoals::{ZapGoalsHome, ZapGoalsNew};
use places::{PlacesHome, PlacesMap};
use deflock::DeflockHome;
/// App routes
#[derive(Clone, Routable, Debug, PartialEq)]
#[rustfmt::skip]
#[allow(clippy::upper_case_acronyms)]
pub enum Route {
    #[layout(Layout)]
    #[route("/?:list")]
    Home { list: String },
    #[route("/welcome")]
    Welcome {},
    #[route("/explore")]
    Explore {},
    #[route("/trending?:source")]
    Trending { source: Option<String> },
    #[route("/search?:q")]
    Search { q: String },
    #[route("/articles")]
    Articles {},
    #[route("/articles/:naddr")]
    ArticleDetail { naddr: String },
    #[route("/videos")]
    Videos {},
    #[route("/videos/verts")]
    VideosVerts {},
    #[route("/videos/:video_id")]
    VideoDetail { video_id: String },
    #[route("/videos/live")]
    VideosLive {},
    #[route("/videos/live/tag/:tag")]
    VideosLiveTag { tag: String },
    #[route("/videos/live/new")]
    LiveStreamNew {},
    #[route("/videos/live/:note_id")]
    LiveStreamDetail { note_id: String },
    #[route("/music")]
    MusicHome {},
    #[route("/music/tracks")]
    MusicTracks {},
    #[route("/music/albums")]
    MusicAlbums {},
    #[route("/music/artists")]
    MusicArtists {},
    #[route("/music/playlists")]
    MusicPlaylists {},
    #[route("/music/radio")]
    MusicRadio {},
    #[route("/music/leaderboard")]
    MusicLeaderboard {},
    #[route("/music/artist/:artist_id")]
    MusicArtist { artist_id: String },
    #[route("/music/album/:album_id")]
    MusicAlbum { album_id: String },
    #[route("/music/search?:q")]
    MusicSearch { q: String },
    #[route("/music/track/new")]
    MusicTrackNew {},
    #[route("/music/playlist/new")]
    MusicPlaylistNew {},
    #[route("/music/playlist/:naddr")]
    MusicPlaylistDetail { naddr: String },
    #[route("/music/rss/album/:feed_id")]
    MusicRssAlbum { feed_id: u64 },
    #[route("/music/rss/artist?:artist")]
    MusicRssArtist { artist: String },
    #[route("/music/track/:track_id")]
    MusicTrackDetail { track_id: String },
    #[route("/podcast")]
    PodcastHome {},
    #[route("/podcast/trending")]
    PodcastTrending {},
    #[route("/podcast/nostr/:naddr")]
    PodcastNostrDetail { naddr: String },
    #[route("/podcast/rss/:podcast_id")]
    PodcastRssFeedDetail { podcast_id: String },
    #[route("/podcast/nostr/episode/:naddr")]
    PodcastNostrEpisodeDetail { naddr: String },
    #[route("/podcast/rss/episode/:podcast_id/:episode_id")]
    PodcastRssEpisodeDetail { podcast_id: String, episode_id: String },
    #[route("/radio")]
    RadioHome {},
    #[route("/radio/new")]
    RadioStationNew { edit_naddr: Option<String> },
    #[route("/radio/:naddr")]
    RadioStation { naddr: String },
    #[route("/nests")]
    NestsHome {},
    #[route("/nests/new?:naddr")]
    NestCreate { naddr: Option<String> },
    #[route("/nests/servers")]
    NestServers {},
    #[route("/nests/:naddr")]
    NestDetail { naddr: String },
    #[route("/nips")]
    NipsHome {},
    #[route("/nips/new")]
    NipNew {},
    #[route("/nips/:nip_id")]
    NipDetail { nip_id: String },
    #[route("/badges")]
    BadgesHome {},
    #[route("/badges/new")]
    BadgeNew {},
    #[route("/badges/:naddr")]
    BadgeDetail { naddr: String },
    #[route("/packs")]
    PacksHome {},
    #[route("/packs/new")]
    PackNew {},
    #[route("/packs/:naddr")]
    PackDetail { naddr: String },
    #[route("/citations")]
    CitationsHome {},
    #[route("/citations/:naddr")]
    CitationDetail { naddr: String },
    #[route("/code")]
    CodeHome {},
    #[route("/code/new")]
    CodeNew {},
    #[route("/code/stars")]
    CodeStars {},
    #[route("/code/bounties")]
    CodeBounties {},
    #[route("/code/settings")]
    CodeSettings {},
    #[route("/code/issues")]
    CodeGlobalIssues {},
    #[route("/code/pulls")]
    CodeGlobalPulls {},
    #[route("/code/notifications")]
    CodeNotifications {},
    #[route("/code/explore")]
    CodeExplore {},
    #[route("/code/repositories")]
    CodeRepositories {},
    #[route("/code/snippets")]
    CodeSnippets {},
    #[route("/code/snippets/new")]
    CodeSnippetNew {},
    #[route("/code/snippet/:note_id")]
    CodeSnippetDetail { note_id: String },
    #[route("/code/import")]
    CodeImport {},
    #[route("/code/search?:q")]
    CodeSearch { q: String },
    #[route("/code/repo/:naddr")]
    CodeRepo { naddr: String },
    #[route("/code/repo/:naddr/commits")]
    CodeRepoCommits { naddr: String },
    #[route("/code/repo/:naddr/commit/:sha")]
    CodeRepoCommit { naddr: String, sha: String },
    #[route("/code/repo/:naddr/issues")]
    CodeRepoIssues { naddr: String },
    #[route("/code/repo/:naddr/issues/new")]
    CodeIssueNew { naddr: String },
    #[route("/code/repo/:naddr/pulls")]
    CodeRepoPulls { naddr: String },
    #[route("/code/repo/:naddr/pulls/new")]
    CodePullNew { naddr: String },
    #[route("/code/repo/:naddr/settings")]
    CodeRepoSettings { naddr: String },
    #[route("/code/repo/:naddr/insights")]
    CodeRepoInsights { naddr: String },
    #[route("/code/repo/:naddr/projects")]
    CodeRepoProjects { naddr: String },
    #[route("/code/repo/:naddr/blame/:git_ref/:..path")]
    CodeRepoBlame { naddr: String, git_ref: String, path: Vec<String> },
    #[route("/code/repo/:naddr/compare")]
    CodeRepoCompare { naddr: String },
    #[route("/code/repo/:naddr/upload")]
    CodeRepoUpload { naddr: String },
    #[route("/code/repo/:naddr/new-file")]
    CodeRepoNewFile { naddr: String },
    #[route("/code/repo/:naddr/edit/:git_ref/:..path")]
    CodeRepoEditFile { naddr: String, git_ref: String, path: Vec<String> },
    #[route("/code/repo/:naddr/architecture")]
    CodeRepoArchitecture { naddr: String },
    #[route("/code/repo/:naddr/releases")]
    CodeRepoReleases { naddr: String },
    #[route("/code/repo/:naddr/discussions")]
    CodeRepoDiscussions { naddr: String },
    #[route("/code/repo/:naddr/discussions/new")]
    CodeDiscussionNew { naddr: String },
    #[route("/code/repo/:naddr/tree/:git_ref/:..path")]
    CodeRepoTree { naddr: String, git_ref: String, path: Vec<String> },
    #[route("/code/repo/:naddr/blob/:git_ref/:..path")]
    CodeRepoBlob { naddr: String, git_ref: String, path: Vec<String> },
    #[route("/code/issue/:note_id")]
    CodeIssueDetail { note_id: String },
    #[route("/code/pull/:note_id")]
    CodePullDetail { note_id: String },
    #[route("/code/discussion/:note_id")]
    CodeDiscussionDetail { note_id: String },
    #[route("/code/profile/:pubkey")]
    CodeUserProfile { pubkey: String },
    #[route("/code/pages")]
    CodePages {},
    #[route("/code/repo/:naddr/pages")]
    CodeRepoPages { naddr: String },
    #[redirect("/p2p", || Route::MostroHome {})]
    #[route("/mostro")]
    MostroHome {},
    #[redirect("/p2p/order/:naddr", |naddr: String| Route::MostroOrderDetail { naddr })]
    #[route("/mostro/order/:naddr")]
    MostroOrderDetail { naddr: String },
    #[redirect("/p2p/trade/:order_id", |order_id: String| Route::MostroTradeDetail { order_id })]
    #[route("/mostro/trade/:order_id")]
    MostroTradeDetail { order_id: String },
    #[redirect("/p2p/create", || Route::MostroCreateOrder {})]
    #[route("/mostro/create")]
    MostroCreateOrder {},
    #[redirect("/p2p/trades", || Route::MostroMyTrades {})]
    #[route("/mostro/trades")]
    MostroMyTrades {},
    #[redirect("/p2p/notifications", || Route::MostroNotifications {})]
    #[route("/mostro/notifications")]
    MostroNotifications {},
    #[redirect("/p2p/admin/disputes", || Route::MostroAdminDisputes {})]
    #[route("/mostro/admin/disputes")]
    MostroAdminDisputes {},
    #[redirect("/p2p/admin/solvers", || Route::MostroAdminSolvers {})]
    #[route("/mostro/admin/solvers")]
    MostroAdminSolvers {},
    #[redirect("/p2p/admin/dispute/:dispute_id", |dispute_id: String| Route::MostroAdminDisputeDetail { dispute_id })]
    #[route("/mostro/admin/dispute/:dispute_id")]
    MostroAdminDisputeDetail { dispute_id: String },
    #[route("/chats")]
    Chats {},
    #[route("/chats/new")]
    ChatNew {},
    #[route("/chats/:channel_id")]
    ChatDetail { channel_id: String },
    #[route("/communities")]
    Communities {},
    #[route("/communities/new")]
    CommunityNew {},
    #[route("/community/:naddr")]
    CommunityPage { naddr: String },
    #[route("/groups")]
    Groups {},
    #[route("/group/:encoded_relay/:group_id")]
    GroupDetail { encoded_relay: String, group_id: String },
    #[route("/topics")]
    TopicsHome {},
    #[route("/topics/popular")]
    TopicsPopular {},
    #[route("/topics/browse")]
    TopicsBrowse {},
    #[route("/topics/new")]
    TopicNewPost {},
    #[route("/topics/create")]
    TopicCreate {},
    #[route("/topics/search")]
    TopicSearch {},
    #[route("/topics/discover")]
    TopicDiscover {},
    #[route("/topics/t/:topic")]
    TopicFeed { topic: String },
    #[route("/topics/t/:topic/post/:post_id")]
    TopicPostDetail { topic: String, post_id: String },
    #[route("/recipes")]
    RecipesHome {},
    #[route("/recipes/all")]
    RecipesAll {},
    #[route("/recipes/new")]
    RecipeNew {},
    #[route("/recipes/fork/:naddr")]
    RecipeFork { naddr: String },
    #[route("/recipes/tag/:tag")]
    RecipesByTag { tag: String },
    #[route("/recipes/chef/:npub")]
    RecipeChef { npub: String },
    #[route("/recipes/:naddr")]
    RecipeDetail { naddr: String },
    #[route("/pinboards")]
    PinBoardsHome {},
    #[route("/pinboards/new")]
    PinBoardNew {},
    #[route("/pinboards/pin/new")]
    PinNew {},
    #[route("/pinboards/pins")]
    UserPins {},
    #[route("/pinboards/:naddr")]
    PinBoardDetail { naddr: String },
    #[route("/pinboards/:naddr/edit")]
    PinBoardEdit { naddr: String },
    #[route("/wiki")]
    WikiHome {},
    #[route("/wiki/new")]
    WikiNew {},
    #[route("/wiki/:npub/:identifier")]
    WikiDetail { npub: String, identifier: String },
    #[route("/wiki/:slug")]
    WikiSlug { slug: String },
    #[route("/wiki/author/:pubkey")]
    WikiAuthor { pubkey: String },
    #[route("/publications")]
    PublicationsHome {},
    #[route("/publications/new")]
    PublicationNew {},
    #[route("/publications/search?:query")]
    PublicationSearch { query: String },
    #[route("/publications/:naddr")]
    PublicationDetail { naddr: String },
    #[route("/events")]
    Events {},
    #[route("/calendar/:naddr?:from")]
    CalendarEventDetail { naddr: String, from: Option<String> },
    #[route("/calendar")]
    Calendar {},
    #[route("/calendar/new?:edit_naddr")]
    CalendarEventNew { edit_naddr: Option<String> },
    #[route("/marketplace")]
    ShopHome {},
    #[route("/marketplace/product/:naddr")]
    ShopProductDetail { naddr: String },
    #[route("/marketplace/product/new")]
    ShopProductNew {},
    #[route("/marketplace/product/edit/:naddr")]
    ShopProductEdit { naddr: String },
    #[route("/marketplace/cart")]
    ShopCart {},
    #[route("/marketplace/checkout")]
    ShopCheckout {},
    #[route("/marketplace/orders")]
    ShopOrders {},
    #[route("/marketplace/merchant")]
    ShopMerchant {},
    #[route("/marketplace/merchant/orders")]
    ShopMerchantOrders {},
    #[route("/marketplace/collection/:naddr")]
    ShopCollection { naddr: String },
    #[route("/marketplace/collection/new")]
    ShopCollectionNew {},
    #[route("/marketplace/shipping/new")]
    ShopShippingNew {},
    #[route("/marketplace/search?:q")]
    ShopSearch { q: String },
    #[route("/notifications")]
    Notifications {},
    #[route("/pending")]
    PublishQueue {},
    #[route("/bookmarks")]
    Bookmarks {},
    #[route("/dms")]
    DMs {},
    #[route("/photos")]
    Photos {},
    #[route("/photos/:photo_id")]
    PhotoDetail { photo_id: String },
    #[route("/voicemessages")]
    VoiceMessages {},
    #[route("/voicemessages/new")]
    VoiceMessageNew {},
    #[route("/voicemessages/:voice_id")]
    VoiceMessageDetail { voice_id: String },
    #[route("/webbookmarks")]
    WebBookmarks {},
    #[route("/polls")]
    Polls {},
    #[route("/polls/new")]
    PollNew {},
    #[route("/polls/:noteid")]
    PollView { noteid: String },
    #[route("/workouts")]
    Workouts {},
    #[route("/workouts/new")]
    WorkoutNew {},
    #[route("/workouts/:note_id")]
    WorkoutDetail { note_id: String },
    #[cfg(feature = "cashu")]
    #[route("/cashuwallet")]
    CashuWallet {},
    #[route("/notes/new?:quote")]
    NoteNew { quote: Option<String> },
    #[route("/articles/new")]
    ArticleNew {},
    #[route("/photos/new")]
    PhotoNew {},
    #[route("/story/new")]
    StoryNew {},
    #[route("/videos/new/landscape")]
    VideoNewLandscape {},
    #[route("/videos/new/portrait")]
    VideoNewPortrait {},
    #[route("/lists")]
    Lists {},
    #[route("/lists/:identifier")]
    ListDetail { identifier: String },
    #[route("/dvm")]
    DVM {},
    #[route("/profile/:pubkey")]
    Profile { pubkey: String },
    #[route("/note/:note_id?:from_voice")]
    Note { note_id: String, from_voice: Option<String> },
    #[route("/t/:tag")]
    Hashtag { tag: String },
    #[route("/id/:identifier")]
    Nip19Handler { identifier: String },
    #[route("/blossom")]
    BlossomPage {},
    #[route("/bible")]
    BibleHome {},
    #[route("/bible/:translation/:book/:chapter")]
    BibleChapter { translation: String, book: String, chapter: u32 },
    #[route("/bible/search")]
    BibleSearch {},
    #[route("/quran")]
    QuranHome {},
    #[route("/quran/search")]
    QuranSearch {},
    #[route("/quran/:surah")]
    QuranSurah { surah: u32 },
    #[route("/highlights")]
    Highlights {},
    #[route("/ai-chat")]
    AIChat {},
    #[route("/settings")]
    Settings {},
    #[route("/settings/ai")]
    SettingsAi {},
    #[route("/settings/blocklist")]
    SettingsBlocklist {},
    #[route("/settings/downloads")]
    SettingsDownloads {},
    #[route("/settings/muted")]
    SettingsMuted {},
    #[redirect("/settings/p2p", || Route::SettingsMostro {})]
    #[route("/settings/mostro")]
    SettingsMostro {},
    #[route("/settings/relays")]
    SettingsRelays {},
    #[route("/relays/explore")]
    RelayExplorer {},
    #[route("/relays/:relay_id")]
    RelayDetail { relay_id: String },
    #[route("/terms")]
    Terms {},
    #[route("/privacy")]
    Privacy {},
    #[route("/cookies")]
    Cookies {},
    #[route("/csae")]
    Csae {},
    #[route("/about")]
    About {},
    #[route("/about/donate")]
    AboutDonate {},
    #[route("/zapgoals")]
    ZapGoalsHome {},
    #[route("/zapgoals/new")]
    ZapGoalsNew {},
    #[route("/weather")]
    WeatherHome {},
    #[route("/weather/search")]
    WeatherSearch {},
    #[route("/weather/day/:date")]
    WeatherDetail { date: String },
    #[route("/places")]
    PlacesHome {},
    #[route("/places/map")]
    PlacesMap {},
    #[route("/deflock")]
    DeflockHome {},
    #[route("/games")]
    GamesHub {},
    #[route("/games/chess")]
    ChessHome {},
    #[route("/games/chess/new")]
    ChessGameNew {},
    #[route("/games/chess/:game_id")]
    ChessGameDetail { game_id: String },
    #[route("/games/chess/pgn/:note_id")]
    ChessPgnViewer { note_id: String },
    #[route("/:address")]
    AddressViewer { address: String },
}

#[cfg_attr(not(feature = "mobile_platform"), allow(dead_code))]
fn note_back_target(current_route: &Route) -> Option<Route> {
    let Route::Note {
        note_id,
        from_voice,
    } = current_route
    else {
        return None;
    };

    let note_context = crate::stores::back_navigation::ACTIVE_NOTE_BACK_CONTEXT.read();
    let note_matches = note_context.note_id.as_deref().is_some_and(|ctx_id| {
        crate::utils::nips::nip19::parse_event_id(ctx_id).map(|p| p.event_id)
            == crate::utils::nips::nip19::parse_event_id(note_id).map(|p| p.event_id)
    });
    if note_matches {
        if let Some(parent_note_id) = note_context.parent_note_ids.last() {
            return Some(Route::AddressViewer {
                address: crate::utils::nips::nip19_urls::note_route_id(parent_note_id, None),
            });
        }

        if note_context.is_voice_note {
            return Some(Route::VoiceMessages {});
        }
    }

    if from_voice.as_deref() == Some("true") {
        Some(Route::VoiceMessages {})
    } else {
        Some(Route::Home {
            list: String::new(),
        })
    }
}

/// Returns true if `address` is a NIP-19 naddr encoding a kind 30312
/// (NIP-53 Meeting Space / Nests room). [`Route::fallback_route`] uses it
/// to send Back to Nests when a room is viewed through `/:address`.
fn is_nest_naddr(address: &str) -> bool {
    crate::utils::nips::nip19::parse_naddr(address)
        .ok()
        .map(|p| p.kind == 30312)
        .unwrap_or(false)
}

/// The part of the app a route belongs to: the unit the layout, the sidebar
/// and the system back button treat as one place. Every route is in exactly
/// one — [`Route::section`] matches every variant and has no rest arm, so a
/// route cannot be added without being placed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    /// The home feed, and the pages that open over it: search, a profile, a
    /// note, the legal pages.
    Home,
    /// Explore, with the two map pages.
    Explore,
    Trending,
    Articles,
    Videos,
    /// Live streams.
    VideosLive,
    Music,
    Podcast,
    Radio,
    Nests,
    Nips,
    Badges,
    Packs,
    Citations,
    Code,
    /// The peer-to-peer exchange.
    Mostro,
    Chats,
    Communities,
    Groups,
    Topics,
    Recipes,
    PinBoards,
    Wiki,
    Publications,
    Events,
    Calendar,
    Shop,
    /// Pages with nothing under them.
    Standalone,
    DMs,
    Photos,
    VoiceMessages,
    Polls,
    Workouts,
    /// The Cashu wallet. Without the wallet feature no route is in it.
    #[cfg_attr(not(feature = "cashu"), allow(dead_code))]
    Wallet,
    Lists,
    Blossom,
    Bible,
    Quran,
    Settings,
    /// The relay pages under settings.
    Relays,
    /// The donate page and the zap goals.
    ZapGoals,
    Weather,
    Games,
    /// The chess rooms, under games.
    Chess,
}

impl Section {
    /// Whether a page in this section takes the full width of the layout,
    /// with no discovery column beside it.
    pub fn is_wide(self) -> bool {
        matches!(
            self,
            Self::DMs
                | Self::Videos
                | Self::VideosLive
                | Self::Wallet
                | Self::Music
                | Self::Podcast
                | Self::Radio
                | Self::Nips
                | Self::Badges
                | Self::Packs
                | Self::Code
                | Self::Mostro
                | Self::Chats
                | Self::Communities
                | Self::Groups
                | Self::Events
                | Self::Calendar
                | Self::Recipes
                | Self::PinBoards
                | Self::Wiki
                | Self::Publications
                | Self::Shop
                | Self::Blossom
                | Self::Bible
                | Self::Quran
                | Self::Weather
                | Self::Topics
                | Self::ZapGoals
        )
    }
}

impl Route {
    /// The section a route belongs to.
    pub fn section(&self) -> Section {
        match self {
        Route::Home { .. } | Route::Search { .. } | Route::NoteNew { .. } | Route::Profile { .. }
            | Route::Note { .. } | Route::Hashtag { .. } | Route::Nip19Handler { .. }
            | Route::Terms { .. } | Route::Privacy { .. } | Route::Cookies { .. } | Route::Csae { .. }
            | Route::About { .. } | Route::Welcome { .. } | Route::AddressViewer { .. } => Section::Home,
        Route::Explore { .. } | Route::PlacesHome { .. } | Route::PlacesMap { .. }
            | Route::DeflockHome { .. } => Section::Explore,
        Route::Trending { .. } => Section::Trending,
        Route::Articles { .. } | Route::ArticleDetail { .. } | Route::ArticleNew { .. } => Section::Articles,
        Route::Videos { .. } | Route::VideosVerts { .. } | Route::VideoDetail { .. }
            | Route::VideoNewLandscape { .. } | Route::VideoNewPortrait { .. } => Section::Videos,
        Route::VideosLive { .. } | Route::VideosLiveTag { .. } | Route::LiveStreamNew { .. }
            | Route::LiveStreamDetail { .. } => Section::VideosLive,
        Route::MusicHome { .. } | Route::MusicTracks { .. } | Route::MusicAlbums { .. }
            | Route::MusicArtists { .. } | Route::MusicPlaylists { .. } | Route::MusicRadio { .. }
            | Route::MusicLeaderboard { .. } | Route::MusicArtist { .. } | Route::MusicAlbum { .. }
            | Route::MusicSearch { .. } | Route::MusicTrackNew { .. }
            | Route::MusicPlaylistNew { .. } | Route::MusicPlaylistDetail { .. }
            | Route::MusicRssAlbum { .. } | Route::MusicRssArtist { .. }
            | Route::MusicTrackDetail { .. } => Section::Music,
        Route::PodcastHome { .. } | Route::PodcastTrending { .. } | Route::PodcastNostrDetail { .. }
            | Route::PodcastRssFeedDetail { .. } | Route::PodcastNostrEpisodeDetail { .. }
            | Route::PodcastRssEpisodeDetail { .. } => Section::Podcast,
        Route::RadioHome { .. } | Route::RadioStationNew { .. } | Route::RadioStation { .. } => Section::Radio,
        Route::NestsHome { .. } | Route::NestCreate { .. } | Route::NestServers { .. }
            | Route::NestDetail { .. } => Section::Nests,
        Route::NipsHome { .. } | Route::NipNew { .. } | Route::NipDetail { .. } => Section::Nips,
        Route::BadgesHome { .. } | Route::BadgeNew { .. } | Route::BadgeDetail { .. } => Section::Badges,
        Route::PacksHome { .. } | Route::PackNew { .. } | Route::PackDetail { .. } => Section::Packs,
        Route::CitationsHome { .. } | Route::CitationDetail { .. } => Section::Citations,
        Route::CodeHome { .. } | Route::CodeNew { .. } | Route::CodeStars { .. }
            | Route::CodeBounties { .. } | Route::CodeSettings { .. }
            | Route::CodeGlobalIssues { .. } | Route::CodeGlobalPulls { .. }
            | Route::CodeNotifications { .. } | Route::CodeExplore { .. }
            | Route::CodeRepositories { .. } | Route::CodeSnippets { .. }
            | Route::CodeSnippetNew { .. } | Route::CodeSnippetDetail { .. }
            | Route::CodeImport { .. } | Route::CodeSearch { .. } | Route::CodeRepo { .. }
            | Route::CodeRepoCommits { .. } | Route::CodeRepoCommit { .. }
            | Route::CodeRepoIssues { .. } | Route::CodeIssueNew { .. } | Route::CodeRepoPulls { .. }
            | Route::CodePullNew { .. } | Route::CodeRepoSettings { .. }
            | Route::CodeRepoInsights { .. } | Route::CodeRepoProjects { .. }
            | Route::CodeRepoBlame { .. } | Route::CodeRepoCompare { .. }
            | Route::CodeRepoUpload { .. } | Route::CodeRepoNewFile { .. }
            | Route::CodeRepoEditFile { .. } | Route::CodeRepoArchitecture { .. }
            | Route::CodeRepoReleases { .. } | Route::CodeRepoDiscussions { .. }
            | Route::CodeDiscussionNew { .. } | Route::CodeRepoTree { .. }
            | Route::CodeRepoBlob { .. } | Route::CodeIssueDetail { .. }
            | Route::CodePullDetail { .. } | Route::CodeDiscussionDetail { .. }
            | Route::CodeUserProfile { .. } | Route::CodePages { .. } | Route::CodeRepoPages { .. } => Section::Code,
        Route::MostroHome { .. } | Route::MostroOrderDetail { .. } | Route::MostroTradeDetail { .. }
            | Route::MostroCreateOrder { .. } | Route::MostroMyTrades { .. }
            | Route::MostroNotifications { .. } | Route::MostroAdminDisputes { .. }
            | Route::MostroAdminSolvers { .. } | Route::MostroAdminDisputeDetail { .. } => Section::Mostro,
        Route::Chats { .. } | Route::ChatNew { .. } | Route::ChatDetail { .. } => Section::Chats,
        Route::Communities { .. } | Route::CommunityNew { .. } | Route::CommunityPage { .. } => Section::Communities,
        Route::Groups { .. } | Route::GroupDetail { .. } => Section::Groups,
        Route::TopicsHome { .. } | Route::TopicsPopular { .. } | Route::TopicsBrowse { .. }
            | Route::TopicNewPost { .. } | Route::TopicCreate { .. } | Route::TopicSearch { .. }
            | Route::TopicDiscover { .. } | Route::TopicFeed { .. } | Route::TopicPostDetail { .. } => Section::Topics,
        Route::RecipesHome { .. } | Route::RecipesAll { .. } | Route::RecipeNew { .. }
            | Route::RecipeFork { .. } | Route::RecipesByTag { .. } | Route::RecipeChef { .. }
            | Route::RecipeDetail { .. } => Section::Recipes,
        Route::PinBoardsHome { .. } | Route::PinBoardNew { .. } | Route::PinNew { .. }
            | Route::UserPins { .. } | Route::PinBoardDetail { .. } | Route::PinBoardEdit { .. } => Section::PinBoards,
        Route::WikiHome { .. } | Route::WikiNew { .. } | Route::WikiDetail { .. }
            | Route::WikiSlug { .. } | Route::WikiAuthor { .. } => Section::Wiki,
        Route::PublicationsHome { .. } | Route::PublicationNew { .. }
            | Route::PublicationSearch { .. } | Route::PublicationDetail { .. } => Section::Publications,
        Route::Events { .. } => Section::Events,
        Route::CalendarEventDetail { .. } | Route::Calendar { .. } | Route::CalendarEventNew { .. } => Section::Calendar,
        Route::ShopHome { .. } | Route::ShopProductDetail { .. } | Route::ShopProductNew { .. }
            | Route::ShopProductEdit { .. } | Route::ShopCart { .. } | Route::ShopCheckout { .. }
            | Route::ShopOrders { .. } | Route::ShopMerchant { .. }
            | Route::ShopMerchantOrders { .. } | Route::ShopCollection { .. }
            | Route::ShopCollectionNew { .. } | Route::ShopShippingNew { .. }
            | Route::ShopSearch { .. } => Section::Shop,
        Route::Notifications { .. } | Route::PublishQueue { .. } | Route::Bookmarks { .. }
            | Route::WebBookmarks { .. } | Route::DVM { .. } | Route::Highlights { .. }
            | Route::AIChat { .. } => Section::Standalone,
        Route::DMs { .. } => Section::DMs,
        Route::Photos { .. } | Route::PhotoDetail { .. } | Route::PhotoNew { .. }
            | Route::StoryNew { .. } => Section::Photos,
        Route::VoiceMessages { .. } | Route::VoiceMessageNew { .. }
            | Route::VoiceMessageDetail { .. } => Section::VoiceMessages,
        Route::Polls { .. } | Route::PollNew { .. } | Route::PollView { .. } => Section::Polls,
        Route::Workouts { .. } | Route::WorkoutNew { .. } | Route::WorkoutDetail { .. } => Section::Workouts,
        #[cfg(feature = "cashu")]
        Route::CashuWallet { .. } => Section::Wallet,
        Route::Lists { .. } | Route::ListDetail { .. } => Section::Lists,
        Route::BlossomPage { .. } => Section::Blossom,
        Route::BibleHome { .. } | Route::BibleChapter { .. } | Route::BibleSearch { .. } => Section::Bible,
        Route::QuranHome { .. } | Route::QuranSearch { .. } | Route::QuranSurah { .. } => Section::Quran,
        Route::Settings { .. } | Route::SettingsAi { .. } | Route::SettingsBlocklist { .. }
            | Route::SettingsDownloads { .. } | Route::SettingsMuted { .. }
            | Route::SettingsMostro { .. } | Route::SettingsRelays { .. } => Section::Settings,
        Route::RelayExplorer { .. } | Route::RelayDetail { .. } => Section::Relays,
        Route::AboutDonate { .. } | Route::ZapGoalsHome { .. } | Route::ZapGoalsNew { .. } => Section::ZapGoals,
        Route::WeatherHome { .. } | Route::WeatherSearch { .. } | Route::WeatherDetail { .. } => Section::Weather,
        Route::GamesHub { .. } => Section::Games,
        Route::ChessHome { .. } | Route::ChessGameNew { .. } | Route::ChessGameDetail { .. }
            | Route::ChessPgnViewer { .. } => Section::Chess,
        }
    }

    /// Whether the page takes the full width of the layout. Every wide
    /// section does, and so does a composer, whatever section it is opened
    /// from.
    pub fn is_wide_layout(&self) -> bool {
        matches!(
            self,
            Route::NoteNew { .. }
                | Route::ArticleNew {}
                | Route::PhotoNew {}
                | Route::StoryNew {}
                | Route::VideoNewLandscape {}
                | Route::VideoNewPortrait {}
                | Route::LiveStreamNew {}
        ) || self.section().is_wide()
    }

    /// Where the system back button goes from a page that has no history:
    /// the root of the page's section, or `None` when there is nothing
    /// behind it and the app is left.
    pub fn fallback_route(&self) -> Option<Route> {
        // Pages whose back target is not their section's root.
        match self {
            Route::Home { .. } | Route::Welcome {} => return None,
            Route::Note { .. } => return note_back_target(self),
            // A 30312 naddr viewed through `/:address` is a nest: back goes
            // to Nests. Decode is cheap (a sync bech32 parse). Other kinds
            // are pages over the home feed.
            Route::AddressViewer { address } if is_nest_naddr(address) => {
                return Some(Route::NestsHome {});
            }
            Route::PlacesMap { .. } => return Some(Route::PlacesHome {}),
            // Tabs that stand level with the root of their section.
            Route::MusicRadio {} | Route::MusicLeaderboard {} => return None,
            Route::AboutDonate {} | Route::ZapGoalsHome {} => return Some(Route::About {}),
            Route::ChessHome {} => return Some(Route::GamesHub {}),
            _ => {}
        }
        let root = match self.section() {
            Section::Home => Route::Home {
                list: String::new(),
            },
            Section::Explore => Route::Explore {},
            Section::Articles => Route::Articles {},
            Section::Videos => Route::Videos {},
            Section::VideosLive => Route::VideosLive {},
            Section::Music => Route::MusicHome {},
            Section::Podcast => Route::PodcastHome {},
            Section::Radio => Route::RadioHome {},
            Section::Nests => Route::NestsHome {},
            Section::Nips => Route::NipsHome {},
            Section::Badges => Route::BadgesHome {},
            Section::Packs => Route::PacksHome {},
            Section::Citations => Route::CitationsHome {},
            Section::Code => Route::CodeHome {},
            Section::Mostro => Route::MostroHome {},
            Section::Chats => Route::Chats {},
            Section::Communities => Route::Communities {},
            Section::Groups => Route::Groups {},
            Section::Topics => Route::TopicsHome {},
            Section::Recipes => Route::RecipesHome {},
            Section::PinBoards => Route::PinBoardsHome {},
            Section::Wiki => Route::WikiHome {},
            Section::Publications => Route::PublicationsHome {},
            Section::Calendar => Route::Calendar {},
            Section::Shop => Route::ShopHome {},
            Section::Photos => Route::Photos {},
            Section::VoiceMessages => Route::VoiceMessages {},
            Section::Polls => Route::Polls {},
            Section::Workouts => Route::Workouts {},
            Section::Lists => Route::Lists {},
            Section::Bible => Route::BibleHome {},
            Section::Quran => Route::QuranHome {},
            Section::Settings => Route::Settings {},
            Section::Relays => Route::SettingsRelays {},
            Section::ZapGoals => Route::ZapGoalsHome {},
            Section::Weather => Route::WeatherHome {},
            Section::Chess => Route::ChessHome {},
            // Pages that are their whole section: nothing is behind them.
            Section::Trending
            | Section::Events
            | Section::Standalone
            | Section::DMs
            | Section::Wallet
            | Section::Blossom
            | Section::Games => return None,
        };
        (root != *self).then_some(root)
    }
}

#[cfg_attr(not(feature = "mobile_platform"), allow(dead_code))]
fn handle_android_back(navigator: dioxus::router::Navigator, current_route: &Route) {
    if crate::stores::back_navigation::close_topmost_mobile_overlay() {
        return;
    }

    if navigator.can_go_back() {
        navigator.go_back();
        return;
    }

    if let Some(target) = current_route.fallback_route() {
        let _ = navigator.replace(target);
    } else {
        #[cfg(feature = "mobile_platform")]
        {
            if let Err(error) = crate::platform::mobile::finish_app() {
                log::error!("Failed to finish Android activity: {}", error);
            }
        }
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_dioxus_main_MainActivity_handleAndroidBackPressed(
    _env: jni::JNIEnv,
    _class: jni::objects::JClass,
) {
    crate::stores::back_navigation::request_android_back_from_platform();
}

/// Zero-DOM background watchers extracted out of [`Layout`] so bumps to
/// `PROFILE_QUEUE_VERSION`, `CREATION_LEDGER_VERSION`, `MOSTRO_KEYS_VERSION`,
/// or Mostro restore state never re-render the app shell or `<Outlet />`.
#[component]
fn LayoutBackgroundWatchers() -> Element {
    // Drain PROFILE_REQUEST_QUEUE via a single Notify-driven coalescing task
    // gated directly on `wait_until_coalescers_active()` (no double-debouncing,
    // zero component re-renders, zero stacked timers).
    let _profile_drain_task = use_future(|| async move {
        loop {
            crate::stores::profiles::PROFILE_QUEUE_NOTIFY.notified().await;
            crate::stores::subscription_coordinator::wait_until_coalescers_active().await;
            crate::platform::timer::sleep_ms(150).await;
            crate::stores::profiles::drain_profile_queue().await;
        }
    });

    // Drain off-runtime ingested events from NotificationDispatcher / publish_queue
    // into the central GlobalEntityStore graph (`NOTES`, `ADDRESSABLES`, `PROFILES`, `WOT`)
    // and relay coverage provenance.
    let _event_ingest_task = use_future(|| async move {
        loop {
            crate::stores::event_cache::INGEST_NOTIFY.notified().await;
            // Brief 16ms coalesce so backfill bursts batch cleanly on the UI thread.
            crate::platform::timer::sleep_ms(16).await;
            crate::stores::event_cache::drain_ingested_events();
        }
    });

    // Screen-scoped SubscriptionCoordinator coalescer for quoted/referenced
    // events plus lifecycle-aware visibility watcher (pauses coalescers after
    // 30s in background).
    let _coord_event_refs = use_future(crate::stores::subscription_coordinator::run_event_ref_finder_loop);
    let _visibility_watcher = use_future(|| async move {
        let mut eval = document::eval(
            r#"
            (function() {
              if (window.__nbVisibilityCleanup) window.__nbVisibilityCleanup();
              function sendState() {
                dioxus.send(document.hidden === true);
              }
              document.addEventListener('visibilitychange', sendState);
              sendState();
              return new Promise((resolve) => {
                window.__nbVisibilityCleanup = () => {
                  document.removeEventListener('visibilitychange', sendState);
                  delete window.__nbVisibilityCleanup;
                  resolve();
                };
              });
            })();
            "#,
        );
        while let Ok(hidden) = eval.recv::<bool>().await {
            crate::stores::subscription_coordinator::set_app_visibility(hidden);
        }
    });

    // Global Mostro session subscription across all routes.
    crate::hooks::use_mostro_session::use_mostro_session();

    // Persist Mostro creation ledger to the unified NIP-78 p2p blob.
    {
        let ledger_version =
            *crate::stores::mostro::creation_ledger::CREATION_LEDGER_VERSION.read();
        use_effect(use_reactive(
            &ledger_version,
            move |version| {
                spawn(async move {
                    let state = crate::stores::user_prefs::MOSTRO_PREFS_LOAD_STATE
                        .read()
                        .clone();
                    if !crate::stores::user_prefs::sidecar::version_watcher_allowed(
                        version,
                        crate::stores::auth_store::is_authenticated(),
                        &state,
                        "creation ledger → p2p blob",
                    ) {
                        return;
                    }
                    let _ =
                        crate::stores::user_prefs::sidecar::enqueue_mostro_from_signals().await;
                });
            },
        ));
    }

    // Back up Mostro mnemonic to the main NIP-78 encrypted blob when keys change.
    {
        let keys_version = *crate::stores::mostro::keys::MOSTRO_KEYS_VERSION.read();
        use_effect(use_reactive(
            &keys_version,
            move |version| {
                spawn(async move {
                    let state =
                        crate::stores::user_prefs::USER_PREFS_STATE.read().clone();
                    if !crate::stores::user_prefs::sidecar::version_watcher_allowed(
                        version,
                        crate::stores::auth_store::is_authenticated(),
                        &state,
                        "Mostro keys → main blob",
                    ) {
                        return;
                    }
                    let _ =
                        crate::stores::user_prefs::sidecar::enqueue_main_from_signals().await;
                });
            },
        ));
    }

    // Navigate when the user taps an Android local notification (cold start or onNewIntent).
    #[cfg(feature = "mobile_platform")]
    {
        let nav = use_navigator();
        let _android_notif_nav = use_future(move || {
            let nav = nav;
            async move {
                let mut rx = crate::platform::android_connectivity::subscribe_notification_route();
                if let Some(route) =
                    crate::platform::android_connectivity::take_pending_notification_route()
                {
                    nav.push(route);
                }
                while rx.changed().await.is_ok() {
                    if let Some(route) = rx.borrow().clone() {
                        nav.push(route);
                    }
                }
            }
        });
    }

    // Publish due NIP-37 scheduled posts every 30s while authenticated & online.
    let _scheduled_posts_loop = use_future(move || async move {
        loop {
            crate::platform::timer::sleep(std::time::Duration::from_secs(30)).await;
            if *crate::stores::ui::online_status::ONLINE_STATUS.peek() {
                crate::stores::content::scheduled_posts::publish_due_scheduled_posts().await;
            }
        }
    });

    let _mostro_restore = use_future(move || async move {
        use crate::stores::mostro::restore::RestoreStage;
        let mut done = false;
        let mut failed_attempts = 0u32;
        loop {
            crate::platform::timer::sleep(std::time::Duration::from_secs(3)).await;
            if done {
                break;
            }
            if !*crate::stores::nostr_client::CLIENT_INITIALIZED.peek() {
                continue;
            }
            if crate::stores::mostro::try_get().is_none() {
                continue;
            }
            if crate::stores::mostro::try_get_node_config().is_none() {
                continue;
            }
            let stage = crate::stores::mostro::restore::RESTORE_STATE.peek().stage;
            match stage {
                RestoreStage::Done => {
                    done = true;
                }
                RestoreStage::Idle => {
                    let relays_ready = crate::stores::relay::wait_for_user_relays(
                        std::time::Duration::from_secs(10),
                        "mostro_restore",
                    )
                    .await;
                    if !relays_ready {
                        continue;
                    }
                    if let Err(e) = crate::stores::mostro::request_restore().await {
                        log::warn!("Mostro restore failed: {e}");
                        let _ = crate::stores::mostro::restore::request_last_trade_index().await;
                    }
                }
                RestoreStage::Failed => {
                    failed_attempts = failed_attempts.saturating_add(1);
                    let backoff_secs = std::cmp::min(
                        15u64.saturating_mul(2u64.saturating_pow(
                            failed_attempts.saturating_sub(1).min(5),
                        )),
                        300,
                    );
                    log::warn!(
                        "Mostro restore Failed (attempt {}); auto-retrying in {backoff_secs}s",
                        failed_attempts
                    );
                    crate::platform::timer::sleep(std::time::Duration::from_secs(backoff_secs))
                        .await;
                    {
                        let mut s = crate::stores::mostro::restore::RESTORE_STATE.write();
                        s.stage = RestoreStage::Idle;
                        s.last_error = None;
                        s.started_at = 0;
                    }
                }
                _ => {}
            }
        }
    });

    // Warm the local 2-hop WoT + follow-authored NIP-56 report index from the
    // local DB whenever the user signs in and their relay lists are ready.
    use_effect(move || {
        let is_auth = crate::stores::auth_store::AUTH_STATE.read().is_authenticated;
        let relays_ready = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        if is_auth && relays_ready {
            spawn(async move {
                crate::stores::social::wot_store::refresh_local_wot_from_db().await;
            });
        }
    });

    // Always-on DM & Marmot Welcome background watcher:
    // connects DM inbox relays once authenticated, loads persisted read cursors,
    // runs an initial DM sync if none has completed yet, and maintains a single
    // non-churning live subscription for NIP-59 gift wraps (NIP-17 DMs + Marmot
    // kind-444 Welcomes) and legacy NIP-04 DMs so unread badges and OS alerts
    // work across every route.
    let mut bg_dm_relays: Signal<Vec<String>> = use_signal(Vec::new);
    use_effect(use_reactive(
        (
            &*crate::stores::nostr_client::CLIENT_INITIALIZED.read(),
            &crate::stores::auth_store::AUTH_STATE.read().is_authenticated,
            &*crate::stores::relay::USER_RELAYS_APPLIED.read(),
        ),
        move |(client_init, is_auth, relays_ready)| {
            if !client_init || !is_auth {
                bg_dm_relays.set(Vec::new());
                return;
            }
            if !relays_ready {
                return;
            }
            spawn(async move {
                if let Some(pk) = crate::stores::auth_store::get_pubkey() {
                    crate::stores::dms::load_read_state(&pk);
                }
                if let Err(e) = crate::stores::social::marmot_store::ensure_initialized_async().await {
                    log::debug!("Background MLS vault init skipped/failed: {e}");
                }
                let Some(client) = crate::stores::nostr_client::get_client() else {
                    return;
                };
                let urls = crate::stores::relay::specialty::ensure_dm_relays_connected(&client).await;
                if !urls.is_empty() {
                    bg_dm_relays.set(urls);
                    if !crate::stores::dms::has_synced()
                        && let Err(e) = crate::stores::dms::init_dms().await {
                            log::debug!("Background initial DM sync skipped/failed: {e}");
                        }
                }
                if !crate::stores::social::marmot_store::MARMOT_GROUPS.peek().is_empty() {
                    let _ = crate::stores::social::marmot_store::sync_welcomes_and_messages().await;
                }
            });
        },
    ));

    // Pinned once per layout mount so incoming events never mutate the filter
    // and tear down the live subscription.
    let dm_live_two_days_ago = use_hook(|| {
        nostr::types::time::Timestamp::now() - std::time::Duration::from_secs(2 * 24 * 60 * 60)
    });
    let dm_live_mount_now = use_hook(nostr::types::time::Timestamp::now);
    let dm_our_pk = if crate::stores::auth_store::AUTH_STATE.read().is_authenticated {
        crate::stores::nostr_client::get_cached_pubkey().ok()
    } else {
        None
    };
    let (bg_dm_filter_a, bg_dm_filter_b) = match dm_our_pk {
        Some(our_pk) => (
            Some(
                nostr::filter::Filter::new()
                    .kinds([
                        nostr::event::Kind::GiftWrap,
                        nostr::event::Kind::EncryptedDirectMessage,
                    ])
                    .pubkey(our_pk)
                    .since(dm_live_two_days_ago),
            ),
            Some(
                nostr::filter::Filter::new()
                    .kind(nostr::event::Kind::EncryptedDirectMessage)
                    .author(our_pk)
                    .since(dm_live_mount_now),
            ),
        ),
        None => (None, None),
    };
    let bg_dm_urls = bg_dm_relays.read().clone();
    crate::hooks::use_relay_subscription_to_holder(
        "dms:live",
        bg_dm_filter_a,
        None,
        bg_dm_urls.clone(),
        move |event: &nostr::event::Event| {
            let event = event.clone();
            spawn(async move {
                let Some(client) = crate::stores::nostr_client::get_client() else {
                    return;
                };
                let Ok(our_pk) = crate::stores::nostr_client::get_cached_pubkey() else {
                    return;
                };
                crate::stores::dms::handle_live_dm_event(event, our_pk.to_hex(), client).await;
            });
        },
    );
    crate::hooks::use_relay_subscription_to_holder(
        "dms:live",
        bg_dm_filter_b,
        None,
        bg_dm_urls,
        move |event: &nostr::event::Event| {
            let event = event.clone();
            spawn(async move {
                let Some(client) = crate::stores::nostr_client::get_client() else {
                    return;
                };
                let Ok(our_pk) = crate::stores::nostr_client::get_cached_pubkey() else {
                    return;
                };
                crate::stores::dms::handle_live_dm_event(event, our_pk.to_hex(), client).await;
            });
        },
    );

    // Always-on live Marmot MLS `kind 445` subscription across all joined groups'
    // `0x8004` relays, using a mount-pinned `since` cursor so incoming messages
    // never tear down or churn the subscription.
    let mls_live_since = use_hook(|| {
        nostr::types::time::Timestamp::now() - std::time::Duration::from_secs(24 * 60 * 60)
    });
    let (bg_mls_h_tags, bg_mls_relays) = if dm_our_pk.is_some() {
        crate::stores::social::marmot_store::active_subscription_targets()
    } else {
        (Vec::new(), Vec::new())
    };
    let bg_mls_filter = if dm_our_pk.is_some() && !bg_mls_h_tags.is_empty() {
        Some(
            nostr::filter::Filter::new()
                .kind(nostr::event::Kind::Custom(
                    nostrblue_marmot::marmot::KIND_GROUP_MESSAGE,
                ))
                .custom_tags(
                    nostr::filter::SingleLetterTag::from_char('h').expect("h is ASCII"),
                    bg_mls_h_tags,
                )
                .since(mls_live_since),
        )
    } else {
        None
    };
    crate::hooks::use_relay_subscription_to(
        bg_mls_filter,
        None,
        bg_mls_relays,
        move |event: &nostr::event::Event| {
            crate::stores::social::marmot_store::process_live_group_event(event.clone());
        },
    );

    rsx! {}
}

#[component]
fn Layout() -> Element {
    use crate::stores::{
        auth_store, back_navigation, music_player::{MusicPlayerStateStoreExt, MUSIC_PLAYER, PlayerViewMode},
    };
    let auth = auth_store::AUTH_STATE.read();
    let mut sidebar_open = back_navigation::MOBILE_SIDEBAR_OPEN.signal();
    let mut sidebar_page = back_navigation::MOBILE_SIDEBAR_PAGE.signal();
    let sidebar_items_guard = crate::stores::sidebar_store::SIDEBAR_ITEMS.read();
    let sidebar_slot_count = *crate::stores::sidebar_store::SIDEBAR_SLOT_COUNT.read();
    let _sidebar_state = crate::stores::sidebar_store::SIDEBAR_STATE.read();
    let sidebar_visible = crate::stores::sidebar_store::compute_visible_items(
        &sidebar_items_guard,
        auth.is_authenticated,
    );
    let sidebar_total_pages = crate::stores::sidebar_store::compute_total_pages(
        sidebar_visible.len(),
        sidebar_slot_count,
    );
    // `sidebar_total_pages` is a render-time value: the component re-renders
    // when the item list, slot count or auth state change (all read tracked
    // above), but an effect only re-runs when a signal it READS changes —
    // so a plain capture would leave the clamp keyed on `sidebar_page`
    // alone. `use_reactive` turns the page count into a tracked dependency,
    // and the clamp now also fires when the page count shrinks.
    use_effect(use_reactive(
        &sidebar_total_pages,
        move |total_pages: usize| {
            let max_page = total_pages.saturating_sub(1);
            if *sidebar_page.read() > max_page {
                *sidebar_page.write() = max_page;
            }
        },
    ));

    let mut radial_menu_open = back_navigation::RADIAL_MENU_OPEN.signal();
    let mut sidebar_customizer_open = back_navigation::SIDEBAR_CUSTOMIZER_OPEN.signal();
    let mut mobile_search_open = back_navigation::MOBILE_SEARCH_OPEN.signal();
    #[allow(unused_mut, unused_variables)]
    let mut android_back_nonce = use_signal(|| 0u64);
    #[allow(unused_mut, unused_variables)]
    let mut last_handled_android_back_nonce = use_signal(|| 0u64);
    let current_route = use_route::<Route>();
    let navigator = navigator();
    let mut previous_route_key: Signal<Option<String>> = use_signal(|| None);
    // One route-keyed effect does both halves of scroll restoration, in
    // order, on every navigation:
    //   1. save the scroll position of the route being left (`prev_key`),
    //   2. apply the saved position of the route being entered (0 on a
    //      forward navigation),
    //   3. record the entered route as the new "previous" key.
    // The key is derived from `use_route` at render time (that read is what
    // re-renders `Layout` on navigation) and fed through `use_reactive` so
    // the effect re-runs whenever the route changes. `previous_route_key` is
    // read UNTRACKED (`peek`): a tracked read would subscribe the effect to
    // the signal it writes in step 3 and spin. Previously this was two
    // effects — the writer had no tracked dependency at all, so after the
    // first mount neither half ran on navigation.
    let current_route_key = format!("{:?}", current_route);
    use_effect(use_reactive(
        &current_route_key,
        move |route_key: String| {
            let prev_key = (*previous_route_key.peek()).clone();
            previous_route_key.set(Some(route_key.clone()));
            spawn(async move {
                if let Some(pk) = prev_key {
                    let y = crate::stores::ui::scroll_restore::get_tracked_scroll_y().await;
                    if y > 0.0 {
                        crate::stores::ui::scroll_restore::save_scroll(&pk, y);
                    }
                }
                if crate::stores::ui::scroll_restore::was_popstate_nav().await {
                    let target =
                        crate::stores::ui::scroll_restore::get_scroll(&route_key).unwrap_or(0.0);
                    *crate::stores::ui::scroll_restore::PENDING_SCROLL_TARGET.write() = Some(target);
                    crate::stores::ui::scroll_restore::set_scroll_y(target).await;
                } else {
                    *crate::stores::ui::scroll_restore::PENDING_SCROLL_TARGET.write() = Some(0.0);
                    crate::stores::ui::scroll_restore::set_scroll_y(0.0).await;
                }
                crate::platform::timer::sleep_ms(100).await;
                crate::stores::ui::scroll_restore::clear_popstate_flag().await;
            });
        },
    ));
    #[cfg(feature = "mobile_platform")]
    let _android_back_poller = use_future(move || async move {
        let mut last_seen = 0;
        loop {
            let latest = back_navigation::platform_android_back_request_count();
            if latest > last_seen {
                last_seen = latest;
                android_back_nonce.set(latest);
            }
            crate::platform::timer::sleep_ms(50).await;
        }
    });
    #[cfg(feature = "mobile_platform")]
    let route_for_android_back = current_route.clone();
    #[cfg(feature = "mobile_platform")]
    use_effect(use_reactive(&*android_back_nonce.read(), move |nonce| {
        if nonce == 0 {
            return;
        }

        if *last_handled_android_back_nonce.read() == nonce {
            return;
        }

        last_handled_android_back_nonce.set(nonce);
        handle_android_back(navigator, &route_for_android_back);
    }));
    let section = current_route.section();
    let is_settings_page = matches!(section, Section::Settings | Section::Relays);
    let is_topics_page = section == Section::Topics;
    // A note opened from a wide page — a repository, a video — stays wide.
    let is_address_wide_page = matches!(current_route, Route::AddressViewer { .. })
        && *crate::stores::ui::back_navigation::ADDRESS_WIDE_MODE.read();
    let is_wide_page = current_route.is_wide_layout() || is_address_wide_page;
    let player_offset = {
        let store = MUSIC_PLAYER.resolve();
        let is_visible = *store.is_visible().read();
        let has_track = store.current_track().read().is_some();
        let view_mode = store.view_mode().cloned();
        if !is_visible || !has_track {
            "0px"
        } else {
            match view_mode {
                PlayerViewMode::Floating => "0px",
                _ => "6rem",
            }
        }
    };
    let active_locale = *crate::stores::ui::i18n::ACTIVE_LOCALE.read();
    use_effect(use_reactive(&active_locale, move |loc| {
        crate::stores::ui::i18n::apply_document_direction(loc);
    }));
    rsx! {
        div {
            dir: "{active_locale.text_dir()}",
            class: "min-h-dynamic-screen bg-background transition-colors",
            style: format!(
                "--persistent-player-offset: {}; --mobile-shell-header-height: calc(var(--safe-area-top) + 57px);",
                player_offset
            ),
            onclick: move |_| {
                if *sidebar_page.read() != 0 {
                    *sidebar_page.write() = 0;
                }
            },
            LayoutBackgroundWatchers {}
            div { class: "flex justify-center max-w-[1600px] mx-auto",
                // Tier 1: Desktop permanent navigation drawer (>= 1024px)
                aside {
                    aria_label: "Primary navigation",
                    class: "w-[275px] shrink-0 border-e border-border sticky top-0 h-screen hidden lg:block bg-background",
                    div { class: "h-full flex flex-col p-4 overflow-y-auto scrollbar-hide",
                        SidebarNav { mobile: false }
                        if auth.is_authenticated {
                            div { class: "relative w-full mt-4",
                                button {
                                    class: "w-full py-6 bg-blue-500 hover:bg-blue-600 text-white font-bold rounded-full transition text-lg flex items-center justify-center gap-2 relative z-50",
                                    onclick: move |_| {
                                        let is_open = *radial_menu_open.read();
                                        *radial_menu_open.write() = !is_open;
                                    },
                                    crate::components::icons::PenSquareIcon { class: "w-6 h-6" }
                                    span { "Post" }
                                }
                                crate::components::RadialMenu {
                                    is_open: *radial_menu_open.read(),
                                    on_close: move |_| *radial_menu_open.write() = false,
                                    on_note_click: move |_| {
                                        *radial_menu_open.write() = false;
                                        navigator.push(Route::NoteNew { quote: None });
                                    },
                                    on_article_click: move |_| {
                                        *radial_menu_open.write() = false;
                                        navigator.push(Route::ArticleNew {});
                                    },
                                    on_photo_click: move |_| {
                                        *radial_menu_open.write() = false;
                                        navigator.push(Route::PhotoNew {});
                                    },
                                    on_video_landscape_click: move |_| {
                                        *radial_menu_open.write() = false;
                                        navigator.push(Route::VideoNewLandscape {});
                                    },
                                    on_video_portrait_click: move |_| {
                                        *radial_menu_open.write() = false;
                                        navigator.push(Route::VideoNewPortrait {});
                                    },
                                    on_voice_click: move |_| {
                                        *radial_menu_open.write() = false;
                                        navigator.push(Route::VoiceMessageNew {});
                                    },
                                    on_poll_click: move |_| {
                                        *radial_menu_open.write() = false;
                                        navigator.push(Route::PollNew {});
                                    },
                                }
                            }
                        }
                    }
                }
                // Tier 2: Tablet compact icon navigation rail (640px..1024px)
                aside {
                    aria_label: "Compact navigation rail",
                    class: "w-[72px] shrink-0 border-e border-border sticky top-0 h-screen hidden sm:flex lg:hidden flex-col items-center py-4 gap-3 bg-background",
                    CompactNavRail {}
                }
                if *sidebar_open.read() {
                    div {
                        class: "fixed inset-0 bg-black/50 z-50 lg:hidden",
                        onclick: move |_| {
                            *sidebar_open.write() = false;
                            *sidebar_page.write() = 0;
                        },
                        aside {
                            class: "w-64 bg-background h-full overflow-y-auto pt-safe-top",
                            onclick: move |e| e.stop_propagation(),
                            div { class: "p-4 space-y-6",
                                SidebarNav { mobile: true }
                            }
                        }
                    }
                }
                // Mobile search slideout
                if *mobile_search_open.read() {
                    crate::components::PanelErrorBoundary { label: "search",
                        crate::components::MobileSearchSlideout {
                            show: *mobile_search_open.read(),
                            on_close: move |_| *mobile_search_open.write() = false,
                        }
                    }
                }
                main {
                    class: match is_wide_page {
                        true => "w-full flex-1 min-w-0 overflow-x-hidden border-e border-border pb-20 sm:pb-safe-player",
                        false => "w-full max-w-[600px] min-w-0 shrink grow border-e border-border pb-20 sm:pb-safe-player",
                    },
                    div { class: "sticky top-0 z-30 bg-background/80 backdrop-blur-sm border-b border-border lg:hidden pt-safe-top",
                        div { class: "flex items-center justify-between p-4",
                            button {
                                class: "p-2 hover:bg-accent rounded-lg",
                                onclick: move |_| *sidebar_open.write() = true,
                                "☰ Menu"
                            }
                            div { class: "text-lg font-bold", "nostr.blue" }
                            div { class: "flex items-center",
                                crate::components::PublishQueueIndicator {}
                                button {
                                    class: "p-2 hover:bg-accent rounded-lg",
                                    onclick: move |_| *mobile_search_open.write() = true,
                                    crate::components::icons::SearchIcon { class: "w-5 h-5".to_string() }
                                }
                            }
                        }
                    }
                    crate::components::OfflineBanner {}
                    crate::components::RelayAuthBanner {}
                    ErrorBoundary {
                        handle_error: |ctx: ErrorContext| rsx! {
                            div { class: "container mx-auto px-4 py-8 max-w-5xl text-center",
                                h2 { class: "text-xl font-semibold mb-2", "Something went wrong" }
                                if let Some(err) = ctx.error() {
                                    p { class: "text-muted-foreground", "{err}" }
                                }
                                button {
                                    class: "mt-4 px-4 py-2 bg-primary text-primary-foreground rounded-lg",
                                    onclick: move |_| ctx.clear_errors(),
                                    "Try again"
                                }
                            }
                        },
                        Outlet::<Route> {}
                    }
                }
                if is_topics_page && !is_settings_page {
                    aside { class: "w-[350px] shrink-0 hidden xl:block",
                        div { class: "flex flex-col gap-4 sticky top-0 pt-4 pb-4 h-screen overflow-hidden px-4 z-0",
                            div { class: "flex-1 overflow-y-auto scrollbar-hide",
                                crate::components::PanelErrorBoundary { label: "topics sidebar",
                                    crate::components::TopicSidebar {
                                        current_topic: match &current_route {
                                            Route::TopicFeed { topic } | Route::TopicPostDetail { topic, .. } => Some(topic.clone()),
                                            _ => None,
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else if !is_wide_page && !is_settings_page {
                    aside { class: "w-[350px] shrink-0 hidden xl:block",
                        div { class: "sticky top-0 z-0 flex h-screen min-h-0 flex-col gap-4 overflow-hidden px-4 pt-4 pb-4",
                            div { class: "shrink-0", crate::components::SearchInput {} }
                            div { class: "min-h-0 flex-1 overflow-hidden",
                                crate::components::PanelErrorBoundary { label: "discovery sidebar",
                                    crate::components::RightDiscoverySidebar {}
                                }
                            }
                            div { class: "text-xs text-muted-foreground flex flex-wrap gap-2 mt-auto shrink-0",
                                Link {
                                    to: Route::Terms {},
                                    class: "hover:underline",
                                    "Terms of Service"
                                }
                                span { "·" }
                                Link {
                                    to: Route::Privacy {},
                                    class: "hover:underline",
                                    "Privacy Policy"
                                }
                                span { "·" }
                                Link {
                                    to: Route::About {},
                                    class: "hover:underline",
                                    "About"
                                }
                                div { class: "w-full mt-1",
                                    "2025 nostr.blue - {env!(\"CARGO_PKG_VERSION\")}"
                                }
                            }
                        }
                    }
                }
            }
            // Tier 3: Phone fixed bottom navigation bar (< 640px)
            MobileBottomBar {}
            crate::components::PanelErrorBoundary { label: "music player",
                crate::components::PersistentMusicPlayer {}
            }
            crate::components::PanelErrorBoundary { label: "music zap dialog",
                crate::components::MusicZapDialog {}
            }
            crate::components::PwaUpdateBanner {}
            crate::components::PanelErrorBoundary { label: "blossom payment",
                crate::components::BlossomPaymentModal {}
            }
            if *sidebar_customizer_open.read() {
                crate::components::PanelErrorBoundary { label: "sidebar customizer",
                    crate::components::SidebarCustomizerModal { on_close: move |_| *sidebar_customizer_open.write() = false }
                }
            }
        }
    }
}

/// Tier 2 tablet navigation rail (`640px..1024px`): compact icon-only column
/// preserving fast access to core destinations + full drawer overflow.
#[component]
fn CompactNavRail() -> Element {
    use crate::stores::{auth_store, back_navigation, notifications as notif_store, sidebar_store::SidebarItem};

    let auth = auth_store::AUTH_STATE.read();
    let notif_count = use_memo(notif_store::get_unread_count);
    let dm_unread = use_memo(crate::stores::dms::total_unread_count);
    let current_route = use_route::<Route>();
    let navigator = navigator();
    let mut sidebar_open = back_navigation::MOBILE_SIDEBAR_OPEN.signal();
    let mut mobile_search_open = back_navigation::MOBILE_SEARCH_OPEN.signal();
    let is_home = matches!(current_route, Route::Home { .. });

    rsx! {
        button {
            r#type: "button",
            title: "Home",
            aria_label: "Home",
            class: "w-11 h-11 bg-blue-500 hover:bg-blue-600 rounded-full flex items-center justify-center text-white font-bold text-lg transition cursor-pointer",
            onclick: move |_| {
                if is_home {
                    spawn(async move {
                        crate::stores::ui::scroll_restore::set_scroll_y(0.0).await;
                    });
                } else {
                    navigator.push(Route::Home { list: String::new() });
                }
            },
            "N"
        }
        Link {
            to: Route::Home { list: String::new() },
            title: "Home",
            aria_label: "Home",
            class: if is_home {
                "p-3 rounded-full bg-accent text-foreground transition"
            } else {
                "p-3 rounded-full text-muted-foreground hover:bg-accent hover:text-foreground transition"
            },
            {render_sidebar_icon(&SidebarItem::Home, "w-6 h-6")}
        }
        button {
            r#type: "button",
            title: "Search",
            aria_label: "Search",
            class: "p-3 rounded-full text-muted-foreground hover:bg-accent hover:text-foreground transition",
            onclick: move |_| mobile_search_open.set(true),
            crate::components::icons::SearchIcon { class: "w-6 h-6".to_string() }
        }
        Link {
            to: Route::Explore {},
            title: "Explore",
            aria_label: "Explore",
            class: if matches!(current_route, Route::Explore {}) {
                "p-3 rounded-full bg-accent text-foreground transition"
            } else {
                "p-3 rounded-full text-muted-foreground hover:bg-accent hover:text-foreground transition"
            },
            {render_sidebar_icon(&SidebarItem::Explore, "w-6 h-6")}
        }
        if auth.is_authenticated {
            Link {
                to: Route::Notifications {},
                title: "Notifications",
                aria_label: "Notifications",
                class: if matches!(current_route, Route::Notifications {}) {
                    "relative p-3 rounded-full bg-accent text-foreground transition"
                } else {
                    "relative p-3 rounded-full text-muted-foreground hover:bg-accent hover:text-foreground transition"
                },
                {render_sidebar_icon(&SidebarItem::Notifications, "w-6 h-6")}
                if *notif_count.read() > 0 {
                    span { class: "absolute top-1.5 right-1.5 min-w-[18px] h-[18px] px-1 rounded-full bg-red-500 text-white text-[10px] font-bold flex items-center justify-center",
                        {
                            let c = *notif_count.read();
                            if c > 99 { "99+".to_string() } else { c.to_string() }
                        }
                    }
                }
            }
            Link {
                to: Route::DMs {},
                title: "Messages",
                aria_label: "Messages",
                class: if matches!(current_route, Route::DMs {}) {
                    "relative p-3 rounded-full bg-accent text-foreground transition"
                } else {
                    "relative p-3 rounded-full text-muted-foreground hover:bg-accent hover:text-foreground transition"
                },
                {render_sidebar_icon(&SidebarItem::Messages, "w-6 h-6")}
                if *dm_unread.read() > 0 {
                    span { class: "absolute top-1.5 right-1.5 min-w-[18px] h-[18px] px-1 rounded-full bg-blue-500 text-white text-[10px] font-bold flex items-center justify-center",
                        {
                            let c = *dm_unread.read();
                            if c > 99 { "99+".to_string() } else { c.to_string() }
                        }
                    }
                }
            }
            if let Some(ref pubkey) = auth.pubkey {
                Link {
                    to: Route::AddressViewer {
                        address: crate::utils::nips::nip19_urls::profile_route_id(pubkey),
                    },
                    title: "Profile",
                    aria_label: "Profile",
                    class: "p-3 rounded-full text-muted-foreground hover:bg-accent hover:text-foreground transition",
                    {render_sidebar_icon(&SidebarItem::Profile, "w-6 h-6")}
                }
            }
            Link {
                to: Route::NoteNew { quote: None },
                title: "New Post",
                aria_label: "New Post",
                class: "mt-2 w-12 h-12 rounded-full bg-blue-500 hover:bg-blue-600 text-white flex items-center justify-center shadow transition",
                crate::components::icons::PenSquareIcon { class: "w-5 h-5" }
            }
        }
        button {
            r#type: "button",
            title: "All navigation",
            aria_label: "Open navigation menu",
            class: "mt-auto p-3 rounded-full text-muted-foreground hover:bg-accent hover:text-foreground transition",
            onclick: move |_| sidebar_open.set(true),
            "☰"
        }
    }
}

/// Tier 3 phone bottom navigation bar (`< 640px`): thumb-friendly 5-slot bar.
#[component]
fn MobileBottomBar() -> Element {
    use crate::stores::{auth_store, back_navigation, notifications as notif_store, sidebar_store::SidebarItem};

    let auth = auth_store::AUTH_STATE.read();
    let notif_count = use_memo(notif_store::get_unread_count);
    let dm_unread = use_memo(crate::stores::dms::total_unread_count);
    let current_route = use_route::<Route>();
    let navigator = navigator();
    let mut mobile_search_open = back_navigation::MOBILE_SEARCH_OPEN.signal();
    let is_home = matches!(current_route, Route::Home { .. });

    rsx! {
        nav {
            aria_label: "Mobile bottom navigation",
            class: "fixed bottom-0 inset-x-0 z-40 sm:hidden bg-background/95 backdrop-blur-md border-t border-border pb-safe-bottom",
            div { class: "grid grid-cols-5 items-center h-14 max-w-lg mx-auto px-1",
                button {
                    r#type: "button",
                    aria_label: "Home",
                    class: if is_home {
                        "flex flex-col items-center justify-center gap-0.5 py-1 text-primary font-semibold"
                    } else {
                        "flex flex-col items-center justify-center gap-0.5 py-1 text-muted-foreground"
                    },
                    onclick: move |_| {
                        if is_home {
                            spawn(async move {
                                crate::stores::ui::scroll_restore::set_scroll_y(0.0).await;
                            });
                        } else {
                            navigator.push(Route::Home { list: String::new() });
                        }
                    },
                    {render_sidebar_icon(&SidebarItem::Home, "w-6 h-6")}
                }
                button {
                    r#type: "button",
                    aria_label: "Search",
                    class: "flex flex-col items-center justify-center gap-0.5 py-1 text-muted-foreground",
                    onclick: move |_| mobile_search_open.set(true),
                    crate::components::icons::SearchIcon { class: "w-6 h-6".to_string() }
                }
                if auth.is_authenticated {
                    Link {
                        to: Route::NoteNew { quote: None },
                        aria_label: "New Post",
                        class: "flex items-center justify-center",
                        span { class: "w-10 h-10 rounded-full bg-blue-500 text-white flex items-center justify-center shadow",
                            crate::components::icons::PenSquareIcon { class: "w-5 h-5" }
                        }
                    }
                } else {
                    Link {
                        to: Route::Explore {},
                        aria_label: "Explore",
                        class: if matches!(current_route, Route::Explore {}) {
                            "flex flex-col items-center justify-center gap-0.5 py-1 text-primary"
                        } else {
                            "flex flex-col items-center justify-center gap-0.5 py-1 text-muted-foreground"
                        },
                        {render_sidebar_icon(&SidebarItem::Explore, "w-6 h-6")}
                    }
                }
                Link {
                    to: Route::Notifications {},
                    aria_label: "Notifications",
                    class: if matches!(current_route, Route::Notifications {}) {
                        "relative flex flex-col items-center justify-center gap-0.5 py-1 text-primary"
                    } else {
                        "relative flex flex-col items-center justify-center gap-0.5 py-1 text-muted-foreground"
                    },
                    {render_sidebar_icon(&SidebarItem::Notifications, "w-6 h-6")}
                    if *notif_count.read() > 0 {
                        span { class: "absolute top-1 right-3 min-w-[16px] h-[16px] px-1 rounded-full bg-red-500 text-white text-[10px] font-bold flex items-center justify-center",
                            {
                                let c = *notif_count.read();
                                if c > 99 { "99+".to_string() } else { c.to_string() }
                            }
                        }
                    }
                }
                if auth.is_authenticated {
                    Link {
                        to: Route::DMs {},
                        aria_label: "Messages",
                        class: if matches!(current_route, Route::DMs {}) {
                            "relative flex flex-col items-center justify-center gap-0.5 py-1 text-primary"
                        } else {
                            "relative flex flex-col items-center justify-center gap-0.5 py-1 text-muted-foreground"
                        },
                        {render_sidebar_icon(&SidebarItem::Messages, "w-6 h-6")}
                        if *dm_unread.read() > 0 {
                            span { class: "absolute top-1 right-3 min-w-[16px] h-[16px] px-1 rounded-full bg-blue-500 text-white text-[10px] font-bold flex items-center justify-center",
                                {
                                    let c = *dm_unread.read();
                                    if c > 99 { "99+".to_string() } else { c.to_string() }
                                }
                            }
                        }
                    }
                } else {
                    Link {
                        to: Route::Settings {},
                        aria_label: "Settings",
                        class: if matches!(current_route, Route::Settings {}) {
                            "flex flex-col items-center justify-center gap-0.5 py-1 text-primary"
                        } else {
                            "flex flex-col items-center justify-center gap-0.5 py-1 text-muted-foreground"
                        },
                        {render_sidebar_icon(&SidebarItem::Settings, "w-6 h-6")}
                    }
                }
            }
        }
    }
}

/// The sidebar's list of items, a page at a time: the logo or the back
/// button, the page's items, then "More" and "Edit Sidebar". The desktop
/// sidebar and the mobile drawer show the same list; `mobile` is what
/// differs between them — choosing a place closes the drawer, and its first
/// page carries a close button and the app's name.
#[component]
fn SidebarNav(mobile: bool) -> Element {
    use crate::stores::{
        auth_store, back_navigation, notifications as notif_store,
        sidebar_store::{self, SidebarItem},
    };

    let auth = auth_store::AUTH_STATE.read();
    let notif_count = use_memo(notif_store::get_unread_count);
    let dm_unread = use_memo(crate::stores::dms::total_unread_count);
    let navigator = navigator();
    let current_route = use_route::<Route>();
    let sidebar_open = back_navigation::MOBILE_SIDEBAR_OPEN.signal();
    let sidebar_page = back_navigation::MOBILE_SIDEBAR_PAGE.signal();
    let sidebar_customizer_open = back_navigation::SIDEBAR_CUSTOMIZER_OPEN.signal();
    let sidebar_items = sidebar_store::SIDEBAR_ITEMS.read();
    let sidebar_slot_count = *sidebar_store::SIDEBAR_SLOT_COUNT.read();
    let _sidebar_state = sidebar_store::SIDEBAR_STATE.read();
    let sidebar_visible =
        sidebar_store::compute_visible_items(&sidebar_items, auth.is_authenticated);
    let sidebar_total_pages =
        sidebar_store::compute_total_pages(sidebar_visible.len(), sidebar_slot_count);
    let current_page = (*sidebar_page.read()).min(sidebar_total_pages.saturating_sub(1));
    let is_last_page = current_page >= sidebar_total_pages.saturating_sub(1);
    let has_more = sidebar_total_pages > 1 && !is_last_page;
    let page_items =
        sidebar_store::compute_page_items(&sidebar_visible, sidebar_slot_count, current_page);

    // Each handler writes the page through its own copy of the signal, so
    // they are plain `Fn` closures and can all share `choose`.
    // Choosing a place: the list returns to its first page, and on a phone
    // the drawer closes.
    let choose = move || {
        let mut page = sidebar_page;
        if mobile {
            let mut open = sidebar_open;
            open.set(false);
        }
        page.set(0);
    };
    // The logo, and Home: back to the top of the feed, or to the feed.
    let is_home_page = matches!(current_route, Route::Home { .. });
    let home_font_weight = if is_home_page { "font-bold" } else { "" };
    let open_home = move |_| {
        choose();
        if is_home_page {
            spawn(async move {
                crate::stores::ui::scroll_restore::set_scroll_y(0.0).await;
            });
        } else {
            navigator.push(Route::Home { list: String::new() });
        }
    };
    let edit_sidebar = move |e: MouseEvent| {
        e.stop_propagation();
        choose();
        let mut customizer = sidebar_customizer_open;
        customizer.set(true);
    };
    let go_back = move |e: MouseEvent| {
        e.stop_propagation();
        let mut page = sidebar_page;
        let prev = page.read().saturating_sub(1);
        page.set(prev);
    };
    let more = move |e: MouseEvent| {
        e.stop_propagation();
        let mut page = sidebar_page;
        let next = *page.read() + 1;
        page.set(next);
    };
    // What differs in the look: the drawer's logo is smaller and named, its
    // list has more air.
    let (logo_space, logo_size, list_gap) = if mobile {
        ("mb-8", "w-10 h-10", "gap-2")
    } else {
        ("mb-6", "w-12 h-12", "gap-1")
    };

    rsx! {
        if current_page == 0 {
            if mobile {
                button {
                    class: "mb-4 p-2 rounded-lg hover:bg-accent",
                    onclick: move |_| choose(),
                    "✕ Close"
                }
            }
            div {
                class: "flex items-center gap-2 hover:opacity-80 transition {logo_space} cursor-pointer",
                onclick: open_home,
                div {
                    class: "{logo_size} bg-blue-500 hover:bg-blue-600 rounded-full flex items-center justify-center text-white font-bold text-xl transition",
                    "N"
                }
                if mobile {
                    span { class: "text-2xl font-bold text-foreground", "nostr.blue" }
                }
            }
        } else {
            button {
                class: "flex items-center gap-2 mb-4 p-2 rounded-lg hover:bg-accent transition cursor-pointer",
                onclick: go_back,
                "← Back"
            }
        }
        nav { class: "flex flex-col {list_gap}",
            for item in page_items {
                {
                    // Bug #8 fix: wire TRADE_UNREAD badge to the Mostro
                    // sidebar entry. Cleared on navigation to /mostro.
                    // B2: also include unread Mostro notifications
                    // (persisted notification history) in the badge.
                    // D5: also include unread chat messages.
                    match item {
                        SidebarItem::Home => rsx! {
                            div {
                                key: "{item:?}",
                                class: "flex items-center justify-start gap-4 px-4 py-2 rounded-full hover:bg-accent transition text-xl w-full cursor-pointer {home_font_weight}",
                                onclick: open_home,
                                {render_sidebar_icon(&SidebarItem::Home, "w-7 h-7")}
                                span { "{SidebarItem::Home.label()}" }
                            }
                        },
                        SidebarItem::Profile => {
                            if let Some(pubkey) = &auth.pubkey {
                                rsx! {
                                    div {
                                        key: "{item:?}",
                                        onclick: move |_| choose(),
                                        NavLink {
                                            to: Route::AddressViewer {
                                                address: crate::utils::nips::nip19_urls::profile_route_id(pubkey),
                                            },
                                            icon: render_sidebar_icon(&SidebarItem::Profile, "w-7 h-7"),
                                            label: SidebarItem::Profile.label(),
                                        }
                                    }
                                }
                            } else {
                                rsx! {}
                            }
                        }
                        SidebarItem::Notifications => rsx! {
                            div {
                                key: "{item:?}",
                                onclick: move |_| choose(),
                                NavLink {
                                    to: Route::Notifications {},
                                    icon: render_sidebar_icon(&SidebarItem::Notifications, "w-7 h-7"),
                                    label: SidebarItem::Notifications.label(),
                                    badge: Some(*notif_count.read()),
                                }
                            }
                        },
                        SidebarItem::Messages => {
                            let unread = *dm_unread.read();
                            rsx! {
                                div {
                                    key: "{item:?}",
                                    onclick: move |_| choose(),
                                    NavLink {
                                        to: Route::DMs {},
                                        icon: render_sidebar_icon(&SidebarItem::Messages, "w-7 h-7"),
                                        label: SidebarItem::Messages.label(),
                                        badge: if unread > 0 { Some(unread) } else { None },
                                    }
                                }
                            }
                        }
                        SidebarItem::Mostro => {
                            let trade_unread = *crate::stores::mostro::TRADE_UNREAD.read();
                            let notif_unread = crate::stores::mostro::notification_store::unread_count();
                            let chat_unread = crate::stores::mostro::chat_read_state::total_unread_count();
                            let unread = trade_unread
                                .saturating_add(notif_unread)
                                .saturating_add(chat_unread);
                            if let Some(route) = item.as_route(auth.pubkey.as_deref()) {
                                rsx! {
                                    div {
                                        key: "{item:?}",
                                        onclick: move |_| {
                                            choose();
                                            // Cleared here, where the user
                                            // has come to look.
                                            *crate::stores::mostro::TRADE_UNREAD.write() = 0;
                                        },
                                        NavLink {
                                            to: route,
                                            icon: render_sidebar_icon(&SidebarItem::Mostro, "w-7 h-7"),
                                            label: item.label(),
                                            badge: if unread > 0 { Some(unread) } else { None },
                                        }
                                    }
                                }
                            } else {
                                rsx! {}
                            }
                        }
                        _ => {
                            if let Some(route) = item.as_route(auth.pubkey.as_deref()) {
                                rsx! {
                                    div {
                                        key: "{item:?}",
                                        onclick: move |_| choose(),
                                        NavLink {
                                            to: route,
                                            icon: render_sidebar_icon(&item, "w-7 h-7"),
                                            label: item.label(),
                                        }
                                    }
                                }
                            } else {
                                rsx! {}
                            }
                        }
                    }
                }
            }
            if has_more {
                button {
                    class: if mobile {
                        "flex items-center gap-4 px-4 py-3 rounded-full hover:bg-accent transition text-xl w-full"
                    } else {
                        "flex items-center justify-start gap-4 px-4 py-2 rounded-full hover:bg-accent transition text-xl w-full"
                    },
                    onclick: more,
                    crate::components::icons::MoreHorizontalIcon { class: "w-7 h-7".to_string() }
                    span { "{crate::stores::ui::i18n::tr(\"nav.more\")}" }
                    if mobile {
                        span { class: "ml-auto text-muted-foreground", "→" }
                    }
                }
            }
            if is_last_page && current_page > 0 {
                div { class: "border-t border-border my-2" }
                button {
                    class: "flex items-center gap-4 px-4 py-3 rounded-full hover:bg-accent transition text-xl w-full text-left",
                    onclick: edit_sidebar,
                    crate::components::icons::SettingsIcon { class: "w-7 h-7" }
                    span { "{crate::stores::ui::i18n::tr(\"nav.edit_sidebar\")}" }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Route, Section};

    #[test]
    fn top_level_routes_do_not_fallback() {
        assert_eq!(
            (Route::Home { list: String::new() }).fallback_route(),
            None
        );
        assert_eq!((Route::CodeHome {}).fallback_route(), None);
    }

    #[test]
    fn detail_routes_fallback_to_section_roots() {
        assert_eq!(
            (Route::ArticleDetail { naddr: "article".to_string(), }).fallback_route(),
            Some(Route::Articles {})
        );
        assert_eq!(
            (Route::SettingsAi {}).fallback_route(),
            Some(Route::Settings {})
        );
        assert_eq!(
            (Route::SettingsRelays {}).fallback_route(),
            Some(Route::Settings {})
        );
        assert_eq!(
            (Route::RelayDetail { relay_id: "wss%3A%2F%2Frelay.example.com".to_string(), }).fallback_route(),
            Some(Route::SettingsRelays {})
        );
        assert_eq!(
            (Route::RelayExplorer {}).fallback_route(),
            Some(Route::SettingsRelays {})
        );
        assert_eq!(
            (Route::ShopProductDetail { naddr: "product".to_string(), }).fallback_route(),
            Some(Route::ShopHome {})
        );
        assert_eq!(
            (Route::AboutDonate {}).fallback_route(),
            Some(Route::About {})
        );
        assert_eq!(
            (Route::ZapGoalsHome {}).fallback_route(),
            Some(Route::About {})
        );
        assert_eq!(
            (Route::ZapGoalsNew {}).fallback_route(),
            Some(Route::ZapGoalsHome {})
        );
    }

    /// Where the two classification tables had drifted apart: a section's
    /// creation page took the narrow layout, and its sub-pages sent Back out
    /// of the app instead of to the section's root.
    #[test]
    fn every_page_of_a_section_shares_its_layout_and_its_back_target() {
        assert!(Route::CommunityNew {}.is_wide_layout());
        assert!(Route::CalendarEventNew { edit_naddr: None }.is_wide_layout());
        for page in [Route::MostroAdminDisputes {}, Route::MostroAdminSolvers {}] {
            assert_eq!(page.fallback_route(), Some(Route::MostroHome {}));
        }
        for page in [
            Route::TopicCreate {},
            Route::TopicSearch {},
            Route::TopicDiscover {},
        ] {
            assert_eq!(page.fallback_route(), Some(Route::TopicsHome {}));
        }
    }

    /// A wide section is wide on every page, a composer is wide wherever it
    /// is opened from, and the pages over the home feed are narrow.
    #[test]
    fn the_layout_follows_the_section_and_the_composers() {
        assert!(Route::DMs {}.is_wide_layout());
        assert!(
            Route::CalendarEventDetail {
                naddr: String::new(),
                from: None,
            }
            .is_wide_layout()
        );
        assert!(!Route::Articles {}.is_wide_layout());
        assert!(Route::ArticleNew {}.is_wide_layout(), "a composer in a narrow section");
        assert!(Route::NoteNew { quote: None }.is_wide_layout());
        for page in [
            Route::Home { list: String::new() },
            Route::Search { q: String::new() },
            Route::SettingsAi {},
            Route::Notifications {},
        ] {
            assert!(!page.is_wide_layout());
        }
    }

    /// A family is one section: its root, its pages, and the pages of a
    /// family nested in it.
    #[test]
    fn a_family_is_one_section() {
        for page in [
            Route::Settings {},
            Route::SettingsAi {},
            Route::SettingsMostro {},
        ] {
            assert_eq!(page.section(), Section::Settings);
        }
        for page in [
            Route::RelayExplorer {},
            Route::RelayDetail { relay_id: String::new() },
        ] {
            assert_eq!(page.section(), Section::Relays);
        }
        assert_eq!(Route::CommunityNew {}.section(), Section::Communities);
        assert_eq!(Route::CalendarEventNew { edit_naddr: None }.section(), Section::Calendar);
        assert_eq!(Route::Events {}.section(), Section::Events);
    }

    /// Back from a page in a section goes to the root of that section, and
    /// from a root nowhere — up one level where a section sits under another
    /// (chess under games).
    #[test]
    fn back_goes_to_the_section_root() {
        for (page, root) in [
            (
                Route::MusicArtist {
                    artist_id: String::new(),
                },
                Route::MusicHome {},
            ),
            (Route::CalendarEventNew { edit_naddr: None }, Route::Calendar {}),
            (Route::RelayDetail { relay_id: String::new() }, Route::SettingsRelays {}),
            (Route::RelayExplorer {}, Route::SettingsRelays {}),
            (Route::ChessGameNew {}, Route::ChessHome {}),
            (Route::ChessHome {}, Route::GamesHub {}),
            (Route::PlacesMap {}, Route::PlacesHome {}),
            (Route::PlacesHome {}, Route::Explore {}),
            (Route::Search { q: String::new() }, Route::Home { list: String::new() }),
        ] {
            assert_eq!(page.fallback_route(), Some(root), "{page:?}");
        }
        for root in [
            Route::MusicHome {},
            Route::MusicRadio {},
            Route::Calendar {},
            Route::Settings {},
            Route::Explore {},
            Route::GamesHub {},
        ] {
            assert!(root.fallback_route().is_none(), "{root:?}");
        }
    }
}
