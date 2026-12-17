use super::*;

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
    #[route("/maps?:..query")]
    Maps { query: MapQuery },
    #[route("/map?:..query")]
    MapAlias { query: MapQuery },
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
    #[cfg(feature = "podcasts")]
    #[route("/podcast")]
    PodcastHome {},
    #[cfg(feature = "podcasts")]
    #[route("/podcast/trending")]
    PodcastTrending {},
    #[cfg(feature = "podcasts")]
    #[route("/podcast/nostr/:naddr")]
    PodcastNostrDetail { naddr: String },
    #[cfg(feature = "podcasts")]
    #[route("/podcast/rss/:podcast_id")]
    PodcastRssFeedDetail { podcast_id: String },
    #[cfg(feature = "podcasts")]
    #[route("/podcast/nostr/episode/:naddr")]
    PodcastNostrEpisodeDetail { naddr: String },
    #[cfg(feature = "podcasts")]
    #[route("/podcast/rss/episode/:podcast_id/:episode_id")]
    PodcastRssEpisodeDetail { podcast_id: String, episode_id: String },
    #[route("/radio")]
    RadioHome {},
    #[route("/radio/new")]
    RadioStationNew { edit_naddr: Option<String> },
    #[route("/radio/:naddr")]
    RadioStation { naddr: String },
    #[cfg(feature = "nests")]
    #[route("/nests")]
    NestsHome {},
    #[cfg(feature = "nests")]
    #[route("/nests/new?:naddr")]
    NestCreate { naddr: Option<String> },
    #[cfg(feature = "nests")]
    #[route("/nests/servers")]
    NestServers {},
    #[cfg(feature = "nests")]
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
    #[route("/attestations?:author")]
    Attestations { author: Option<String> },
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
    #[cfg(feature = "code_hosting")]
    #[route("/code")]
    CodeHome {},
    #[cfg(feature = "code_hosting")]
    #[route("/code/new")]
    CodeNew {},
    #[cfg(feature = "code_hosting")]
    #[route("/code/stars")]
    CodeStars {},
    #[cfg(feature = "code_hosting")]
    #[route("/code/bounties")]
    CodeBounties {},
    #[cfg(feature = "code_hosting")]
    #[route("/code/settings")]
    CodeSettings {},
    #[cfg(feature = "code_hosting")]
    #[route("/code/issues")]
    CodeGlobalIssues {},
    #[cfg(feature = "code_hosting")]
    #[route("/code/pulls")]
    CodeGlobalPulls {},
    #[cfg(feature = "code_hosting")]
    #[route("/code/notifications")]
    CodeNotifications {},
    #[cfg(feature = "code_hosting")]
    #[route("/code/explore")]
    CodeExplore {},
    #[cfg(feature = "code_hosting")]
    #[route("/code/repositories")]
    CodeRepositories {},
    #[cfg(feature = "code_hosting")]
    #[route("/code/snippets")]
    CodeSnippets {},
    #[cfg(feature = "code_hosting")]
    #[route("/code/snippets/new")]
    CodeSnippetNew {},
    #[cfg(feature = "code_hosting")]
    #[route("/code/snippet/:note_id")]
    CodeSnippetDetail { note_id: String },
    #[cfg(feature = "code_hosting")]
    #[route("/code/import")]
    CodeImport {},
    #[cfg(feature = "code_hosting")]
    #[route("/code/search?:q")]
    CodeSearch { q: String },
    #[cfg(feature = "code_hosting")]
    #[route("/code/repo/:naddr")]
    CodeRepo { naddr: String },
    #[cfg(feature = "code_hosting")]
    #[route("/code/repo/:naddr/commits")]
    CodeRepoCommits { naddr: String },
    #[cfg(feature = "code_hosting")]
    #[route("/code/repo/:naddr/commit/:sha")]
    CodeRepoCommit { naddr: String, sha: String },
    #[cfg(feature = "code_hosting")]
    #[route("/code/repo/:naddr/issues")]
    CodeRepoIssues { naddr: String },
    #[cfg(feature = "code_hosting")]
    #[route("/code/repo/:naddr/issues/new")]
    CodeIssueNew { naddr: String },
    #[cfg(feature = "code_hosting")]
    #[route("/code/repo/:naddr/pulls")]
    CodeRepoPulls { naddr: String },
    #[cfg(feature = "code_hosting")]
    #[route("/code/repo/:naddr/pulls/new")]
    CodePullNew { naddr: String },
    #[cfg(feature = "code_hosting")]
    #[route("/code/repo/:naddr/settings")]
    CodeRepoSettings { naddr: String },
    #[cfg(feature = "code_hosting")]
    #[route("/code/repo/:naddr/insights")]
    CodeRepoInsights { naddr: String },
    #[cfg(feature = "code_hosting")]
    #[route("/code/repo/:naddr/projects")]
    CodeRepoProjects { naddr: String },
    #[cfg(feature = "code_hosting")]
    #[route("/code/repo/:naddr/blame/:git_ref/:..path")]
    CodeRepoBlame { naddr: String, git_ref: String, path: Vec<String> },
    #[cfg(feature = "code_hosting")]
    #[route("/code/repo/:naddr/compare")]
    CodeRepoCompare { naddr: String },
    #[cfg(feature = "code_hosting")]
    #[route("/code/repo/:naddr/upload")]
    CodeRepoUpload { naddr: String },
    #[cfg(feature = "code_hosting")]
    #[route("/code/repo/:naddr/new-file")]
    CodeRepoNewFile { naddr: String },
    #[cfg(feature = "code_hosting")]
    #[route("/code/repo/:naddr/edit/:git_ref/:..path")]
    CodeRepoEditFile { naddr: String, git_ref: String, path: Vec<String> },
    #[cfg(feature = "code_hosting")]
    #[route("/code/repo/:naddr/architecture")]
    CodeRepoArchitecture { naddr: String },
    #[cfg(feature = "code_hosting")]
    #[route("/code/repo/:naddr/releases")]
    CodeRepoReleases { naddr: String },
    #[cfg(feature = "code_hosting")]
    #[route("/code/repo/:naddr/discussions")]
    CodeRepoDiscussions { naddr: String },
    #[cfg(feature = "code_hosting")]
    #[route("/code/repo/:naddr/discussions/new")]
    CodeDiscussionNew { naddr: String },
    #[cfg(feature = "code_hosting")]
    #[route("/code/repo/:naddr/tree/:git_ref/:..path")]
    CodeRepoTree { naddr: String, git_ref: String, path: Vec<String> },
    #[cfg(feature = "code_hosting")]
    #[route("/code/repo/:naddr/blob/:git_ref/:..path")]
    CodeRepoBlob { naddr: String, git_ref: String, path: Vec<String> },
    #[cfg(feature = "code_hosting")]
    #[route("/code/issue/:note_id")]
    CodeIssueDetail { note_id: String },
    #[cfg(feature = "code_hosting")]
    #[route("/code/pull/:note_id")]
    CodePullDetail { note_id: String },
    #[cfg(feature = "code_hosting")]
    #[route("/code/discussion/:note_id")]
    CodeDiscussionDetail { note_id: String },
    #[cfg(feature = "code_hosting")]
    #[route("/code/profile/:pubkey")]
    CodeUserProfile { pubkey: String },
    #[cfg(feature = "code_hosting")]
    #[route("/code/pages")]
    CodePages {},
    #[cfg(feature = "code_hosting")]
    #[route("/code/repo/:naddr/pages")]
    CodeRepoPages { naddr: String },
    #[cfg(feature = "mostro")]
    #[redirect("/p2p", || Route::MostroHome {})]
    #[route("/mostro")]
    MostroHome {},
    #[cfg(feature = "mostro")]
    #[redirect("/p2p/order/:naddr", |naddr: String| Route::MostroOrderDetail { naddr })]
    #[route("/mostro/order/:naddr")]
    MostroOrderDetail { naddr: String },
    #[cfg(feature = "mostro")]
    #[redirect("/p2p/trade/:order_id", |order_id: String| Route::MostroTradeDetail { order_id })]
    #[route("/mostro/trade/:order_id")]
    MostroTradeDetail { order_id: String },
    #[cfg(feature = "mostro")]
    #[redirect("/p2p/create", || Route::MostroCreateOrder {})]
    #[route("/mostro/create")]
    MostroCreateOrder {},
    #[cfg(feature = "mostro")]
    #[redirect("/p2p/trades", || Route::MostroMyTrades {})]
    #[route("/mostro/trades")]
    MostroMyTrades {},
    #[cfg(feature = "mostro")]
    #[redirect("/p2p/notifications", || Route::MostroNotifications {})]
    #[route("/mostro/notifications")]
    MostroNotifications {},
    #[cfg(feature = "mostro")]
    #[redirect("/p2p/admin/disputes", || Route::MostroAdminDisputes {})]
    #[route("/mostro/admin/disputes")]
    MostroAdminDisputes {},
    #[cfg(feature = "mostro")]
    #[redirect("/p2p/admin/solvers", || Route::MostroAdminSolvers {})]
    #[route("/mostro/admin/solvers")]
    MostroAdminSolvers {},
    #[cfg(feature = "mostro")]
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
    #[route("/calendar/new?:edit_naddr&:g")]
    CalendarEventNew { edit_naddr: Option<String>, g:Option<String> },
    #[cfg(feature = "marketplace")]
    #[route("/marketplace")]
    ShopHome {},
    #[cfg(feature = "marketplace")]
    #[route("/marketplace/product/:naddr")]
    ShopProductDetail { naddr: String },
    #[cfg(feature = "marketplace")]
    #[route("/marketplace/product/new")]
    ShopProductNew {},
    #[cfg(feature = "marketplace")]
    #[route("/marketplace/product/edit/:naddr")]
    ShopProductEdit { naddr: String },
    #[cfg(feature = "marketplace")]
    #[route("/marketplace/cart")]
    ShopCart {},
    #[cfg(feature = "marketplace")]
    #[route("/marketplace/checkout")]
    ShopCheckout {},
    #[cfg(feature = "marketplace")]
    #[route("/marketplace/orders")]
    ShopOrders {},
    #[cfg(feature = "marketplace")]
    #[route("/marketplace/merchant")]
    ShopMerchant {},
    #[cfg(feature = "marketplace")]
    #[route("/marketplace/merchant/orders")]
    ShopMerchantOrders {},
    #[cfg(feature = "marketplace")]
    #[route("/marketplace/collection/:naddr")]
    ShopCollection { naddr: String },
    #[cfg(feature = "marketplace")]
    #[route("/marketplace/collection/new")]
    ShopCollectionNew {},
    #[cfg(feature = "marketplace")]
    #[route("/marketplace/shipping/new")]
    ShopShippingNew {},
    #[cfg(feature = "marketplace")]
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
    #[cfg(feature = "scripture")]
    #[route("/faith?:tab")]
    FaithHome { tab: Option<String> },
    #[cfg(feature = "scripture")]
    #[route("/faith/bible/:translation/:book/:chapter?:verse")]
    FaithBibleChapter {
        translation: String,
        book: String,
        chapter: u32,
        verse: Option<u32>,
    },
    #[cfg(feature = "scripture")]
    #[route("/faith/bible/search")]
    FaithBibleSearch {},
    #[cfg(feature = "scripture")]
    #[route("/faith/quran/search")]
    FaithQuranSearch {},
    #[cfg(feature = "scripture")]
    #[route("/faith/quran/:surah?:ayah")]
    FaithQuranSurah { surah: u32, ayah: Option<u32> },
    // Legacy scripture paths — redirected to `/faith/...` via `routes/redirects.rs`
    #[cfg(feature = "scripture")]
    #[route("/bible")]
    BibleHome {},
    #[cfg(feature = "scripture")]
    #[route("/bible/:translation/:book/:chapter")]
    BibleChapter { translation: String, book: String, chapter: u32 },
    #[cfg(feature = "scripture")]
    #[route("/bible/search")]
    BibleSearch {},
    #[cfg(feature = "scripture")]
    #[route("/quran")]
    QuranHome {},
    #[cfg(feature = "scripture")]
    #[route("/quran/search")]
    QuranSearch {},
    #[cfg(feature = "scripture")]
    #[route("/quran/:surah")]
    QuranSurah { surah: u32 },
    #[route("/highlights")]
    Highlights {},
    #[cfg(feature = "ai_chat")]
    #[route("/ai-chat")]
    AIChat {},
    #[route("/settings")]
    Settings {},
    #[cfg(feature = "ai_chat")]
    #[route("/settings/ai")]
    SettingsAi {},
    #[route("/settings/blocklist")]
    SettingsBlocklist {},
    #[route("/settings/downloads")]
    SettingsDownloads {},
    #[route("/settings/muted")]
    SettingsMuted {},
    #[cfg(feature = "mostro")]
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
    #[cfg(feature = "weather")]
    #[route("/weather")]
    WeatherHome {},
    #[cfg(feature = "weather")]
    #[route("/weather/search")]
    WeatherSearch {},
    #[cfg(feature = "weather")]
    #[route("/weather/day/:date")]
    WeatherDetail { date: String },
    #[cfg(feature = "places")]
    #[route("/places")]
    PlacesHome {},
    #[cfg(feature = "places")]
    #[route("/places/map")]
    PlacesMap {},
    #[cfg(feature = "places")]
    #[route("/deflock")]
    DeflockHome {},
    #[cfg(feature = "chess")]
    #[route("/games")]
    GamesHub {},
    #[cfg(feature = "chess")]
    #[route("/games/chess")]
    ChessHome {},
    #[cfg(feature = "chess")]
    #[route("/games/chess/new")]
    ChessGameNew {},
    #[cfg(feature = "chess")]
    #[route("/games/chess/:game_id")]
    ChessGameDetail { game_id: String },
    #[cfg(feature = "chess")]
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
#[cfg(feature = "nests")]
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
    Maps,
    Trending,
    Articles,
    Videos,
    /// Live streams.
    VideosLive,
    Music,
    #[cfg_attr(not(feature = "podcasts"), allow(dead_code))]
    Podcast,
    Radio,
    #[cfg_attr(not(feature = "nests"), allow(dead_code))]
    Nests,
    Nips,
    Badges,
    Attestations,
    Packs,
    Citations,
    #[cfg_attr(not(feature = "code_hosting"), allow(dead_code))]
    Code,
    /// The peer-to-peer exchange.
    #[cfg_attr(not(feature = "mostro"), allow(dead_code))]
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
    #[cfg_attr(not(feature = "marketplace"), allow(dead_code))]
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
    #[cfg_attr(not(feature = "scripture"), allow(dead_code))]
    Faith,
    Settings,
    /// The relay pages under settings.
    Relays,
    /// The donate page and the zap goals.
    ZapGoals,
    #[cfg_attr(not(feature = "weather"), allow(dead_code))]
    Weather,
    #[cfg_attr(not(feature = "chess"), allow(dead_code))]
    Games,
    /// The chess rooms, under games.
    #[cfg_attr(not(feature = "chess"), allow(dead_code))]
    Chess,
}

