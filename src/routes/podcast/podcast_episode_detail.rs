use crate::components::viewers::podcast_episode_viewer::PodcastRssEpisodeDetail as PodcastRssEpisodeDetailViewer;
use dioxus::prelude::*;

#[component]
pub fn PodcastRssEpisodeDetail(podcast_id: String, episode_id: String) -> Element {
    rsx! { PodcastRssEpisodeDetailViewer { podcast_id, episode_id } }
}
