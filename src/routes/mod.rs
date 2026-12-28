use dioxus::prelude::*;
mod map_query;
pub use map_query::MapQuery;
mod nav_link;
mod redirects;
mod sidebar_icons;
use nav_link::NavLink;
use redirects::*;
use sidebar_icons::render_sidebar_icon;
pub mod about;
pub mod about_donate;
pub mod address_viewer;
#[cfg(feature = "ai_chat")]
pub mod ai_chat_split;
pub mod knowledge_base_split;
pub mod attestations;
pub mod badges;
pub mod blossom;
#[cfg(feature = "scripture")]
pub mod faith_split;
pub mod bookmarks;
#[cfg(any(
    feature = "cashu",
    feature = "scruple",
    feature = "bch",
    feature = "spark"
))]
pub mod wallets_split;
pub mod social_spaces_split;
#[cfg(feature = "code_hosting")]
pub mod code_split;
pub mod cookies;
pub mod csae;
pub mod dms;
pub mod dvm;
pub mod events_places_split;
pub mod explore;
pub mod hashtag;
pub mod highlight_new;
pub mod highlights;
pub mod home;
mod list_detail;
mod lists;
pub mod audio_split;
#[cfg(feature = "nests")]
pub mod nests;
pub mod games;
pub mod note_new;
pub mod notifications;
#[cfg(feature = "mostro")]
pub mod mostro_split;
pub mod packs;
pub mod photo_new;
pub mod photos;
pub mod story_new;
pub mod pin;
pub mod polls;
pub mod publish_queue;
pub mod privacy;
pub mod workouts;
pub mod recipes;
pub mod relay_detail;
pub mod relay_explorer;
pub mod search;
pub mod settings;
#[cfg(feature = "marketplace")]
pub mod shop_split;
pub mod sites;
pub mod terms;
pub mod trending;
pub mod video_live_split;
pub mod voice;
#[cfg(feature = "weather")]
pub mod weather;
pub mod webbookmarks;
pub mod welcome;
pub mod zapgoals;
use about::About;
use about_donate::AboutDonate;
use address_viewer::AddressViewer;
#[cfg(feature = "ai_chat")]
use ai_chat_split::AIChat;
use knowledge_base_split::{
    ArticleNew, Articles, CitationsHome, NipDetail, NipNew, NipsHome, PublicationNew,
    PublicationSearch, PublicationsHome, WikiDetail, WikiHome, WikiNew, WikiSlug,
};
use attestations::Attestations;
use badges::{BadgeNew, BadgesHome};
#[cfg(feature = "scripture")]
use faith_split::{FaithBibleChapter, FaithBibleSearch, FaithHome, FaithQuranSearch, FaithQuranSurah};
use blossom::BlossomPage;
use bookmarks::Bookmarks;
#[cfg(feature = "cashu")]
use wallets_split::CashuWallet;
#[cfg(feature = "scruple")]
use wallets_split::ScrupleWallet;
#[cfg(feature = "bch")]
use wallets_split::BchWallet;
#[cfg(feature = "spark")]
use wallets_split::SparkWallet;
use social_spaces_split::{
    ChatDetail, ChatNew, Chats, Communities, CommunityNew, CommunityPostDetail, GroupDetail,
    GroupNew, Groups, TopicCreate, TopicDiscover, TopicFeed, TopicNewPost, TopicPostDetail,
    TopicSearch, TopicsBrowse, TopicsHome, TopicsPopular,
};
#[cfg(feature = "code_hosting")]
use code_split::{
    CodeBounties, CodeDiscussionNew, CodeExplore, CodeGlobalIssues, CodeGlobalPulls, CodeHome,
    CodeImport, CodeIssueNew, CodeNew, CodeNotifications, CodePages, CodePullNew,
    CodeRepoArchitecture, CodeRepoBlame, CodeRepoBlob, CodeRepoCommit, CodeRepoCommits,
    CodeRepoCompare, CodeRepoDiscussions, CodeRepoEditFile, CodeRepoInsights, CodeRepoIssues,
    CodeRepoNewFile, CodeRepoPages, CodeRepoProjects, CodeRepoPulls, CodeRepoReleases,
    CodeRepoSettings, CodeRepoTree, CodeRepoUpload, CodeRepositories, CodeSearch, CodeSettings,
    CodeSnippetNew, CodeSnippets, CodeStars, CodeUserProfile,
};
use games::{GameDetail, GameSubmit, GamesHub};
#[cfg(feature = "chess")]
use games::{ChessGameDetail, ChessGameNew, ChessHome};
use cookies::Cookies;
use csae::Csae;
use dms::DMs;
use dvm::DVM;
use events_places_split::{Calendar, CalendarEventDetail, CalendarEventNew, Events, Maps};
#[cfg(feature = "places")]
use events_places_split::{DeflockHome, OsmPlace, PlaceGuide, PlacesHome, PlacesMap};
use explore::Explore;
use hashtag::Hashtag;
use highlight_new::HighlightNew;
use highlights::Highlights;
use home::Home;
use list_detail::ListDetail;
use lists::{Lists, ListsQuietFollows};
use audio_split::{
    MusicAlbum, MusicAlbums, MusicArtist, MusicArtists, MusicHome, MusicLeaderboard,
    MusicPlaylistNew, MusicPlaylists, MusicRadio, MusicRssAlbum, MusicRssArtist, MusicSearch,
    MusicTrackDetail, MusicTrackNew, MusicTracks, RadioHome, RadioStationNew,
    SettingsDownloadsLazy as SettingsDownloads,
};
#[cfg(feature = "podcasts")]
use audio_split::{
    PodcastEpisodeNew, PodcastHome, PodcastRssEpisodeDetail, PodcastRssFeedDetail,
    PodcastTrending,
};
#[cfg(feature = "nests")]
use nests::{NestCreate, NestServers, NestsHome};
use note_new::NoteNew;
use notifications::Notifications;
#[cfg(feature = "mostro")]
use mostro_split::{
    MostroAdminDisputeDetail, MostroAdminDisputes, MostroAdminSolvers, MostroCreateOrder,
    MostroHome, MostroMyTrades, MostroNodeInfo, MostroNotifications, MostroOrderDetail,
    MostroTradeDetail, SettingsMostro,
};
use packs::{PackNew, PacksHome};
use photo_new::PhotoNew;
use photos::{Photos};
use story_new::StoryNew;
use pin::{PinBoardEdit, PinBoardNew, PinBoardsHome, PinNew, UserPins};
use polls::{PollNew, Polls};
use publish_queue::PublishQueue;
use workouts::{WorkoutDetail, WorkoutNew, WorkoutsHome as Workouts};
use privacy::Privacy;
use recipes::{
    RecipeChef, RecipeCookMode, RecipeFork, RecipeKitchen, RecipeNew, RecipesAll, RecipesByTag,
    RecipesHome,
};
use relay_detail::RelayDetail;
use relay_explorer::RelayExplorer;
use search::Search;
use settings::{
    Settings, SettingsAccount, SettingsAppearance, SettingsApps, SettingsBlocklist, SettingsMuted,
    SettingsNotifications, SettingsPrivacy, SettingsRelays, SettingsSafety, SettingsSystem,
    SettingsTrust,
};
#[cfg(any(
    feature = "cashu",
    feature = "scruple",
    feature = "bch",
    feature = "spark"
))]
use wallets_split::SettingsPaymentsLazy as SettingsPayments;
#[cfg(not(any(
    feature = "cashu",
    feature = "scruple",
    feature = "bch",
    feature = "spark"
)))]
use settings::SettingsPayments;
#[cfg(feature = "ai_chat")]
use settings::SettingsAi;
#[cfg(feature = "marketplace")]
pub use shop_split::ShopBrowseQuery;
#[cfg(feature = "marketplace")]
use shop_split::{
    ShopCart, ShopCheckout, ShopCollectionNew, ShopCollections, ShopEventDetail, ShopEventNew,
    ShopEvents, ShopHome, ShopLegacy, ShopLegacyStall, ShopMerchant, ShopMerchantOrders,
    ShopMerchants, ShopOrders, ShopProductEdit, ShopProductNew, ShopSearch, ShopShippingNew,
    ShopShippingPolicy, ShopStorefront,
};
use sites::{SiteBrowser, SiteNew, SitesHome};
use terms::Terms;
use trending::Trending;
use video_live_split::{
    LiveStreamNew, VideoNewLandscape, VideoNewPortrait, Videos, VideosLive, VideosLiveTag,
    VideosVerts,
};
use voice::{VoiceMessageNew, VoiceMessages};
#[cfg(feature = "weather")]
use weather::{WeatherDetail, WeatherHome, WeatherSearch};
use webbookmarks::WebBookmarks;
use welcome::Welcome;
use zapgoals::{ZapGoalsHome, ZapGoalsNew};

mod app_directory;
mod layout;
mod route_enum;
pub(crate) mod sidebar;
mod watchers;

pub use layout::Layout;
pub use route_enum::{Route, Section};
pub(crate) use sidebar::CurrentUserAvatar;
pub(crate) use sidebar::MobileMenuAvatarTrigger;