impl Section {
    /// Whether a page in this section takes the full width of the layout,
    /// with no discovery column beside it.
    pub fn is_wide(self) -> bool {
        matches!(
            self,
            Self::Maps
                | Self::DMs
                | Self::Videos
                | Self::VideosLive
                | Self::Wallet
                | Self::Music
                | Self::Podcast
                | Self::Radio
                | Self::Nips
                | Self::Badges
                | Self::Attestations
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
                | Self::Faith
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
        Route::Maps { .. } | Route::MapAlias { .. } => Section::Maps,
        Route::Explore { .. } => Section::Explore,
        #[cfg(feature = "places")]
        Route::PlacesHome { .. } | Route::PlacesMap { .. } | Route::DeflockHome { .. } => Section::Explore,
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
        #[cfg(feature = "podcasts")]
        Route::PodcastHome { .. } | Route::PodcastTrending { .. } | Route::PodcastNostrDetail { .. }
            | Route::PodcastRssFeedDetail { .. } | Route::PodcastNostrEpisodeDetail { .. }
            | Route::PodcastRssEpisodeDetail { .. } => Section::Podcast,
        Route::RadioHome { .. } | Route::RadioStationNew { .. } | Route::RadioStation { .. } => Section::Radio,
        #[cfg(feature = "nests")]
        Route::NestsHome { .. } | Route::NestCreate { .. } | Route::NestServers { .. }
            | Route::NestDetail { .. } => Section::Nests,
        Route::NipsHome { .. } | Route::NipNew { .. } | Route::NipDetail { .. } => Section::Nips,
        Route::BadgesHome { .. } | Route::BadgeNew { .. } | Route::BadgeDetail { .. } => Section::Badges,
        Route::Attestations { .. } => Section::Attestations,
        Route::PacksHome { .. } | Route::PackNew { .. } | Route::PackDetail { .. } => Section::Packs,
        Route::CitationsHome { .. } | Route::CitationDetail { .. } => Section::Citations,
        #[cfg(feature = "code_hosting")]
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
        #[cfg(feature = "mostro")]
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
        #[cfg(feature = "marketplace")]
        Route::ShopHome { .. } | Route::ShopProductDetail { .. } | Route::ShopProductNew { .. }
            | Route::ShopProductEdit { .. } | Route::ShopCart { .. } | Route::ShopCheckout { .. }
            | Route::ShopOrders { .. } | Route::ShopMerchant { .. }
            | Route::ShopMerchantOrders { .. } | Route::ShopCollection { .. }
            | Route::ShopCollectionNew { .. } | Route::ShopShippingNew { .. }
            | Route::ShopSearch { .. } => Section::Shop,
        Route::Notifications { .. } | Route::PublishQueue { .. } | Route::Bookmarks { .. }
            | Route::WebBookmarks { .. } | Route::DVM { .. } | Route::Highlights { .. } => Section::Standalone,
        #[cfg(feature = "ai_chat")]
        Route::AIChat { .. } => Section::Standalone,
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
        #[cfg(feature = "scripture")]
        Route::FaithHome { .. }
            | Route::FaithBibleChapter { .. }
            | Route::FaithBibleSearch { .. }
            | Route::FaithQuranSearch { .. }
            | Route::FaithQuranSurah { .. }
            | Route::BibleHome { .. }
            | Route::BibleChapter { .. }
            | Route::BibleSearch { .. }
            | Route::QuranHome { .. }
            | Route::QuranSearch { .. }
            | Route::QuranSurah { .. } => Section::Faith,
        Route::Settings { .. } | Route::SettingsBlocklist { .. }
            | Route::SettingsDownloads { .. } | Route::SettingsMuted { .. }
            | Route::SettingsRelays { .. } => Section::Settings,
        #[cfg(feature = "ai_chat")]
        Route::SettingsAi { .. } => Section::Settings,
        #[cfg(feature = "mostro")]
        Route::SettingsMostro { .. } => Section::Settings,
        Route::RelayExplorer { .. } | Route::RelayDetail { .. } => Section::Relays,
        Route::AboutDonate { .. } | Route::ZapGoalsHome { .. } | Route::ZapGoalsNew { .. } => Section::ZapGoals,
        #[cfg(feature = "weather")]
        Route::WeatherHome { .. } | Route::WeatherSearch { .. } | Route::WeatherDetail { .. } => Section::Weather,
        #[cfg(feature = "chess")]
        Route::GamesHub { .. } => Section::Games,
        #[cfg(feature = "chess")]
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
            #[cfg(feature = "nests")]
            Route::AddressViewer { address } if is_nest_naddr(address) => {
                return Some(Route::NestsHome {});
            }
            #[cfg(feature = "places")]
            Route::PlacesMap { .. } => return Some(Route::PlacesHome {}),
            // Tabs that stand level with the root of their section.
            Route::MusicRadio {} | Route::MusicLeaderboard {} => return None,
            Route::AboutDonate {} | Route::ZapGoalsHome {} => return Some(Route::About {}),
            #[cfg(feature = "chess")]
            Route::ChessHome {} => return Some(Route::GamesHub {}),
            _ => {}
        }
        let root = match self.section() {
            Section::Home => Route::Home {
                list: String::new(),
            },
            Section::Maps => Route::Maps { query: Default::default() },
            Section::Explore => Route::Explore {},
            Section::Articles => Route::Articles {},
            Section::Videos => Route::Videos {},
            Section::VideosLive => Route::VideosLive {},
            Section::Music => Route::MusicHome {},
            #[cfg(feature = "podcasts")]
            Section::Podcast => Route::PodcastHome {},
            #[cfg(not(feature = "podcasts"))]
            Section::Podcast => return None,
            Section::Radio => Route::RadioHome {},
            #[cfg(feature = "nests")]
            Section::Nests => Route::NestsHome {},
            #[cfg(not(feature = "nests"))]
            Section::Nests => return None,
            Section::Nips => Route::NipsHome {},
            Section::Badges => Route::BadgesHome {},
            Section::Attestations => Route::Attestations { author: None },
            Section::Packs => Route::PacksHome {},
            Section::Citations => Route::CitationsHome {},
            #[cfg(feature = "code_hosting")]
            Section::Code => Route::CodeHome {},
            #[cfg(not(feature = "code_hosting"))]
            Section::Code => return None,
            #[cfg(feature = "mostro")]
            Section::Mostro => Route::MostroHome {},
            #[cfg(not(feature = "mostro"))]
            Section::Mostro => return None,
            Section::Chats => Route::Chats {},
            Section::Communities => Route::Communities {},
            Section::Groups => Route::Groups {},
            Section::Topics => Route::TopicsHome {},
            Section::Recipes => Route::RecipesHome {},
            Section::PinBoards => Route::PinBoardsHome {},
            Section::Wiki => Route::WikiHome {},
            Section::Publications => Route::PublicationsHome {},
            Section::Calendar => Route::Calendar {},
            #[cfg(feature = "marketplace")]
            Section::Shop => Route::ShopHome {},
            #[cfg(not(feature = "marketplace"))]
            Section::Shop => return None,
            Section::Photos => Route::Photos {},
            Section::VoiceMessages => Route::VoiceMessages {},
            Section::Polls => Route::Polls {},
            Section::Workouts => Route::Workouts {},
            Section::Lists => Route::Lists {},
            #[cfg(feature = "scripture")]
            Section::Faith => Route::FaithHome { tab: None },
            #[cfg(not(feature = "scripture"))]
            Section::Faith => return None,
            Section::Settings => Route::Settings {},
            Section::Relays => Route::SettingsRelays {},
            Section::ZapGoals => Route::ZapGoalsHome {},
            #[cfg(feature = "weather")]
            Section::Weather => Route::WeatherHome {},
            #[cfg(not(feature = "weather"))]
            Section::Weather => return None,
            #[cfg(feature = "chess")]
            Section::Chess => Route::ChessHome {},
            #[cfg(not(feature = "chess"))]
            Section::Chess => return None,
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


#[cfg(test)]
mod tests {
    use super::{Route, Section};

    #[test]
    fn top_level_routes_do_not_fallback() {
        assert_eq!(
            (Route::Home { list: String::new() }).fallback_route(),
            None
        );
        #[cfg(feature = "code_hosting")]
        assert_eq!((Route::CodeHome {}).fallback_route(), None);
    }

    #[test]
    fn detail_routes_fallback_to_section_roots() {
        assert_eq!(
            (Route::ArticleDetail { naddr: "article".to_string(), }).fallback_route(),
            Some(Route::Articles {})
        );
        #[cfg(feature = "ai_chat")]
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
        #[cfg(feature = "marketplace")]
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
        assert!(Route::CalendarEventNew { edit_naddr: None, g:None }.is_wide_layout());
        #[cfg(feature = "mostro")]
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
            Route::Notifications {},
        ] {
            assert!(!page.is_wide_layout());
        }
        #[cfg(feature = "ai_chat")]
        assert!(!Route::SettingsAi {}.is_wide_layout());
    }

    /// A family is one section: its root, its pages, and the pages of a
    /// family nested in it.
    #[test]
    fn a_family_is_one_section() {
        assert_eq!(Route::Settings {}.section(), Section::Settings);
        #[cfg(feature = "ai_chat")]
        assert_eq!(Route::SettingsAi {}.section(), Section::Settings);
        #[cfg(feature = "mostro")]
        assert_eq!(Route::SettingsMostro {}.section(), Section::Settings);
        for page in [
            Route::RelayExplorer {},
            Route::RelayDetail { relay_id: String::new() },
        ] {
            assert_eq!(page.section(), Section::Relays);
        }
        assert_eq!(Route::CommunityNew {}.section(), Section::Communities);
        assert_eq!(Route::CalendarEventNew { edit_naddr: None, g:None }.section(), Section::Calendar);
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
            (Route::CalendarEventNew { edit_naddr: None, g:None }, Route::Calendar {}),
            (Route::RelayDetail { relay_id: String::new() }, Route::SettingsRelays {}),
            (Route::RelayExplorer {}, Route::SettingsRelays {}),
            (Route::Search { q: String::new() }, Route::Home { list: String::new() }),
        ] {
            assert_eq!(page.fallback_route(), Some(root), "{page:?}");
        }
        #[cfg(feature = "chess")]
        {
            assert_eq!(Route::ChessGameNew {}.fallback_route(), Some(Route::ChessHome {}));
            assert_eq!(Route::ChessHome {}.fallback_route(), Some(Route::GamesHub {}));
            assert!(Route::GamesHub {}.fallback_route().is_none());
        }
        #[cfg(feature = "places")]
        {
            assert_eq!(Route::PlacesMap {}.fallback_route(), Some(Route::PlacesHome {}));
            assert_eq!(Route::PlacesHome {}.fallback_route(), Some(Route::Explore {}));
        }
        for root in [
            Route::MusicHome {},
            Route::MusicRadio {},
            Route::Calendar {},
            Route::Settings {},
            Route::Explore {},
        ] {
            assert!(root.fallback_route().is_none(), "{root:?}");
        }
    }
}
