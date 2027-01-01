use super::*;

// dioxus-router-macro 0.7.10 expands `#[derive(Routable)]` to sibling impls
// containing an unreachable call (e.g. `Infallible::to_string`) flagged by
// Rust 1.100+. Keep the allow scoped strictly to `Route`'s derive expansion.
#[allow(unreachable_code)]
mod route_def {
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
    #[route("/explore?:dvm")]
    Explore { dvm: Option<String> },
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
    #[route("/music/track/:track_id?:t")]
    MusicTrackDetail { track_id: String, t: Option<u64> },
    #[cfg(feature = "podcasts")]
    #[route("/podcast")]
    PodcastHome {},
    #[cfg(feature = "podcasts")]
    #[route("/podcast/trending")]
    PodcastTrending {},
    #[cfg(feature = "podcasts")]
    #[route("/podcast/episode/new")]
    PodcastEpisodeNew {},
    #[cfg(feature = "podcasts")]
    #[route("/podcast/nostr/:naddr")]
    PodcastNostrDetail { naddr: String },
    #[cfg(feature = "podcasts")]
    #[route("/podcast/rss/:podcast_id")]
    PodcastRssFeedDetail { podcast_id: String },
    #[cfg(feature = "podcasts")]
    #[route("/podcast/nostr/episode/:naddr?:t")]
    PodcastNostrEpisodeDetail { naddr: String, t: Option<u64> },
    #[cfg(feature = "podcasts")]
    #[route("/podcast/rss/episode/:podcast_id/:episode_id?:t")]
    PodcastRssEpisodeDetail {
        podcast_id: String,
        episode_id: String,
        t: Option<u64>,
    },
    #[route("/radio")]
    RadioHome {},
    #[route("/radio/new?:edit_naddr")]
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
    #[route("/nips/new?:edit")]
    NipNew { edit: Option<String> },
    #[route("/nips/:nip_id")]
    NipDetail { nip_id: String },
    #[route("/badges")]
    BadgesHome {},
    #[route("/attestations?:author")]
    Attestations { author: Option<String> },
    #[route("/badges/new?:edit")]
    BadgeNew { edit: Option<String> },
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
    #[redirect("/p2p/create?:relist&:currency", |relist: Option<String>, currency: Option<String>| Route::MostroCreateOrder { relist, currency })]
    #[route("/mostro/create?:relist&:currency")]
    MostroCreateOrder {
        relist: Option<String>,
        currency: Option<String>,
    },
    #[cfg(feature = "mostro")]
    #[redirect("/p2p/trades", || Route::MostroMyTrades {})]
    #[route("/mostro/trades")]
    MostroMyTrades {},
    #[cfg(feature = "mostro")]
    #[redirect("/p2p/node", || Route::MostroNodeInfo {})]
    #[route("/mostro/node")]
    MostroNodeInfo {},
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
    #[route("/communities/new?:naddr")]
    CommunityNew { naddr: Option<String> },
    #[route("/community/:naddr")]
    CommunityPage { naddr: String },
    #[route("/community/:naddr/post/:event_id")]
    CommunityPostDetail { naddr: String, event_id: String },
    #[route("/groups")]
    Groups {},
    #[route("/groups/new?:relay&:parent")]
    GroupNew {
        relay: Option<String>,
        parent: Option<String>,
    },
    #[route("/group/:encoded_relay/:group_id?:invite")]
    GroupDetail {
        encoded_relay: String,
        group_id: String,
        invite: Option<String>,
    },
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
    #[route("/recipes/kitchen")]
    RecipeKitchen {},
    #[route("/recipes/cook/:naddr")]
    RecipeCookMode { naddr: String },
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
    #[route("/wiki/new?:edit&:fork&:topic")]
    WikiNew {
        edit: Option<String>,
        fork: Option<String>,
        topic: Option<String>,
    },
    #[route("/wiki/:npub/:identifier")]
    WikiDetail { npub: String, identifier: String },
    #[route("/wiki/:slug?:prefer")]
    WikiSlug { slug: String, prefer: Option<String> },
    #[route("/wiki/author/:pubkey")]
    WikiAuthor { pubkey: String },
    #[route("/publications")]
    PublicationsHome {},
    #[route("/publications/new?:edit")]
    PublicationNew { edit: Option<String> },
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
    #[route("/calendar/new?:edit_naddr&:g&:date&:time&:duplicate")]
    CalendarEventNew {
        edit_naddr: Option<String>,
        g: Option<String>,
        date: Option<String>,
        time: Option<String>,
        duplicate: Option<String>,
    },
    #[cfg(feature = "marketplace")]
    #[route("/marketplace?:..query")]
    ShopHome { query: ShopBrowseQuery },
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
    #[route("/marketplace/shipping/policy")]
    ShopShippingPolicy {},
    #[cfg(feature = "marketplace")]
    #[route("/marketplace/search?:q")]
    ShopSearch { q: String },
    #[cfg(feature = "marketplace")]
    #[route("/marketplace/merchants")]
    ShopMerchants {},
    #[cfg(feature = "marketplace")]
    #[route("/marketplace/store/:npub")]
    ShopStorefront { npub: String },
    #[cfg(feature = "marketplace")]
    #[route("/marketplace/collections")]
    ShopCollections {},
    #[cfg(feature = "marketplace")]
    #[route("/marketplace/events")]
    ShopEvents {},
    #[cfg(feature = "marketplace")]
    #[route("/marketplace/events/new")]
    ShopEventNew {},
    #[cfg(feature = "marketplace")]
    #[route("/marketplace/events/:naddr")]
    ShopEventDetail { naddr: String },
    #[cfg(feature = "marketplace")]
    #[route("/marketplace/legacy")]
    ShopLegacy {},
    #[cfg(feature = "marketplace")]
    #[route("/marketplace/legacy/stall/:naddr")]
    ShopLegacyStall { naddr: String },
    #[route("/notifications")]
    Notifications {},
    #[route("/pending")]
    PublishQueue {},
    #[route("/bookmarks")]
    Bookmarks {},
    #[route("/dms")]
    DMs {},
    #[route("/marmot")]
    MarmotHome {},
    #[route("/marmot/new")]
    MarmotNew {},
    #[route("/marmot/devices")]
    MarmotDevices {},
    #[route("/marmot/:group_id")]
    MarmotGroup { group_id: String },
    #[route("/marmot/:group_id/info")]
    MarmotGroupInfo { group_id: String },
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
    #[cfg(any(
        feature = "cashu",
        feature = "scruple",
        feature = "bch",
        feature = "btc",
        feature = "spark"
    ))]
    #[route("/wallet?:asset&:wallet&:tab&:uri")]
    WalletHub {
        asset: Option<String>,
        wallet: Option<String>,
        tab: Option<String>,
        uri: Option<String>,
    },
    #[cfg(feature = "cashu")]
    #[route("/cashuwallet")]
    CashuWallet {},
    #[cfg(feature = "scruple")]
    #[route("/scruplewallet?:tab&:uri")]
    ScrupleWallet { tab: Option<String>, uri: Option<String> },
    #[cfg(feature = "bch")]
    #[route("/bchwallet?:tab")]
    BchWallet { tab: Option<String> },
    #[cfg(feature = "spark")]
    #[route("/sparkwallet?:tab")]
    SparkWallet { tab: Option<String> },
    #[route("/notes/new?:quote")]
    NoteNew { quote: Option<String> },
    #[route("/articles/new?:edit")]
    ArticleNew { edit: Option<String> },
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
    #[route("/lists/quiet-follows")]
    ListsQuietFollows {},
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
    #[route("/sites")]
    SitesHome {},
    #[route("/sites/new")]
    SiteNew {},
    #[route("/sites/open/:address")]
    SiteBrowser { address: String },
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
    #[route("/bible/:translation/:book/:chapter?:verse")]
    BibleChapter {
        translation: String,
        book: String,
        chapter: u32,
        verse: Option<u32>,
    },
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
    #[route("/quran/:surah?:ayah")]
    QuranSurah { surah: u32, ayah: Option<u32> },
    #[route("/highlights?:source&:tag")]
    Highlights {
        source: Option<String>,
        tag: Option<String>,
    },
    #[route("/highlights/new?:url&:quote&:source_addr&:source_event")]
    HighlightNew {
        url: Option<String>,
        quote: Option<String>,
        source_addr: Option<String>,
        source_event: Option<String>,
    },
    #[cfg(feature = "ai_chat")]
    #[route("/ai-chat")]
    AIChat {},
    #[route("/settings")]
    Settings {},
    #[route("/settings/account")]
    SettingsAccount {},
    #[route("/settings/appearance")]
    SettingsAppearance {},
    #[route("/settings/notifications")]
    SettingsNotifications {},
    #[route("/settings/messages")]
    SettingsMessages {},
    #[route("/settings/trust")]
    SettingsTrust {},
    #[route("/settings/safety")]
    SettingsSafety {},
    #[route("/settings/privacy")]
    SettingsPrivacy {},
    #[route("/settings/apps")]
    SettingsApps {},
    #[route("/settings/system")]
    SettingsSystem {},
    #[cfg(feature = "ai_chat")]
    #[route("/settings/ai")]
    SettingsAi {},
    #[route("/settings/blocklist")]
    SettingsBlocklist {},
    #[route("/settings/downloads")]
    SettingsDownloads {},
    #[route("/settings/muted")]
    SettingsMuted {},
    #[route("/settings/payments")]
    SettingsPayments {},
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
    #[route("/places/osm/:osm_type/:osm_id")]
    OsmPlace { osm_type: String, osm_id: u64 },
    #[cfg(feature = "places")]
    #[route("/places/list/:naddr")]
    PlaceGuide { naddr: String },
    #[cfg(feature = "places")]
    #[route("/places/map")]
    PlacesMap {},
    #[cfg(feature = "places")]
    #[route("/deflock")]
    DeflockHome {},
    #[route("/games")]
    GamesHub {},
    #[route("/games/view/:naddr")]
    GameDetail { naddr: String },
    #[route("/games/submit")]
    GameSubmit {},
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
    #[route("/open?:uri")]
    ProtocolOpen { uri: Option<String> },
    #[route("/share?:id&:title&:text&:url")]
    ShareIntake {
        id: Option<String>,
        title: Option<String>,
        text: Option<String>,
        url: Option<String>,
    },
    #[route("/share-target?:title&:text&:url")]
    ShareTargetFallback {
        title: Option<String>,
        text: Option<String>,
        url: Option<String>,
    },
    #[route("/:address")]
    AddressViewer { address: String },
}
}

