use dioxus::prelude::*;
mod map_query;
pub use map_query::MapQuery;
pub use nostrblue_events_places::routes::maps;
use maps::Maps;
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
pub use nostrblue_knowledge_base::routes::articles;
pub mod attestations;
pub mod badges;
pub mod blossom;
#[cfg(feature = "scripture")]
pub mod faith_split;
pub mod bookmarks;
#[cfg(feature = "cashu")]
pub use nostrblue_wallets_ui::routes::cashu_wallet;
#[cfg(feature = "scruple")]
pub use nostrblue_wallets_ui::routes::scruple_wallet;
#[cfg(feature = "bch")]
pub use nostrblue_wallets_ui::routes::bch_wallet;
#[cfg(feature = "spark")]
pub use nostrblue_wallets_ui::routes::spark_wallet;
pub mod social_spaces_split;
pub use nostrblue_knowledge_base::routes::citations;
#[cfg(feature = "code_hosting")]
pub mod code_split;
pub mod cookies;
pub mod csae;
pub mod dms;
pub mod dvm;
pub use nostrblue_events_places::routes::events;
pub mod explore;
pub mod hashtag;
pub mod highlight_new;
pub mod highlights;
pub mod home;
mod list_detail;
mod lists;
pub use nostrblue_audio::routes::music;
#[cfg(feature = "nests")]
pub mod nests;
pub mod games;
pub use nostrblue_knowledge_base::routes::nips;
pub mod note_new;
pub mod notifications;
#[cfg(feature = "mostro")]
pub use nostrblue_mostro_ui::routes::mostro;
pub mod packs;
pub mod photo_new;
pub mod photos;
pub mod story_new;
pub mod pin;
#[cfg(feature = "podcasts")]
pub use nostrblue_audio::routes::podcast;
pub mod polls;
pub mod publish_queue;
pub mod privacy;
pub mod workouts;
pub use nostrblue_audio::routes::radio;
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
pub use nostrblue_knowledge_base::routes::wiki;
pub mod zapgoals;
#[cfg(feature = "places")]
pub use nostrblue_events_places::routes::places;
#[cfg(feature = "places")]
pub use nostrblue_events_places::routes::deflock;
use about::About;
use about_donate::AboutDonate;
use address_viewer::AddressViewer;
#[cfg(feature = "ai_chat")]
use ai_chat_split::AIChat;
use articles::{ArticleNew, Articles, PublicationNew, PublicationSearch, PublicationsHome};
use attestations::Attestations;
use badges::{BadgeNew, BadgesHome};
#[cfg(feature = "scripture")]
use faith_split::{FaithBibleChapter, FaithBibleSearch, FaithHome, FaithQuranSearch, FaithQuranSurah};
use blossom::BlossomPage;
use bookmarks::Bookmarks;
#[cfg(feature = "cashu")]
use cashu_wallet::CashuWallet;
#[cfg(feature = "scruple")]
use scruple_wallet::ScrupleWallet;
#[cfg(feature = "bch")]
use bch_wallet::BchWallet;
#[cfg(feature = "spark")]
use spark_wallet::SparkWallet;
use social_spaces_split::{
    ChatDetail, ChatNew, Chats, Communities, CommunityNew, CommunityPostDetail, GroupDetail,
    GroupNew, Groups, TopicCreate, TopicDiscover, TopicFeed, TopicNewPost, TopicPostDetail,
    TopicSearch, TopicsBrowse, TopicsHome, TopicsPopular,
};
use citations::{CitationsHome};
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
use events::{Calendar, CalendarEventDetail, CalendarEventNew, Events};
use explore::Explore;
use hashtag::Hashtag;
use highlight_new::HighlightNew;
use highlights::Highlights;
use home::Home;
use list_detail::ListDetail;
use lists::{Lists, ListsQuietFollows};
use music::{
    MusicAlbum, MusicAlbums, MusicArtist, MusicArtists, MusicHome, MusicLeaderboard, MusicPlaylistNew, MusicPlaylists, MusicRadio, MusicRssAlbum, MusicRssArtist, MusicSearch, MusicTrackDetail, MusicTrackNew, MusicTracks,
};
#[cfg(feature = "nests")]
use nests::{NestCreate, NestServers, NestsHome};
use nips::{NipDetail, NipNew, NipsHome};
use note_new::NoteNew;
use notifications::Notifications;
#[cfg(feature = "mostro")]
use mostro::{
    MostroAdminDisputeDetail, MostroAdminDisputes, MostroAdminSolvers, MostroCreateOrder,
    MostroHome, MostroMyTrades, MostroNodeInfo, MostroNotifications, MostroOrderDetail,
    MostroTradeDetail,
};
use packs::{PackNew, PacksHome};
use photo_new::PhotoNew;
use photos::{Photos};
use story_new::StoryNew;
use pin::{PinBoardEdit, PinBoardNew, PinBoardsHome, PinNew, UserPins};
#[cfg(feature = "podcasts")]
use podcast::{
    PodcastEpisodeNew, PodcastHome, PodcastRssEpisodeDetail, PodcastRssFeedDetail, PodcastTrending,
};
use polls::{PollNew, Polls};
use publish_queue::PublishQueue;
use workouts::{WorkoutDetail, WorkoutNew, WorkoutsHome as Workouts};
use privacy::Privacy;
use radio::{RadioHome, RadioStationNew};
use recipes::{
    RecipeChef, RecipeCookMode, RecipeFork, RecipeKitchen, RecipeNew, RecipesAll, RecipesByTag,
    RecipesHome,
};
use relay_detail::RelayDetail;
use relay_explorer::RelayExplorer;
use search::Search;
use settings::{
    Settings, SettingsAccount, SettingsAppearance, SettingsApps, SettingsBlocklist,
    SettingsDownloads, SettingsMuted, SettingsNotifications, SettingsPayments, SettingsPrivacy,
    SettingsRelays, SettingsSafety, SettingsSystem, SettingsTrust,
};
#[cfg(feature = "ai_chat")]
use settings::SettingsAi;
#[cfg(feature = "mostro")]
use settings::SettingsMostro;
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
use wiki::{WikiDetail, WikiHome, WikiNew, WikiSlug};
use zapgoals::{ZapGoalsHome, ZapGoalsNew};
#[cfg(feature = "places")]
use places::{OsmPlace, PlaceGuide, PlacesHome, PlacesMap};
#[cfg(feature = "places")]
use deflock::DeflockHome;

mod app_directory;
mod layout;
mod route_enum;
pub(crate) mod sidebar;
mod watchers;

pub use layout::Layout;
pub use route_enum::{Route, Section};
pub(crate) use sidebar::CurrentUserAvatar;
pub(crate) use sidebar::MobileMenuAvatarTrigger;
