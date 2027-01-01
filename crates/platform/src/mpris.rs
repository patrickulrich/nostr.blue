#[cfg(all(target_os = "linux", feature = "desktop"))]
mod imp {
    use mpris_server::{
        LoopStatus, Metadata, PlaybackStatus, PlayerInterface, Property, RootInterface, Server,
        Signal, Time, TrackId, zbus::fdo,
    };
    use std::sync::{
        Arc, Mutex, OnceLock,
        mpsc::{self, Receiver, Sender},
    };

    #[derive(Debug, Clone, PartialEq)]
    pub enum MediaEvent {
        Play,
        Pause,
        Toggle,
        Next,
        Prev,
        /// Relative seek offset in microseconds (may be negative).
        Seek(i64),
        /// Absolute seek position in microseconds.
        SetPosition(u64),
        /// Loop status string: `"None"`, `"Track"`, or `"Playlist"`.
        SetLoopStatus(String),
        SetShuffle(bool),
        SetVolume(f64),
        SetRate(f64),
    }

    enum NotifyMsg {
        Properties,
        Seeked(Time),
    }

    struct MprisState {
        metadata: Metadata,
        status: PlaybackStatus,
        position: Time,
        loop_status: LoopStatus,
        shuffle: bool,
        volume: f64,
        rate: f64,
        can_seek: bool,
    }

    impl Default for MprisState {
        fn default() -> Self {
            Self {
                metadata: Metadata::new(),
                status: PlaybackStatus::Stopped,
                position: Time::ZERO,
                loop_status: LoopStatus::None,
                shuffle: false,
                volume: 1.0,
                rate: 1.0,
                can_seek: false,
            }
        }
    }

    static TX: OnceLock<Sender<MediaEvent>> = OnceLock::new();
    static RX: OnceLock<Mutex<Receiver<MediaEvent>>> = OnceLock::new();
    static STATE: OnceLock<Arc<Mutex<MprisState>>> = OnceLock::new();
    static NOTIFY: OnceLock<tokio::sync::mpsc::UnboundedSender<NotifyMsg>> = OnceLock::new();

    fn tx() -> Sender<MediaEvent> {
        TX.get_or_init(|| {
            let (tx, rx) = mpsc::channel();
            RX.set(Mutex::new(rx)).ok();
            tx
        })
        .clone()
    }

    fn state() -> Arc<Mutex<MprisState>> {
        STATE
            .get_or_init(|| Arc::new(Mutex::new(MprisState::default())))
            .clone()
    }