pub use route_def::Route;

#[cfg_attr(not(feature = "mobile_platform"), allow(dead_code))]
fn note_back_target(current_route: &Route) -> Option<Route> {
    let (note_id, from_voice) = match current_route {
        Route::Note {
            note_id,
            from_voice,
        } => (note_id.as_str(), from_voice.as_deref()),
        Route::AddressViewer { address } => (address.as_str(), None),
        _ => return None,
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

    if matches!(current_route, Route::AddressViewer { .. }) {
        return None;
    }

    if from_voice == Some("true") {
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

/// Maps a NIP-19 `naddr` or kind-hinted `nevent` on `Route::AddressViewer` to its
/// owning [`Section`] so sidebar highlight, `+` keystone, and Back fallback preserve
/// vertical context across knowledge-base and code entities.
fn section_for_address(address: &str) -> Section {
    use nostr_sdk::prelude::{FromBech32, Nip19};
    let clean = nostrblue_protocol::deep_links::without_any_nostr_scheme(address);
    let kind_opt = match Nip19::from_bech32(clean) {
        Ok(Nip19::Coordinate(coord)) => Some(coord.coordinate.kind.as_u16()),
        Ok(Nip19::Event(ev)) => ev.kind.map(|k| k.as_u16()),
        _ => crate::utils::nips::nip19::parse_naddr(clean)
            .ok()
            .map(|p| p.kind),
    };
    match kind_opt {
        Some(30818) => Section::Wiki,
        Some(30040 | 30041 | 30045) => Section::Publications,
        Some(30817) => Section::Nips,
        Some(30..=33) => Section::Citations,
        Some(34550) => Section::Communities,
        Some(15128 | 35128 | 5128 | 15129 | 35129 | 5129) => Section::Sites,
        #[cfg(feature = "nests")]
        Some(30312) => Section::Nests,
        #[cfg(feature = "code_hosting")]
        Some(1337 | 1617 | 1618 | 1619 | 1621 | 9805 | 30617 | 30618) => Section::Code,
        #[cfg(feature = "mostro")]
        Some(38383) => Section::Mostro,
        _ => Section::Home,
    }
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
    /// Explore.
    Explore,
    Maps,
    #[cfg_attr(not(feature = "places"), allow(dead_code))]
    Places,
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
    /// Saved Nostr event bookmarks and NIP-51 collections.
    Bookmarks,
    /// NIP-84 Highlights social reading & discovery hub.
    Highlights,
    /// NIP-B0 web link bookmarks library.
    WebBookmarks,
    /// General NIP-89/NIP-90 DVM discovery hub.
    Dvm,
    /// AI chat workspace.
    #[cfg_attr(not(feature = "ai_chat"), allow(dead_code))]
    AIChat,
    DMs,
    /// Standalone Marmot MLS end-to-end encrypted messaging workspace (`/marmot`).
    Marmot,
    Photos,
    VoiceMessages,
    Polls,
    Workouts,
    /// Unified multi-currency `/wallet` hub (FOSS builds only).
    #[cfg_attr(
        not(any(
            feature = "cashu",
            feature = "scruple",
            feature = "bch",
            feature = "btc",
            feature = "spark"
        )),
        allow(dead_code)
    )]
    WalletHub,
    Lists,
    Blossom,
    Sites,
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
                | Self::Places
                | Self::Articles
                | Self::DMs
                | Self::Marmot
                | Self::Videos
                | Self::VideosLive
                | Self::WalletHub
                | Self::Music
                | Self::Podcast
                | Self::Radio
                | Self::Nests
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
                | Self::Sites
                | Self::Games
                | Self::Chess
                | Self::Faith
                | Self::Weather
                | Self::Topics
                | Self::ZapGoals
                | Self::WebBookmarks
                | Self::Highlights
                | Self::Workouts
                | Self::Lists
                | Self::Dvm
                | Self::AIChat
                | Self::Settings
                | Self::Relays
        )
    }
}

