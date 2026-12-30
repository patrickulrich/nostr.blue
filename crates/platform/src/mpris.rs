#[cfg(all(target_os = "linux", feature = "desktop"))]
mod imp {
    use mpris_server::{
        Metadata, PlaybackStatus, PlayerInterface, Property, RootInterface, Server, Time,
        zbus::fdo,
    };
    use std::sync::{
        Arc, Mutex, OnceLock,
        mpsc::{self, Receiver, Sender},
    };

    #[derive(Debug)]
    pub enum MediaEvent {
        Play,
        Pause,
        Toggle,
        Next,
        Prev,
    }

    static TX: OnceLock<Sender<MediaEvent>> = OnceLock::new();
    static RX: OnceLock<Mutex<Receiver<MediaEvent>>> = OnceLock::new();
    static STATE: OnceLock<Arc<Mutex<(Metadata, PlaybackStatus, Time)>>> = OnceLock::new();
    static NOTIFY: OnceLock<tokio::sync::mpsc::UnboundedSender<bool>> = OnceLock::new();

    fn tx() -> Sender<MediaEvent> {
        TX.get_or_init(|| {
            let (tx, rx) = mpsc::channel();
            RX.set(Mutex::new(rx)).ok();
            tx
        })
        .clone()
    }

    fn state() -> Arc<Mutex<(Metadata, PlaybackStatus, Time)>> {
        STATE
            .get_or_init(|| {
                Arc::new(Mutex::new((
                    Metadata::new(),
                    PlaybackStatus::Stopped,
                    Time::ZERO,
                )))
            })
            .clone()
    }