    fn parse_loop_status(status: &str) -> LoopStatus {
        match status {
            "Track" => LoopStatus::Track,
            "Playlist" => LoopStatus::Playlist,
            _ => LoopStatus::None,
        }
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
                        if let Ok(srv) =
                            Server::new("nostrblue", MprisPlayer(st.clone(), tx())).await
                        {
                            while let Some(msg) = nrx.recv().await {
                                match msg {
                                    NotifyMsg::Properties => {
                                        let props = {
                                            let Ok(s) = st.lock() else {
                                                continue;
                                            };
                                            vec![
                                                Property::Metadata(s.metadata.clone()),
                                                Property::PlaybackStatus(s.status),
                                                Property::LoopStatus(s.loop_status),
                                                Property::Shuffle(s.shuffle),
                                                Property::Volume(s.volume),
                                                Property::Rate(s.rate),
                                                Property::CanSeek(s.can_seek),
                                            ]
                                        };
                                        srv.properties_changed(props).await.ok();
                                    }
                                    NotifyMsg::Seeked(position) => {
                                        srv.emit(Signal::Seeked { position }).await.ok();
                                    }
                                }
                            }
                        }
                    });
            });
        });
    }

    struct MprisPlayer(Arc<Mutex<MprisState>>, Sender<MediaEvent>);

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
        async fn seek(&self, offset: Time) -> fdo::Result<()> {
            let can_seek = self.0.lock().map(|s| s.can_seek).unwrap_or(false);
            if can_seek {
                self.1.send(MediaEvent::Seek(offset.as_micros())).ok();
            }
            Ok(())
        }
        async fn set_position(&self, _track_id: TrackId, position: Time) -> fdo::Result<()> {
            let can_seek = self.0.lock().map(|s| s.can_seek).unwrap_or(false);
            if can_seek && position.as_micros() >= 0 {
                self.1
                    .send(MediaEvent::SetPosition(position.as_micros() as u64))
                    .ok();
            }
            Ok(())
        }
        async fn open_uri(&self, _: String) -> fdo::Result<()> {
            Ok(())
        }
        async fn playback_status(&self) -> fdo::Result<PlaybackStatus> {
            Ok(self
                .0
                .lock()
                .map(|s| s.status)
                .unwrap_or(PlaybackStatus::Stopped))
        }
        async fn loop_status(&self) -> fdo::Result<LoopStatus> {
            Ok(self
                .0
                .lock()
                .map(|s| s.loop_status)
                .unwrap_or(LoopStatus::None))
        }
        async fn set_loop_status(&self, loop_status: LoopStatus) -> mpris_server::zbus::Result<()> {
            if let Ok(mut s) = self.0.lock() {
                s.loop_status = loop_status;
            }
            self.1
                .send(MediaEvent::SetLoopStatus(loop_status.as_str().to_string()))
                .ok();
            if let Some(tx) = NOTIFY.get() {
                let _ = tx.send(NotifyMsg::Properties);
            }
            Ok(())
        }
        async fn rate(&self) -> fdo::Result<f64> {
            Ok(self.0.lock().map(|s| s.rate).unwrap_or(1.0))
        }
        async fn set_rate(&self, rate: f64) -> mpris_server::zbus::Result<()> {
            if rate.is_finite() && rate > 0.0 {
                let clamped = rate.clamp(0.5, 3.0);
                if let Ok(mut s) = self.0.lock() {
                    s.rate = clamped;
                }
                self.1.send(MediaEvent::SetRate(clamped)).ok();
                if let Some(tx) = NOTIFY.get() {
                    let _ = tx.send(NotifyMsg::Properties);
                }
            }
            Ok(())
        }
        async fn shuffle(&self) -> fdo::Result<bool> {
            Ok(self.0.lock().map(|s| s.shuffle).unwrap_or(false))
        }
        async fn set_shuffle(&self, shuffle: bool) -> mpris_server::zbus::Result<()> {
            if let Ok(mut s) = self.0.lock() {
                s.shuffle = shuffle;
            }
            self.1.send(MediaEvent::SetShuffle(shuffle)).ok();
            if let Some(tx) = NOTIFY.get() {
                let _ = tx.send(NotifyMsg::Properties);
            }
            Ok(())
        }
        async fn metadata(&self) -> fdo::Result<Metadata> {
            Ok(self.0.lock().map(|s| s.metadata.clone()).unwrap_or_default())
        }
        async fn volume(&self) -> fdo::Result<f64> {
            Ok(self.0.lock().map(|s| s.volume).unwrap_or(1.0))
        }
        async fn set_volume(&self, volume: f64) -> mpris_server::zbus::Result<()> {
            if volume.is_finite() {
                let clamped = volume.clamp(0.0, 1.0);
                if let Ok(mut s) = self.0.lock() {
                    s.volume = clamped;
                }
                self.1.send(MediaEvent::SetVolume(clamped)).ok();
                if let Some(tx) = NOTIFY.get() {
                    let _ = tx.send(NotifyMsg::Properties);
                }
            }
            Ok(())
        }
        async fn position(&self) -> fdo::Result<Time> {
            Ok(self.0.lock().map(|s| s.position).unwrap_or(Time::ZERO))
        }
        async fn minimum_rate(&self) -> fdo::Result<f64> {
            Ok(0.5)
        }
        async fn maximum_rate(&self) -> fdo::Result<f64> {
            Ok(3.0)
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
            Ok(self.0.lock().map(|s| s.can_seek).unwrap_or(false))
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
            let safe_dur = if duration.is_finite() && duration > 0.0 {
                duration
            } else {
                0.0
            };
            let safe_pos = if position.is_finite() && position >= 0.0 {
                position
            } else {
                0.0
            };
            let mut b = Metadata::builder()
                .title(title)
                .artist([artist])
                .album(album)
                .length(Time::from_micros((safe_dur * 1e6) as i64));
            if let Ok(track_id) = TrackId::try_from("/dev/nostrblue/track/current") {
                b = b.trackid(track_id);
            }
            if let Some(art) = super::sanitize_mpris_artwork_url(
                artwork_url,
                crate::http::is_full_proxy_active(),
            ) {
                b = b.art_url(art);
            }
            s.metadata = b.build();
            s.status = if playing {
                PlaybackStatus::Playing
            } else if title.is_empty() && artist.is_empty() {
                PlaybackStatus::Stopped
            } else {
                PlaybackStatus::Paused
            };
            s.position = Time::from_micros((safe_pos * 1e6) as i64);
            s.can_seek = safe_dur > 0.0;
        }
        if let Some(tx) = NOTIFY.get() {
            let _ = tx.send(NotifyMsg::Properties);
        }
    }

    pub fn update_playback_controls(
        loop_status: &str,
        shuffle: bool,
        volume: f64,
        rate: f64,
        can_seek: bool,
    ) {
        setup();
        let mut changed = false;
        if let Ok(mut s) = state().lock() {
            let parsed_loop = parse_loop_status(loop_status);
            let clamped_vol = if volume.is_finite() {
                volume.clamp(0.0, 1.0)
            } else {
                s.volume
            };
            let clamped_rate = if rate.is_finite() && rate > 0.0 {
                rate.clamp(0.5, 3.0)
            } else {
                s.rate
            };
            if s.loop_status != parsed_loop
                || s.shuffle != shuffle
                || (s.volume - clamped_vol).abs() > 1e-4
                || (s.rate - clamped_rate).abs() > 1e-4
                || s.can_seek != can_seek
            {
                s.loop_status = parsed_loop;
                s.shuffle = shuffle;
                s.volume = clamped_vol;
                s.rate = clamped_rate;
                s.can_seek = can_seek;
                changed = true;
            }
        }
        if changed && let Some(tx) = NOTIFY.get() {
            let _ = tx.send(NotifyMsg::Properties);
        }
    }

    pub fn update_position(position: f64) {
        setup();
        if let Ok(mut s) = state().lock() {
            let safe_pos = if position.is_finite() && position >= 0.0 {
                position
            } else {
                0.0
            };
            s.position = Time::from_micros((safe_pos * 1e6) as i64);
        }
    }

    pub fn notify_seeked(position: f64) {
        setup();
        let safe_pos = if position.is_finite() && position >= 0.0 {
            position
        } else {
            0.0
        };
        let t = Time::from_micros((safe_pos * 1e6) as i64);
        if let Ok(mut s) = state().lock() {
            s.position = t;
        }
        if let Some(tx) = NOTIFY.get() {
            let _ = tx.send(NotifyMsg::Seeked(t));
        }
    }

    pub fn poll_event() -> Option<MediaEvent> {
        setup();
        RX.get()?.lock().ok()?.try_recv().ok()
    }
}

#[cfg(all(target_os = "linux", feature = "desktop"))]
pub use imp::{
    MediaEvent, notify_seeked, poll_event, update_now_playing, update_playback_controls,
    update_position,
};

#[cfg(not(all(target_os = "linux", feature = "desktop")))]
pub enum MediaEvent {}

#[cfg(not(all(target_os = "linux", feature = "desktop")))]
pub fn update_now_playing(_: &str, _: &str, _: &str, _: f64, _: f64, _: bool, _: Option<&str>) {}

#[cfg(not(all(target_os = "linux", feature = "desktop")))]
pub fn update_playback_controls(_: &str, _: bool, _: f64, _: f64, _: bool) {}

#[cfg(not(all(target_os = "linux", feature = "desktop")))]
pub fn update_position(_: f64) {}

#[cfg(not(all(target_os = "linux", feature = "desktop")))]
pub fn notify_seeked(_: f64) {}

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