impl Route {
    /// The section a route belongs to.
    pub fn section(&self) -> Section {
        match self {
        Route::Home { .. } | Route::Search { .. } | Route::NoteNew { .. } | Route::Profile { .. }
            | Route::Note { .. } | Route::Hashtag { .. } | Route::Nip19Handler { .. }
            | Route::ProtocolOpen { .. } | Route::ShareIntake { .. } | Route::ShareTargetFallback { .. }
            | Route::Terms { .. } | Route::Privacy { .. } | Route::Cookies { .. } | Route::Csae { .. }
            | Route::About { .. } | Route::Welcome { .. } => Section::Home,
        Route::AddressViewer { address } => section_for_address(address),
        Route::Maps { .. } | Route::MapAlias { .. } => Section::Maps,
        Route::Explore { .. } => Section::Explore,
        #[cfg(feature = "places")]
        Route::PlacesHome { .. } | Route::OsmPlace { .. } | Route::PlaceGuide { .. } => Section::Places,
        #[cfg(feature = "places")]
        Route::PlacesMap { .. } | Route::DeflockHome { .. } => Section::Maps,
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
        Route::PodcastHome { .. } | Route::PodcastTrending { .. } | Route::PodcastEpisodeNew { .. }
            | Route::PodcastNostrDetail { .. }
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
            | Route::MostroNodeInfo { .. } | Route::MostroNotifications { .. }
            | Route::MostroAdminDisputes { .. } | Route::MostroAdminSolvers { .. }
            | Route::MostroAdminDisputeDetail { .. } => Section::Mostro,
        Route::Chats { .. } | Route::ChatNew { .. } | Route::ChatDetail { .. } => Section::Chats,
        Route::Communities { .. }
        | Route::CommunityNew { .. }
        | Route::CommunityPage { .. }
        | Route::CommunityPostDetail { .. } => Section::Communities,
        Route::Groups { .. } | Route::GroupNew { .. } | Route::GroupDetail { .. } => Section::Groups,
        Route::TopicsHome { .. } | Route::TopicsPopular { .. } | Route::TopicsBrowse { .. }
            | Route::TopicNewPost { .. } | Route::TopicCreate { .. } | Route::TopicSearch { .. }
            | Route::TopicDiscover { .. } | Route::TopicFeed { .. } | Route::TopicPostDetail { .. } => Section::Topics,
        Route::RecipesHome { .. } | Route::RecipesAll { .. } | Route::RecipeKitchen { .. }
            | Route::RecipeCookMode { .. } | Route::RecipeNew { .. }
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
            | Route::ShopShippingPolicy { .. } | Route::ShopSearch { .. }
            | Route::ShopMerchants { .. } | Route::ShopStorefront { .. }
            | Route::ShopCollections { .. } | Route::ShopEvents { .. }
            | Route::ShopEventNew { .. } | Route::ShopEventDetail { .. }
            | Route::ShopLegacy { .. } | Route::ShopLegacyStall { .. } => Section::Shop,
        Route::Notifications { .. } | Route::PublishQueue { .. } => Section::Standalone,
        Route::Highlights { .. } | Route::HighlightNew { .. } => Section::Highlights,
        Route::Bookmarks { .. } => Section::Bookmarks,
        Route::WebBookmarks { .. } => Section::WebBookmarks,
        Route::DVM { .. } => Section::Dvm,
        #[cfg(feature = "ai_chat")]
        Route::AIChat { .. } => Section::AIChat,
        Route::DMs { .. } => Section::DMs,
        Route::MarmotHome { .. }
        | Route::MarmotNew { .. }
        | Route::MarmotDevices { .. }
        | Route::MarmotGroup { .. }
        | Route::MarmotGroupInfo { .. } => Section::Marmot,
        Route::Photos { .. } | Route::PhotoDetail { .. } | Route::PhotoNew { .. }
            | Route::StoryNew { .. } => Section::Photos,
        Route::VoiceMessages { .. } | Route::VoiceMessageNew { .. }
            | Route::VoiceMessageDetail { .. } => Section::VoiceMessages,
        Route::Polls { .. } | Route::PollNew { .. } | Route::PollView { .. } => Section::Polls,
        Route::Workouts { .. } | Route::WorkoutNew { .. } | Route::WorkoutDetail { .. } => Section::Workouts,
        #[cfg(any(
            feature = "cashu",
            feature = "scruple",
            feature = "bch",
            feature = "btc",
            feature = "spark"
        ))]
        Route::WalletHub { .. } => Section::WalletHub,
        #[cfg(feature = "cashu")]
        Route::CashuWallet { .. } => Section::WalletHub,
        #[cfg(feature = "scruple")]
        Route::ScrupleWallet { .. } => Section::WalletHub,
        #[cfg(feature = "bch")]
        Route::BchWallet { .. } => Section::WalletHub,
        #[cfg(feature = "spark")]
        Route::SparkWallet { .. } => Section::WalletHub,
        Route::Lists { .. }
        | Route::ListsQuietFollows { .. }
        | Route::ListDetail { .. } => Section::Lists,
        Route::BlossomPage { .. } => Section::Blossom,
        Route::SitesHome { .. } | Route::SiteNew { .. } | Route::SiteBrowser { .. } => Section::Sites,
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
        Route::Settings { .. }
            | Route::SettingsAccount { .. }
            | Route::SettingsAppearance { .. }
            | Route::SettingsNotifications { .. }
            | Route::SettingsMessages { .. }
            | Route::SettingsTrust { .. }
            | Route::SettingsSafety { .. }
            | Route::SettingsPrivacy { .. }
            | Route::SettingsApps { .. }
            | Route::SettingsSystem { .. }
            | Route::SettingsBlocklist { .. }
            | Route::SettingsDownloads { .. }
            | Route::SettingsMuted { .. }
            | Route::SettingsPayments { .. }
            | Route::SettingsRelays { .. } => Section::Settings,
        #[cfg(feature = "ai_chat")]
        Route::SettingsAi { .. } => Section::Settings,
        #[cfg(feature = "mostro")]
        Route::SettingsMostro { .. } => Section::Settings,
        Route::RelayExplorer { .. } | Route::RelayDetail { .. } => Section::Relays,
        Route::AboutDonate { .. } | Route::ZapGoalsHome { .. } | Route::ZapGoalsNew { .. } => Section::ZapGoals,
        #[cfg(feature = "weather")]
        Route::WeatherHome { .. } | Route::WeatherSearch { .. } | Route::WeatherDetail { .. } => Section::Weather,
        Route::GamesHub { .. } | Route::GameDetail { .. } | Route::GameSubmit { .. } => Section::Games,
        #[cfg(feature = "chess")]
        Route::ChessHome { .. } | Route::ChessGameNew { .. } | Route::ChessGameDetail { .. }
            | Route::ChessPgnViewer { .. } => Section::Chess,
        }
    }

    /// Whether this route renders a dedicated composer screen (using
    /// `ComposerShell` or its own frosted sticky back-header) that owns the
    /// mobile top bar. Used by `Layout` to suppress the redundant shell header.
    pub fn is_composer(&self) -> bool {
        match self {
            Route::NoteNew { .. }
            | Route::ArticleNew { .. }
            | Route::PhotoNew {}
            | Route::StoryNew {}
            | Route::VideoNewLandscape {}
            | Route::VideoNewPortrait {}
            | Route::LiveStreamNew {}
            | Route::VoiceMessageNew {}
            | Route::PollNew {}
            | Route::WorkoutNew {}
            | Route::HighlightNew { .. }
            | Route::ZapGoalsNew {}
            | Route::MusicTrackNew {}
            | Route::MusicPlaylistNew {}
            | Route::RadioStationNew { .. }
            | Route::NipNew { .. }
            | Route::BadgeNew { .. }
            | Route::PackNew {}
            | Route::ChatNew {}
            | Route::MarmotNew {}
            | Route::CommunityNew { .. }
            | Route::GroupNew { .. }
            | Route::TopicNewPost {}
            | Route::TopicCreate {}
            | Route::RecipeNew {}
            | Route::RecipeFork { .. }
            | Route::PinBoardNew {}
            | Route::PinBoardEdit { .. }
            | Route::PinNew {}
            | Route::WikiNew { .. }
            | Route::PublicationNew { .. }
            | Route::CalendarEventNew { .. }
            | Route::SiteNew {}
            | Route::GameSubmit {} => true,
            #[cfg(feature = "podcasts")]
            Route::PodcastEpisodeNew {} => true,
            #[cfg(feature = "nests")]
            Route::NestCreate { .. } => true,
            #[cfg(feature = "code_hosting")]
            Route::CodeNew {}
            | Route::CodeSnippetNew {}
            | Route::CodeImport {}
            | Route::CodeIssueNew { .. }
            | Route::CodePullNew { .. }
            | Route::CodeDiscussionNew { .. }
            | Route::CodeRepoNewFile { .. }
            | Route::CodeRepoEditFile { .. } => true,
            #[cfg(feature = "mostro")]
            Route::MostroCreateOrder { .. } => true,
            #[cfg(feature = "marketplace")]
            Route::ShopProductNew {}
            | Route::ShopProductEdit { .. }
            | Route::ShopCollectionNew {}
            | Route::ShopShippingNew {}
            | Route::ShopShippingPolicy {}
            | Route::ShopEventNew {} => true,
            #[cfg(feature = "chess")]
            Route::ChessGameNew {} => true,
            _ => false,
        }
    }

    /// Whether the page takes the full width of the layout. Every wide
    /// section does, and so does a composer, whatever section it is opened
    /// from.
    pub fn is_wide_layout(&self) -> bool {
        self.is_composer() || self.section().is_wide()
    }

    /// Where the system back button goes from a page that has no history:
    /// the root of the page's section, or `None` when there is nothing
    /// behind it and the app is left.
    pub fn fallback_route(&self) -> Option<Route> {
        // Pages whose back target is not their section's root.
        match self {
            Route::Home { .. } | Route::Welcome {} => return None,
            Route::CommunityPostDetail { naddr, .. } => {
                return Some(Route::CommunityPage {
                    naddr: naddr.clone(),
                });
            }
            Route::Note { .. } => return note_back_target(self),
            Route::AddressViewer { address } => {
                #[cfg(feature = "nests")]
                if is_nest_naddr(address) {
                    return Some(Route::NestsHome {});
                }
                match section_for_address(address) {
                    #[cfg(feature = "code_hosting")]
                    Section::Code => return Some(Route::CodeHome {}),
                    Section::Wiki => return Some(Route::WikiHome {}),
                    Section::Publications => return Some(Route::PublicationsHome {}),
                    Section::Nips => return Some(Route::NipsHome {}),
                    Section::Citations => return Some(Route::CitationsHome {}),
                    Section::Communities => return Some(Route::Communities {}),
                    Section::Sites => return Some(Route::SitesHome {}),
                    _ => {}
                }
                if let Some(target) = note_back_target(self) {
                    return Some(target);
                }
                let _ = address;
            }
            #[cfg(feature = "places")]
            Route::PlacesMap { .. } => return Some(Route::PlacesHome {}),
            #[cfg(feature = "places")]
            Route::PlacesHome { .. } => return Some(Route::Explore { dvm: None }),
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
            #[cfg(feature = "places")]
            Section::Places => Route::PlacesHome {},
            #[cfg(not(feature = "places"))]
            Section::Places => Route::Explore { dvm: None },
            Section::Explore => Route::Explore { dvm: None },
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
            Section::Marmot => Route::MarmotHome {},
            Section::Communities => Route::Communities {},
            Section::Groups => Route::Groups {},
            Section::Topics => Route::TopicsHome {},
            Section::Recipes => Route::RecipesHome {},
            Section::PinBoards => Route::PinBoardsHome {},
            Section::Wiki => Route::WikiHome {},
            Section::Publications => Route::PublicationsHome {},
            Section::Calendar => Route::Calendar {},
            #[cfg(feature = "marketplace")]
            Section::Shop => Route::ShopHome {
                query: ShopBrowseQuery::default(),
            },
            #[cfg(not(feature = "marketplace"))]
            Section::Shop => return None,
            Section::Photos => Route::Photos {},
            Section::VoiceMessages => Route::VoiceMessages {},
            Section::Polls => Route::Polls {},
            Section::Workouts => Route::Workouts {},
            Section::Lists => Route::Lists {},
            Section::Highlights => Route::Highlights {
                source: None,
                tag: None,
            },
            Section::Sites => Route::SitesHome {},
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
            Section::Games => Route::GamesHub {},
            #[cfg(feature = "chess")]
            Section::Chess => Route::ChessHome {},
            #[cfg(not(feature = "chess"))]
            Section::Chess => return None,
            // Pages that are their whole section: nothing is behind them.
            Section::Trending
            | Section::Events
            | Section::Standalone
            | Section::Bookmarks
            | Section::WebBookmarks
            | Section::Dvm
            | Section::AIChat
            | Section::DMs
            | Section::WalletHub
            | Section::Blossom => return None,
        };
        (root != *self).then_some(root)
    }

    /// Whether this route renders its own mobile header (suppressing the
    /// default shell top bar on narrow viewports). Dynamic runtime flags
    /// (`ADDRESS_FULL_VIEWPORT_MODE`, `ADDRESS_CUSTOM_HEADER_ACTIVE`,
    /// `VIDEO_CUSTOM_HEADER_ACTIVE`) are layered on top by `layout.rs`.
    pub fn has_custom_mobile_header(&self) -> bool {
        if self.is_composer() || matches!(self.section(), Section::Settings | Section::Relays) {
            return true;
        }
        if let Route::AddressViewer { address } = self {
            let clean = nostrblue_protocol::deep_links::without_any_nostr_scheme(address);
            let lower = clean.to_ascii_lowercase();
            if lower.starts_with("npub1") || lower.starts_with("nprofile1") {
                return true;
            }
        }
        #[cfg(feature = "weather")]
        if matches!(self, Route::WeatherHome {} | Route::WeatherDetail { .. }) {
            return true;
        }
        #[cfg(feature = "ai_chat")]
        if matches!(self, Route::AIChat {}) {
            return true;
        }
        #[cfg(feature = "nests")]
        if matches!(
            self,
            Route::NestsHome {} | Route::NestServers {} | Route::NestDetail { .. }
        ) {
            return true;
        }
        #[cfg(feature = "marketplace")]
        if matches!(
            self,
            Route::ShopHome { .. }
                | Route::ShopMerchants {}
                | Route::ShopStorefront { .. }
                | Route::ShopCollections {}
                | Route::ShopEvents {}
                | Route::ShopEventDetail { .. }
                | Route::ShopLegacy {}
                | Route::ShopLegacyStall { .. }
                | Route::ShopSearch { .. }
                | Route::ShopMerchant {}
                | Route::ShopOrders {}
                | Route::ShopMerchantOrders {}
                | Route::ShopProductDetail { .. }
                | Route::ShopCollection { .. }
                | Route::ShopCart {}
                | Route::ShopCheckout {}
        ) {
            return true;
        }
        #[cfg(feature = "code_hosting")]
        if matches!(
            self,
            Route::CodeHome {}
                | Route::CodeExplore {}
                | Route::CodeRepositories {}
                | Route::CodeSnippets {}
                | Route::CodeGlobalIssues {}
                | Route::CodeGlobalPulls {}
                | Route::CodeStars {}
                | Route::CodeBounties {}
                | Route::CodePages {}
                | Route::CodeNotifications {}
                | Route::CodeSettings {}
                | Route::CodeSearch { .. }
                | Route::CodeNew {}
                | Route::CodeImport {}
                | Route::CodeSnippetNew {}
                | Route::CodeIssueNew { .. }
                | Route::CodePullNew { .. }
                | Route::CodeDiscussionNew { .. }
                | Route::CodeRepo { .. }
                | Route::CodeRepoTree { .. }
                | Route::CodeRepoBlob { .. }
                | Route::CodeRepoCommits { .. }
                | Route::CodeRepoCommit { .. }
                | Route::CodeRepoCompare { .. }
                | Route::CodeRepoBlame { .. }
                | Route::CodeRepoIssues { .. }
                | Route::CodeRepoPulls { .. }
                | Route::CodeRepoProjects { .. }
                | Route::CodeRepoDiscussions { .. }
                | Route::CodeRepoReleases { .. }
                | Route::CodeRepoInsights { .. }
                | Route::CodeRepoArchitecture { .. }
                | Route::CodeRepoPages { .. }
                | Route::CodeRepoSettings { .. }
                | Route::CodeRepoUpload { .. }
                | Route::CodeRepoNewFile { .. }
                | Route::CodeRepoEditFile { .. }
                | Route::CodeIssueDetail { .. }
                | Route::CodePullDetail { .. }
                | Route::CodeDiscussionDetail { .. }
                | Route::CodeSnippetDetail { .. }
                | Route::CodeUserProfile { .. }
        ) {
            return true;
        }
        #[cfg(feature = "places")]
        if matches!(
            self,
            Route::PlacesHome {} | Route::OsmPlace { .. } | Route::PlaceGuide { .. }
        ) {
            return true;
        }
        #[cfg(feature = "chess")]
        if matches!(self, Route::ChessHome {} | Route::ChessGameDetail { .. }) {
            return true;
        }
        #[cfg(feature = "mostro")]
        if matches!(
            self,
            Route::MostroHome {}
                | Route::MostroMyTrades {}
                | Route::MostroNodeInfo {}
                | Route::MostroNotifications {}
                | Route::MostroOrderDetail { .. }
                | Route::MostroTradeDetail { .. }
                | Route::MostroCreateOrder { .. }
                | Route::MostroAdminDisputes {}
                | Route::MostroAdminDisputeDetail { .. }
                | Route::MostroAdminSolvers {}
                | Route::SettingsMostro {}
        ) {
            return true;
        }
        #[cfg(any(
            feature = "cashu",
            feature = "scruple",
            feature = "bch",
            feature = "btc",
            feature = "spark"
        ))]
        if matches!(self, Route::WalletHub { .. }) {
            return true;
        }
        #[cfg(feature = "cashu")]
        if matches!(self, Route::CashuWallet {}) {
            return true;
        }
        #[cfg(feature = "scruple")]
        if matches!(self, Route::ScrupleWallet { .. }) {
            return true;
        }
        #[cfg(feature = "bch")]
        if matches!(self, Route::BchWallet { .. }) {
            return true;
        }
        #[cfg(feature = "spark")]
        if matches!(self, Route::SparkWallet { .. }) {
            return true;
        }
        #[cfg(feature = "scripture")]
        if matches!(
            self,
            Route::FaithHome { .. }
                | Route::FaithBibleChapter { .. }
                | Route::FaithBibleSearch {}
                | Route::FaithQuranSurah { .. }
                | Route::FaithQuranSearch {}
        ) {
            return true;
        }
        #[cfg(feature = "podcasts")]
        if matches!(self, Route::PodcastHome {} | Route::PodcastTrending {}) {
            return true;
        }

        matches!(
            self,
            Route::Home { .. }
                | Route::Welcome {}
                | Route::Notifications {}
                | Route::PublishQueue {}
                | Route::Photos {}
                | Route::Videos {}
                | Route::VideosVerts {}
                | Route::VideosLive {}
                | Route::Bookmarks {}
                | Route::DMs {}
                | Route::MarmotHome {}
                | Route::MarmotNew {}
                | Route::MarmotDevices {}
                | Route::MarmotGroup { .. }
                | Route::MarmotGroupInfo { .. }
                | Route::Search { .. }
                | Route::Hashtag { .. }
                | Route::Trending { .. }
                | Route::Highlights { .. }
                | Route::Chats {}
                | Route::ChatDetail { .. }
                | Route::Groups {}
                | Route::GroupDetail { .. }
                | Route::Workouts {}
                | Route::WebBookmarks {}
                | Route::Polls {}
                | Route::VoiceMessages {}
                | Route::BadgesHome {}
                | Route::Explore { .. }
                | Route::DVM {}
                | Route::NipsHome {}
                | Route::NipDetail { .. }
                | Route::WikiHome {}
                | Route::WikiDetail { .. }
                | Route::WikiSlug { .. }
                | Route::WikiAuthor { .. }
                | Route::PublicationsHome {}
                | Route::PublicationDetail { .. }
                | Route::PublicationSearch { .. }
                | Route::CitationsHome {}
                | Route::CitationDetail { .. }
                | Route::Communities {}
                | Route::CommunityPage { .. }
                | Route::CommunityPostDetail { .. }
                | Route::PinBoardsHome {}
                | Route::UserPins {}
                | Route::PinBoardDetail { .. }
                | Route::RecipesHome {}
                | Route::RecipeKitchen {}
                | Route::RecipeCookMode { .. }
                | Route::RecipeChef { .. }
                | Route::RecipeDetail { .. }
                | Route::RecipesByTag { .. }
                | Route::RecipesAll {}
                | Route::Articles {}
                | Route::Events {}
                | Route::Calendar {}
                | Route::MusicHome {}
                | Route::MusicAlbums {}
                | Route::MusicArtists {}
                | Route::MusicLeaderboard {}
                | Route::RadioHome {}
                | Route::TopicsHome {}
                | Route::TopicFeed { .. }
                | Route::TopicPostDetail { .. }
                | Route::TopicsPopular {}
                | Route::TopicsBrowse {}
                | Route::TopicDiscover {}
                | Route::TopicSearch {}
                | Route::Lists {}
                | Route::ListsQuietFollows {}
                | Route::ListDetail { .. }
                | Route::Attestations { .. }
                | Route::BlossomPage {}
                | Route::SitesHome {}
                | Route::SiteBrowser { .. }
                | Route::SiteNew {}
                | Route::GamesHub {}
                | Route::GameDetail { .. }
                | Route::GameSubmit {}
                | Route::PacksHome {}
                | Route::ZapGoalsHome {}
                | Route::Maps { .. }
                | Route::MapAlias { .. }
                | Route::About {}
                | Route::AboutDonate {}
                | Route::Terms {}
                | Route::Privacy {}
                | Route::Cookies {}
                | Route::Csae {}
                | Route::ProtocolOpen { .. }
                | Route::ShareIntake { .. }
                | Route::ShareTargetFallback { .. }
        )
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
            Some(Route::ShopHome { query: super::ShopBrowseQuery::default() })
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
        assert!(Route::CommunityNew { naddr: None }.is_wide_layout());
        assert!(Route::CalendarEventNew { edit_naddr: None, g: None, date: None, time: None, duplicate: None }.is_wide_layout());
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
        assert!(Route::Articles {}.is_wide_layout());
        assert!(Route::ArticleNew { edit: None }.is_wide_layout());
        assert!(Route::NoteNew { quote: None }.is_wide_layout());
        for page in [
            Route::Home { list: String::new() },
            Route::Search { q: String::new() },
            Route::Notifications {},
        ] {
            assert!(!page.is_wide_layout());
        }
        #[cfg(feature = "ai_chat")]
        {
            assert!(Route::SettingsAi {}.is_wide_layout());
            assert!(Route::AIChat {}.is_wide_layout());
        }
        for page in [
            Route::Settings {},
            Route::SettingsNotifications {},
            Route::SettingsTrust {},
            Route::SettingsSafety {},
            Route::SettingsRelays {},
        ] {
            assert!(page.is_wide_layout());
        }
        assert!(Route::DVM {}.is_wide_layout());
        assert!(Route::WebBookmarks {}.is_wide_layout());
        assert!(!Route::Bookmarks {}.is_wide_layout());
    }

    /// A family is one section: its root, its pages, and the pages of a
    /// family nested in it.
    #[test]
    fn a_family_is_one_section() {
        assert_eq!(Route::Settings {}.section(), Section::Settings);
        assert_eq!(Route::SettingsNotifications {}.section(), Section::Settings);
        assert_eq!(Route::SettingsTrust {}.section(), Section::Settings);
        assert_eq!(Route::SettingsSafety {}.section(), Section::Settings);
        assert_eq!(Route::SettingsPrivacy {}.section(), Section::Settings);
        assert_eq!(Route::SettingsApps {}.section(), Section::Settings);
        assert_eq!(Route::SettingsSystem {}.section(), Section::Settings);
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
        assert_eq!(Route::CommunityNew { naddr: None }.section(), Section::Communities);
        assert_eq!(Route::CalendarEventNew { edit_naddr: None, g: None, date: None, time: None, duplicate: None }.section(), Section::Calendar);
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
            (Route::MusicRadio {}, Route::MusicHome {}),
            (Route::MusicLeaderboard {}, Route::MusicHome {}),
            (Route::CalendarEventNew { edit_naddr: None, g: None, date: None, time: None, duplicate: None }, Route::Calendar {}),
            (Route::RelayDetail { relay_id: String::new() }, Route::SettingsRelays {}),
            (Route::RelayExplorer {}, Route::SettingsRelays {}),
            (Route::Search { q: String::new() }, Route::Home { list: String::new() }),
        ] {
            assert_eq!(page.fallback_route(), Some(root), "{page:?}");
        }
        #[cfg(feature = "podcasts")]
        {
            assert_eq!(
                Route::PodcastEpisodeNew {}.fallback_route(),
                Some(Route::PodcastHome {})
            );
            assert!(Route::PodcastHome {}.fallback_route().is_none());
        }
        assert_eq!(Route::GameSubmit {}.fallback_route(), Some(Route::GamesHub {}));
        assert!(Route::GamesHub {}.fallback_route().is_none());
        #[cfg(feature = "chess")]
        {
            assert_eq!(Route::ChessGameNew {}.fallback_route(), Some(Route::ChessHome {}));
            assert_eq!(Route::ChessHome {}.fallback_route(), Some(Route::GamesHub {}));
        }
        #[cfg(feature = "places")]
        {
            assert_eq!(Route::PlacesMap {}.fallback_route(), Some(Route::PlacesHome {}));
            assert_eq!(
                Route::PlacesHome {}.fallback_route(),
                Some(Route::Explore { dvm: None })
            );
        }
        assert_eq!(
            Route::Explore {
                dvm: Some("naddr1example".to_string())
            }
            .fallback_route(),
            Some(Route::Explore { dvm: None })
        );
        for root in [
            Route::MusicHome {},
            Route::RadioHome {},
            Route::Calendar {},
            Route::Settings {},
            Route::Explore { dvm: None },
            Route::DVM {},
            Route::Bookmarks {},
            Route::WebBookmarks {},
        ] {
            assert!(root.fallback_route().is_none(), "{root:?}");
        }
    }

    #[test]
    fn custom_mobile_header_covers_map_alias_composers_and_profiles() {
        assert!(Route::Maps {
            query: super::MapQuery::default(),
        }
        .has_custom_mobile_header());
        assert!(Route::MapAlias {
            query: super::MapQuery::default(),
        }
        .has_custom_mobile_header());
        assert!(Route::AddressViewer {
            address: "npub1example".to_string(),
        }
        .has_custom_mobile_header());
        assert!(!Route::AddressViewer {
            address: "nevent1example".to_string(),
        }
        .has_custom_mobile_header());
        assert!(Route::NoteNew { quote: None }.has_custom_mobile_header());
        assert!(Route::SettingsRelays {}.has_custom_mobile_header());
        assert!(Route::ProtocolOpen { uri: None }.has_custom_mobile_header());
        assert!(Route::ShareIntake {
            id: None,
            title: None,
            text: None,
            url: None,
        }
        .has_custom_mobile_header());
        assert_eq!(
            Route::ShareIntake {
                id: None,
                title: None,
                text: None,
                url: None,
            }
            .fallback_route(),
            Some(Route::Home { list: String::new() })
        );
        assert_eq!(
            Route::ProtocolOpen { uri: None }.fallback_route(),
            Some(Route::Home { list: String::new() })
        );
    }

    #[test]
    fn test_all_route_paths_parse_via_route_from_str() {
        use nostrblue_core::route_paths as rp;
        use std::str::FromStr;

        let mut samples = vec![
            rp::home(),
            rp::home_list("devs"),
            rp::welcome(),
            rp::explore(None),
            rp::explore(Some("naddr1example")),
            rp::trending(Some("notes")),
            rp::search("nostr"),
            rp::profile("npub1example"),
            rp::note("note1example"),
            rp::note_from_voice("note1example"),
            rp::note_new(Some("nevent1example")),
            rp::hashtag("rust"),
            rp::nip19("nevent1example"),
            rp::address("naddr1example"),
            rp::protocol_open(Some("web+nostr:npub1example")),
            rp::share_intake(
                Some("batch1"),
                Some("Title"),
                Some("Body"),
                Some("https://example.com"),
            ),
            rp::share_target(),
            rp::notifications(),
            rp::publish_queue(),
            rp::bookmarks(),
            rp::dms(),
            rp::marmot(),
            rp::marmot_new(),
            rp::marmot_devices(),
            rp::marmot_group("deadbeef"),
            rp::marmot_group_info("deadbeef"),
            rp::blossom(),
            rp::lists(),
            rp::list_detail("my-list"),
            rp::settings(),
            rp::settings_account(),
            rp::settings_messages(),
            rp::settings_payments(),
            rp::settings_relays(),
            rp::relay_explorer(),
            rp::relay_detail("relay-example"),
            rp::articles(),
            rp::article_detail("naddr1example"),
            rp::article_new(Some("naddr1example")),
            rp::wiki_home(),
            rp::wiki_new(None, None, Some("nostr")),
            rp::wiki_detail("npub1example", "nostr"),
            rp::wiki_slug("nostr", None),
            rp::wiki_author("npub1example"),
            rp::publications_home(),
            rp::publication_new(None),
            rp::publication_search("bitcoin"),
            rp::publication_detail("naddr1example"),
            rp::citations_home(),
            rp::citation_detail("naddr1example"),
            rp::nips_home(),
            rp::nip_new(None),
            rp::nip_detail("01"),
            rp::highlights(None, None),
            rp::highlight_new(None, None, None, None),
            rp::music_home(),
            rp::music_tracks(),
            rp::music_albums(),
            rp::music_artists(),
            rp::music_playlists(),
            rp::music_radio(),
            rp::music_leaderboard(),
            rp::music_artist("artist1"),
            rp::music_album("album1"),
            rp::music_search("jazz"),
            rp::music_track_new(),
            rp::music_playlist_new(),
            rp::music_playlist_detail("naddr1example"),
            rp::music_rss_album(42),
            rp::music_rss_artist("band"),
            rp::music_track_detail("track1"),
            rp::radio_home(),
            rp::radio_station_new(None),
            rp::radio_station("naddr1example"),
            rp::videos(),
            rp::videos_verts(),
            rp::video_detail("vid1"),
            rp::videos_live(),
            rp::videos_live_tag("rust"),
            rp::live_stream_new(),
            rp::live_stream_detail("naddr1example"),
            rp::video_new_landscape(),
            rp::video_new_portrait(),
            rp::chats(),
            rp::chat_new(),
            rp::chat_detail("chan1"),
            rp::communities(),
            rp::community_new(None),
            rp::community_page("naddr1example"),
            rp::community_post_detail("naddr1example", "ev1"),
            rp::groups(),
            rp::group_new(None, None),
            rp::group_detail("relay-example", "grp1", None),
            rp::topics_home(),
            rp::topics_popular(),
            rp::topics_browse(),
            rp::topic_new_post(),
            rp::topic_create(),
            rp::topic_search(),
            rp::topic_discover(),
            rp::topic_feed("nostr"),
            rp::topic_post_detail("nostr", "ev1"),
            rp::events(),
            rp::calendar(),
            rp::calendar_event_detail("naddr1example", None),
            rp::calendar_event_new(None, None, None, None, None),
            rp::maps(),
            rp::recipes_home(),
            rp::recipe_detail("naddr1example"),
            rp::pinboards_home(),
            rp::pinboard_detail("naddr1example"),
            rp::badges_home(),
            rp::badge_detail("naddr1example"),
            rp::packs_home(),
            rp::pack_detail("naddr1example"),
            rp::photos(),
            rp::photo_detail("p1"),
            rp::polls(),
            rp::poll_view("poll1"),
            rp::sites_home(),
            rp::site_browser("naddr1example"),
            rp::games_hub(),
            rp::game_detail("naddr1example"),
            rp::zap_goals_home(),
            rp::attestations(None),
            rp::voice_messages(),
            rp::voice_message_detail("v1"),
            rp::workouts(),
            rp::workout_detail("w1"),
        ];

        #[cfg(feature = "scripture")]
        samples.extend([
            rp::faith_home(Some("bible")),
            rp::faith_bible_chapter("BSB", "JHN", 3, Some(16)),
            rp::faith_bible_search(),
            rp::faith_quran_search(),
            rp::faith_quran_surah(1, Some(1)),
        ]);

        #[cfg(feature = "ai_chat")]
        samples.extend([rp::ai_chat(), rp::settings_ai()]);

        #[cfg(feature = "podcasts")]
        samples.extend([
            rp::podcast_home(),
            rp::podcast_trending(),
            rp::podcast_episode_new(),
            rp::podcast_nostr_detail("naddr1example"),
            rp::podcast_rss_feed_detail("123"),
            rp::podcast_nostr_episode_detail("naddr1example"),
            rp::podcast_rss_episode_detail("123", "456"),
        ]);

        #[cfg(feature = "marketplace")]
        samples.extend([
            rp::shop_home(),
            rp::shop_product_detail("naddr1example"),
            rp::shop_product_new(),
            rp::shop_product_edit("naddr1example"),
            rp::shop_cart(),
            rp::shop_checkout(),
            rp::shop_orders(),
            rp::shop_merchant(),
            rp::shop_merchant_orders(),
            rp::shop_collection("naddr1example"),
            rp::shop_collection_new(),
            rp::shop_shipping_new(),
            rp::shop_shipping_policy(),
            rp::shop_search("coffee"),
            rp::shop_merchants(),
            rp::shop_storefront("npub1example"),
            rp::shop_collections(),
            rp::shop_events(),
            rp::shop_event_new(),
            rp::shop_event_detail("naddr1example"),
            rp::shop_legacy(),
            rp::shop_legacy_stall("naddr1example"),
        ]);

        #[cfg(feature = "code_hosting")]
        samples.extend([
            rp::code_home(),
            rp::code_new(),
            rp::code_stars(),
            rp::code_bounties(),
            rp::code_settings(),
            rp::code_global_issues(),
            rp::code_global_pulls(),
            rp::code_notifications(),
            rp::code_explore(),
            rp::code_repositories(),
            rp::code_snippets(),
            rp::code_snippet_new(),
            rp::code_snippet_detail("note1example"),
            rp::code_import(),
            rp::code_search("dioxus"),
            rp::code_repo("naddr1example"),
            rp::code_repo_sub("naddr1example", "commits"),
            rp::code_repo_commit("naddr1example", "deadbeef"),
            rp::code_repo_path("naddr1example", "tree", "main", &["src".to_string()]),
            rp::code_issue_detail("note1example"),
            rp::code_pull_detail("note1example"),
            rp::code_discussion_detail("note1example"),
            rp::code_user_profile("npub1example"),
            rp::code_pages(),
        ]);

        #[cfg(feature = "mostro")]
        samples.extend([
            rp::mostro_home(),
            rp::mostro_order_detail("naddr1example"),
            rp::mostro_trade_detail("ord1"),
            rp::mostro_create_order(None),
            rp::mostro_my_trades(),
            rp::mostro_node_info(),
            rp::mostro_notifications(),
            rp::mostro_admin_disputes(),
            rp::mostro_admin_solvers(),
            rp::mostro_admin_dispute_detail("disp1"),
            rp::settings_mostro(),
        ]);

        #[cfg(feature = "places")]
        samples.extend([
            rp::places_home(),
            rp::osm_place("node", 12345),
            rp::place_guide("naddr1example"),
            rp::places_map(),
            rp::deflock_home(),
        ]);

        #[cfg(feature = "nests")]
        samples.extend([rp::nests_home(), rp::nest_detail("naddr1example")]);

        #[cfg(feature = "chess")]
        samples.extend([rp::chess_home(), rp::chess_game_detail("game1")]);

        #[cfg(feature = "weather")]
        samples.push(rp::weather_home());

        #[cfg(feature = "cashu")]
        samples.push(rp::cashu_wallet());
        #[cfg(feature = "scruple")]
        samples.push(rp::scruple_wallet(Some("ecash"), None));
        #[cfg(feature = "bch")]
        samples.push(rp::bch_wallet(Some("overview")));
        #[cfg(feature = "spark")]
        samples.push(rp::spark_wallet(Some("overview")));

        for path in samples {
            assert!(
                Route::from_str(path.as_str()).is_ok(),
                "RoutePath failed Route::from_str: {}",
                path.as_str()
            );
        }
    }

    #[test]
    fn legacy_redirects_preserve_query_parameters() {
        #[cfg(any(feature = "mostro", feature = "scripture"))]
        use std::str::FromStr;

        #[cfg(feature = "mostro")]
        {
            assert_eq!(
                Route::from_str("/p2p/create?relist=ord42&currency=USD").unwrap(),
                Route::MostroCreateOrder {
                    relist: Some("ord42".to_string()),
                    currency: Some("USD".to_string()),
                }
            );
            assert_eq!(
                Route::from_str("/p2p/create").unwrap(),
                Route::MostroCreateOrder {
                    relist: None,
                    currency: None,
                }
            );
        }

        #[cfg(feature = "scripture")]
        {
            assert_eq!(
                Route::from_str("/bible/KJV/GEN/1?verse=3").unwrap(),
                Route::BibleChapter {
                    translation: "KJV".to_string(),
                    book: "GEN".to_string(),
                    chapter: 1,
                    verse: Some(3),
                }
            );
            assert_eq!(
                Route::from_str("/quran/2?ayah=255").unwrap(),
                Route::QuranSurah {
                    surah: 2,
                    ayah: Some(255),
                }
            );
        }
    }

    #[test]
    fn audio_routes_parse_optional_timestamp_query() {
        use nostrblue_core::route_paths as rp;
        use std::str::FromStr;

        // Clean query-less paths emit no trailing `?` and parse with `t: None`.
        let track_clean = rp::music_track_detail_at("track1", None);
        assert_eq!(track_clean.as_str(), "/music/track/track1");
        assert_eq!(
            Route::from_str(track_clean.as_str()).unwrap(),
            Route::MusicTrackDetail {
                track_id: "track1".to_string(),
                t: None,
            }
        );

        let track_ts = rp::music_track_detail_at("track1", Some(90));
        assert_eq!(track_ts.as_str(), "/music/track/track1?t=90");
        assert_eq!(
            Route::from_str(track_ts.as_str()).unwrap(),
            Route::MusicTrackDetail {
                track_id: "track1".to_string(),
                t: Some(90),
            }
        );
        assert_eq!(
            Route::from_str("/music/track/track1?t=invalid").unwrap(),
            Route::MusicTrackDetail {
                track_id: "track1".to_string(),
                t: None,
            }
        );

        #[cfg(feature = "podcasts")]
        {
            let nostr_clean = rp::podcast_nostr_episode_detail_at("naddr1example", None);
            assert_eq!(nostr_clean.as_str(), "/podcast/nostr/episode/naddr1example");
            assert_eq!(
                Route::from_str(nostr_clean.as_str()).unwrap(),
                Route::PodcastNostrEpisodeDetail {
                    naddr: "naddr1example".to_string(),
                    t: None,
                }
            );
            let nostr_ts = rp::podcast_nostr_episode_detail_at("naddr1example", Some(42));
            assert_eq!(
                nostr_ts.as_str(),
                "/podcast/nostr/episode/naddr1example?t=42"
            );
            assert_eq!(
                Route::from_str(nostr_ts.as_str()).unwrap(),
                Route::PodcastNostrEpisodeDetail {
                    naddr: "naddr1example".to_string(),
                    t: Some(42),
                }
            );

            let rss_clean = rp::podcast_rss_episode_detail_at("123", "456", None);
            assert_eq!(rss_clean.as_str(), "/podcast/rss/episode/123/456");
            assert_eq!(
                Route::from_str(rss_clean.as_str()).unwrap(),
                Route::PodcastRssEpisodeDetail {
                    podcast_id: "123".to_string(),
                    episode_id: "456".to_string(),
                    t: None,
                }
            );
            let rss_ts = rp::podcast_rss_episode_detail_at("123", "456", Some(125));
            assert_eq!(rss_ts.as_str(), "/podcast/rss/episode/123/456?t=125");
            assert_eq!(
                Route::from_str(rss_ts.as_str()).unwrap(),
                Route::PodcastRssEpisodeDetail {
                    podcast_id: "123".to_string(),
                    episode_id: "456".to_string(),
                    t: Some(125),
                }
            );
        }
    }
}