    fn setup() {
        static ONCE: OnceLock<()> = OnceLock::new();
        ONCE.get_or_init(|| {
            let (ntx, mut nrx) = tokio::sync::mpsc::unbounded_channel();
            NOTIFY.set(ntx).ok();
            let st = state();
            std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(async {
                        if let Ok(srv) = Server::new("nostrblue", MprisPlayer(st.clone(), tx())).await {
                            while let Some(changed) = nrx.recv().await {
                                if changed {
                                    let props = {
                                        let Ok(s) = st.lock() else {
                                            continue;
                                        };
                                        [Property::Metadata(s.0.clone()), Property::PlaybackStatus(s.1)]
                                    };
                                    srv.properties_changed(props).await.ok();
                                }
                            }
                        }
                    });
            });
        });
    }

    struct MprisPlayer(
        Arc<Mutex<(Metadata, PlaybackStatus, Time)>>,
        Sender<MediaEvent>,
    );

    impl RootInterface for MprisPlayer {
        async fn raise(&self) -> fdo::Result<()> {
            crate::desktop_commands::send_desktop_command(
                crate::desktop_commands::DesktopCommand::ShowWindow,
            );
            Ok(())
        }
        async fn quit(&self) -> fdo::Result<()> {
            crate::desktop_commands::send_desktop_command(
                crate::desktop_commands::DesktopCommand::QuitApp,
            );
            Ok(())
        }
        async fn can_quit(&self) -> fdo::Result<bool> {
            Ok(true)
        }
        async fn fullscreen(&self) -> fdo::Result<bool> {
            Ok(false)
        }
        async fn set_fullscreen(&self, _: bool) -> mpris_server::zbus::Result<()> {
            Ok(())
        }
        async fn can_set_fullscreen(&self) -> fdo::Result<bool> {
            Ok(false)
        }
        async fn can_raise(&self) -> fdo::Result<bool> {
            Ok(true)
        }
        async fn has_track_list(&self) -> fdo::Result<bool> {
            Ok(false)
        }
        async fn identity(&self) -> fdo::Result<String> {
            Ok("nostr.blue".into())
        }
        async fn desktop_entry(&self) -> fdo::Result<String> {
            Ok("nostrblue".into())
        }
        async fn supported_uri_schemes(&self) -> fdo::Result<Vec<String>> {
            Ok(vec![])
        }
        async fn supported_mime_types(&self) -> fdo::Result<Vec<String>> {
            Ok(vec![])
        }
    }

    impl PlayerInterface for MprisPlayer {
        async fn next(&self) -> fdo::Result<()> {
            self.1.send(MediaEvent::Next).ok();
            Ok(())
        }
        async fn previous(&self) -> fdo::Result<()> {
            self.1.send(MediaEvent::Prev).ok();
            Ok(())
        }
        async fn pause(&self) -> fdo::Result<()> {
            self.1.send(MediaEvent::Pause).ok();
            Ok(())
        }
        async fn play_pause(&self) -> fdo::Result<()> {
            self.1.send(MediaEvent::Toggle).ok();
            Ok(())
        }
        async fn stop(&self) -> fdo::Result<()> {
            self.1.send(MediaEvent::Pause).ok();
            Ok(())
        }
        async fn play(&self) -> fdo::Result<()> {
            self.1.send(MediaEvent::Play).ok();
            Ok(())
        }
        async fn seek(&self, _: Time) -> fdo::Result<()> {
            Ok(())
        }
        async fn set_position(&self, _: mpris_server::TrackId, _: Time) -> fdo::Result<()> {
            Ok(())
        }
        async fn open_uri(&self, _: String) -> fdo::Result<()> {
            Ok(())
        }
        async fn playback_status(&self) -> fdo::Result<PlaybackStatus> {
            Ok(self
                .0
                .lock()
                .map(|s| s.1)
                .unwrap_or(PlaybackStatus::Stopped))
        }
        async fn loop_status(&self) -> fdo::Result<mpris_server::LoopStatus> {
            Ok(mpris_server::LoopStatus::None)
        }
        async fn set_loop_status(&self, _: mpris_server::LoopStatus) -> mpris_server::zbus::Result<()> {
            Ok(())
        }
        async fn rate(&self) -> fdo::Result<f64> {
            Ok(1.0)
        }
        async fn set_rate(&self, _: f64) -> mpris_server::zbus::Result<()> {
            Ok(())
        }
        async fn shuffle(&self) -> fdo::Result<bool> {
            Ok(false)
        }
        async fn set_shuffle(&self, _: bool) -> mpris_server::zbus::Result<()> {
            Ok(())
        }
        async fn metadata(&self) -> fdo::Result<Metadata> {
            Ok(self.0.lock().map(|s| s.0.clone()).unwrap_or_default())
        }
        async fn volume(&self) -> fdo::Result<f64> {
            Ok(1.0)
        }
        async fn set_volume(&self, _: f64) -> mpris_server::zbus::Result<()> {
            Ok(())
        }
        async fn position(&self) -> fdo::Result<Time> {
            Ok(self.0.lock().map(|s| s.2).unwrap_or(Time::ZERO))
        }
        async fn minimum_rate(&self) -> fdo::Result<f64> {
            Ok(1.0)
        }
        async fn maximum_rate(&self) -> fdo::Result<f64> {
            Ok(1.0)
        }
        async fn can_go_next(&self) -> fdo::Result<bool> {
            Ok(true)
        }
        async fn can_go_previous(&self) -> fdo::Result<bool> {
            Ok(true)
        }
        async fn can_play(&self) -> fdo::Result<bool> {
            Ok(true)
        }
        async fn can_pause(&self) -> fdo::Result<bool> {
            Ok(true)
        }
        async fn can_seek(&self) -> fdo::Result<bool> {
            Ok(false)
        }
        async fn can_control(&self) -> fdo::Result<bool> {
            Ok(true)
        }
    }

    pub fn update_now_playing(
        title: &str,
        artist: &str,
        album: &str,
        duration: f64,
        position: f64,
        playing: bool,
        artwork_url: Option<&str>,
    ) {
        setup();
        if let Ok(mut s) = state().lock() {
            let mut b = Metadata::builder()
                .title(title)
                .artist([artist])
                .album(album)
                .length(Time::from_micros((duration * 1e6) as i64));
            if let Some(art) = super::sanitize_mpris_artwork_url(
                artwork_url,
                crate::http::is_full_proxy_active(),
            ) {
                b = b.art_url(art);
            }
            *s = (
                b.build(),
                if playing {
                    PlaybackStatus::Playing
                } else {
                    PlaybackStatus::Paused
                },
                Time::from_micros((position * 1e6) as i64),
            );
        }
        NOTIFY.get().map(|tx| tx.send(true));
    }

    pub fn update_position(position: f64) {
        setup();
        if let Ok(mut s) = state().lock() {
            s.2 = Time::from_micros((position * 1e6) as i64);
        }
    }

    pub fn poll_event() -> Option<MediaEvent> {
        setup();
        RX.get()?.lock().ok()?.try_recv().ok()
    }
}

