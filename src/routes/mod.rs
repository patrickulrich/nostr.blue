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
#[cfg(feature = "ai_chat")]
pub mod ai_chat;
pub mod articles;
pub mod attestations;
pub mod badges;
#[cfg(feature = "scripture")]
pub mod bible;
pub mod blossom;
#[cfg(feature = "scripture")]
pub mod quran;
pub mod bookmarks;
#[cfg(feature = "cashu")]
pub mod cashu_wallet;
pub mod chats;
pub mod citations;
#[cfg(feature = "code_hosting")]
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
#[cfg(feature = "nests")]
pub mod nests;
#[cfg(feature = "chess")]
pub mod games;
pub mod nips;
pub mod note_new;
pub mod notifications;
#[cfg(feature = "mostro")]
pub mod mostro;
pub mod packs;
pub mod photo_new;
pub mod photos;
pub mod story_new;
pub mod pin;
#[cfg(feature = "podcasts")]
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
#[cfg(feature = "marketplace")]
pub mod shop;
pub mod terms;
pub mod topics;
pub mod trending;
pub mod video;
pub mod video_new_landscape;
pub mod video_new_portrait;
pub mod voice;
#[cfg(feature = "weather")]
pub mod weather;
pub mod webbookmarks;
pub mod welcome;
pub mod wiki;
pub mod zapgoals;
#[cfg(feature = "places")]
pub mod places;
#[cfg(feature = "places")]
pub mod deflock;
use about::About;
use about_donate::AboutDonate;
use address_viewer::AddressViewer;
#[cfg(feature = "ai_chat")]
use ai_chat::AIChat;
use articles::{ArticleNew, Articles, PublicationNew, PublicationSearch, PublicationsHome};
use attestations::Attestations;
use badges::{BadgeNew, BadgesHome};
#[cfg(feature = "scripture")]
use bible::{BibleChapter, BibleHome, BibleSearch};
#[cfg(feature = "scripture")]
use quran::{QuranHome, QuranSearch, QuranSurah};
use blossom::BlossomPage;
use bookmarks::Bookmarks;
#[cfg(feature = "cashu")]
use cashu_wallet::CashuWallet;
use chats::{ChatDetail, ChatNew, Chats};
use citations::{CitationsHome};
#[cfg(feature = "code_hosting")]
use code::{
    CodeBounties, CodeDiscussionNew, CodeExplore, CodeGlobalIssues, CodeGlobalPulls, CodeHome, CodeImport, CodeIssueNew, CodeNew, CodeNotifications, CodePages, CodePullNew, CodeRepoArchitecture, CodeRepoBlame, CodeRepoBlob, CodeRepoCommit, CodeRepoCommits, CodeRepoCompare, CodeRepoDiscussions, CodeRepoEditFile, CodeRepoInsights, CodeRepoIssues, CodeRepoNewFile, CodeRepoPages, CodeRepoProjects, CodeRepoPulls, CodeRepoReleases, CodeRepoSettings, CodeRepoTree, CodeRepoUpload, CodeRepositories, CodeSearch, CodeSettings, CodeSnippetNew, CodeSnippets, CodeStars,
};
use community::{Communities, CommunityNew};
#[cfg(feature = "chess")]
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
#[cfg(feature = "nests")]
use nests::{NestCreate, NestServers, NestsHome};
use nips::{NipDetail, NipNew, NipsHome};
use note_new::NoteNew;
use notifications::Notifications;
#[cfg(feature = "mostro")]
use mostro::{
    MostroAdminDisputeDetail, MostroAdminDisputes, MostroAdminSolvers, MostroCreateOrder,
    MostroHome, MostroMyTrades, MostroNotifications, MostroOrderDetail, MostroTradeDetail,
};
use packs::{PackNew, PacksHome};
use photo_new::PhotoNew;
use photos::{Photos};
use story_new::StoryNew;
use pin::{PinBoardEdit, PinBoardNew, PinBoardsHome, PinNew, UserPins};
#[cfg(feature = "podcasts")]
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
use settings::{Settings, SettingsBlocklist, SettingsDownloads, SettingsMuted, SettingsRelays};
#[cfg(feature = "ai_chat")]
use settings::SettingsAi;
#[cfg(feature = "mostro")]
use settings::SettingsMostro;
#[cfg(feature = "marketplace")]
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
#[cfg(feature = "weather")]
use weather::{WeatherDetail, WeatherHome, WeatherSearch};
use webbookmarks::WebBookmarks;
use welcome::Welcome;
use wiki::{WikiDetail, WikiHome, WikiNew, WikiSlug};
use zapgoals::{ZapGoalsHome, ZapGoalsNew};
#[cfg(feature = "places")]
use places::{PlacesHome, PlacesMap};
#[cfg(feature = "places")]
use deflock::DeflockHome;

mod layout;
mod route_enum;
mod sidebar;
mod watchers;

pub use layout::Layout;
pub use route_enum::{Route, Section};
