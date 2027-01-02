use crate::components::viewers::podcast_episode_viewer::PodcastRssEpisodeDetail as PodcastRssEpisodeDetailViewer;
use dioxus::prelude::*;

#[component]
pub fn PodcastRssEpisodeDetail(
    podcast_id: String,
    episode_id: String,
    #[props(default)] t: Option<u64>,
) -> Element {
    rsx! { PodcastRssEpisodeDetailViewer { podcast_id, episode_id, t } }
}