#[cfg(all(target_os = "linux", feature = "desktop"))]
pub use imp::{update_now_playing, update_position, poll_event, MediaEvent};

#[cfg(not(all(target_os = "linux", feature = "desktop")))]
pub enum MediaEvent {}

#[cfg(not(all(target_os = "linux", feature = "desktop")))]
pub fn update_now_playing(_: &str, _: &str, _: &str, _: f64, _: f64, _: bool, _: Option<&str>) {}

#[cfg(not(all(target_os = "linux", feature = "desktop")))]
pub fn update_position(_: f64) {}

#[cfg(any(test, all(target_os = "linux", feature = "desktop")))]
fn sanitize_mpris_artwork_url(artwork_url: Option<&str>, full_proxy_active: bool) -> Option<String> {
    // Under a full Tor/SOCKS5 proxy, desktop shells (GNOME/KDE/mpris applets)
    // fetch `mpris:artUrl` directly over clearnet outside our proxy, leaking the
    // user's IP address and listening metadata. Suppress remote artwork URLs.
    if full_proxy_active {
        return None;
    }
    let art = artwork_url?.trim();
    if art.is_empty() || art.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    // Never synthesize or forward `file://`, relative paths, `data:`, `javascript:`,
    // credentials, private/LAN hosts, or `.onion` URLs to D-Bus MPRIS consumers.
    let parsed =
        nostrblue_protocol::validation::validate_public_media_download_url(art, false).ok()?;
    if parsed.host_str().is_some_and(|h| {
        h.strip_suffix('.')
            .unwrap_or(h)
            .to_ascii_lowercase()
            .ends_with(".onion")
    }) {
        return None;
    }
    Some(art.to_string())
}

#[cfg(not(all(target_os = "linux", feature = "desktop")))]
pub fn poll_event() -> Option<MediaEvent> {
    None
}

#[cfg(test)]
mod tests {
    use super::sanitize_mpris_artwork_url;

    #[test]
    fn mpris_artwork_suppresses_remote_urls_under_proxy_and_never_synthesizes_file_urls() {
        assert_eq!(
            sanitize_mpris_artwork_url(Some("https://cdn.example.com/cover.jpg"), false).as_deref(),
            Some("https://cdn.example.com/cover.jpg")
        );
        // Full Tor/SOCKS5 proxy suppresses remote artwork to prevent desktop shell clearnet leaks.
        assert_eq!(
            sanitize_mpris_artwork_url(Some("https://cdn.example.com/cover.jpg"), true),
            None
        );
        // Never synthesize file:// URLs or allow private/onion/non-http schemes.
        for rejected in [
            "/etc/passwd",
            "relative/cover.png",
            "../../secret",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:image/png;base64,AAAA",
            "https://127.0.0.1/cover.jpg",
            "https://192.168.1.1/cover.jpg",
            "https://secretservice.onion/cover.jpg",
            "http://secretservice.onion/cover.jpg",
            "https://user:pass@cdn.example.com/cover.jpg",
        ] {
            assert_eq!(
                sanitize_mpris_artwork_url(Some(rejected), false),
                None,
                "artwork={rejected:?} must be rejected"
            );
        }
    }
}
