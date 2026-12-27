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
pub use nostrblue_ai_chat::routes as ai_chat;
pub use nostrblue_knowledge_base::routes::articles;
pub mod attestations;
pub mod badges;
pub mod blossom;
#[cfg(feature = "scripture")]
pub use nostrblue_faith::routes as faith;
pub mod bookmarks;
#[cfg(feature = "cashu")]
pub use nostrblue_wallets_ui::routes::cashu_wallet;
#[cfg(feature = "scruple")]
pub use nostrblue_wallets_ui::routes::scruple_wallet;
#[cfg(feature = "bch")]
pub use nostrblue_wallets_ui::routes::bch_wallet;
#[cfg(feature = "spark")]
pub use nostrblue_wallets_ui::routes::spark_wallet;
pub use nostrblue_social_spaces::routes::chats;
pub use nostrblue_knowledge_base::routes::citations;
#[cfg(feature = "code_hosting")]
pub use nostrblue_code::routes::code;
pub use nostrblue_social_spaces::routes::community;
pub mod cookies;
pub mod csae;
pub mod dms;
pub mod dvm;
pub use nostrblue_events_places::routes::events;
pub mod explore;
pub use nostrblue_social_spaces::routes::groups;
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
pub use nostrblue_shop::routes as shop;
pub mod sites;
pub mod terms;
pub use nostrblue_social_spaces::routes::topics;
pub mod trending;
pub use nostrblue_video_live::routes::video;
pub use nostrblue_video_live::routes::video_new_landscape;
pub use nostrblue_video_live::routes::video_new_portrait;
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
use ai_chat::AIChat;
use articles::{ArticleNew, Articles, PublicationNew, PublicationSearch, PublicationsHome};
use attestations::Attestations;
use badges::{BadgeNew, BadgesHome};
#[cfg(feature = "scripture")]
use faith::{FaithBibleChapter, FaithBibleSearch, FaithHome, FaithQuranSearch, FaithQuranSurah};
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
use chats::{ChatDetail, ChatNew, Chats};
use citations::{CitationsHome};
#[cfg(feature = "code_hosting")]
use code::{
    CodeBounties, CodeDiscussionNew, CodeExplore, CodeGlobalIssues, CodeGlobalPulls, CodeHome, CodeImport, CodeIssueNew, CodeNew, CodeNotifications, CodePages, CodePullNew, CodeRepoArchitecture, CodeRepoBlame, CodeRepoBlob, CodeRepoCommit, CodeRepoCommits, CodeRepoCompare, CodeRepoDiscussions, CodeRepoEditFile, CodeRepoInsights, CodeRepoIssues, CodeRepoNewFile, CodeRepoPages, CodeRepoProjects, CodeRepoPulls, CodeRepoReleases, CodeRepoSettings, CodeRepoTree, CodeRepoUpload, CodeRepositories, CodeSearch, CodeSettings, CodeSnippetNew, CodeSnippets, CodeStars,
};
#[cfg(feature = "code_hosting")]
use crate::components::viewers::CodeProfileViewer as CodeUserProfile;
use community::{Communities, CommunityNew, CommunityPostDetail};
use games::{GameDetail, GameSubmit, GamesHub};
#[cfg(feature = "chess")]
use games::{ChessGameDetail, ChessGameNew, ChessHome};
use groups::{GroupDetail, GroupNew, Groups};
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
pub use shop::ShopBrowseQuery;
#[cfg(feature = "marketplace")]
use shop::{
    ShopCart, ShopCheckout, ShopCollectionNew, ShopCollections, ShopEventDetail, ShopEventNew,
    ShopEvents, ShopHome, ShopLegacy, ShopLegacyStall, ShopMerchant, ShopMerchantOrders,
    ShopMerchants, ShopOrders, ShopProductEdit, ShopProductNew, ShopSearch, ShopShippingNew,
    ShopShippingPolicy, ShopStorefront,
};
use sites::{SiteBrowser, SiteNew, SitesHome};
use terms::Terms;
use topics::{TopicCreate, TopicDiscover, TopicFeed, TopicNewPost, TopicPostDetail, TopicSearch, TopicsBrowse, TopicsHome, TopicsPopular};
use trending::Trending;
use video::{LiveStreamNew, Videos, VideosLive, VideosLiveTag, VideosVerts};
use video_new_landscape::VideoNewLandscape;
use video_new_portrait::VideoNewPortrait;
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
