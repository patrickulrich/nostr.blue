use super::*;

fn observed(
    is_playing: bool,
    is_buffering: bool,
    current_time: f64,
    duration: f64,
    playback_error: Option<&str>,
) -> ObservedPlayback {
    ObservedPlayback {
        is_playing,
        is_buffering,
        current_time,
        duration,
        playback_error: playback_error.map(str::to_string),
    }
}

#[allow(clippy::too_many_arguments)]
fn view(
    is_playing: bool,
    is_buffering: bool,
    current_time: f64,
    duration: f64,
    playback_error: Option<&str>,
    now_playing_is_set: bool,
    track_is_live: bool,
) -> PlaybackView {
    PlaybackView {
        is_playing,
        is_buffering,
        current_time,
        duration,
        playback_error: playback_error.map(str::to_string),
        now_playing_is_set,
        track_is_live,
    }
}

/// The 1 s poll on an idle, paused player used to write five signals
/// per tick; an unchanged snapshot now plans nothing.
#[test]
fn an_unchanged_snapshot_writes_nothing() {
    let current = view(false, false, 30.0, 200.0, None, false, false);
    let snap = observed(false, false, 30.0, 200.0, None);
    assert_eq!(plan_snapshot_writes(&current, &snap), SnapshotWrites::default());
}

/// Only the fields that moved are written.
#[test]
fn only_changed_fields_are_written() {
    let current = view(false, true, 30.0, 200.0, None, false, false);
    let snap = observed(true, true, 31.5, 200.0, None);
    assert_eq!(
        plan_snapshot_writes(&current, &snap),
        SnapshotWrites {
            is_playing: Some(true),
            is_buffering: None,
            current_time: Some(31.5),
            duration: None,
            playback_error: None,
            clear_now_playing: false,
        }
    );
}

/// NaN, infinity or a negative value from the player is not a position
/// and never overwrites the store.
#[test]
fn non_positions_are_never_mirrored() {
    let current = view(false, false, 30.0, 200.0, None, false, false);
    for bad in [f64::NAN, f64::INFINITY, -1.0] {
        let writes = plan_snapshot_writes(&current, &observed(false, false, bad, bad, None));
        assert!(writes.current_time.is_none() && writes.duration.is_none(), "{bad}");
    }
    // Zero is a real position (a rewound player).
    let writes = plan_snapshot_writes(&current, &observed(false, false, 0.0, 0.0, None));
    assert_eq!(writes.current_time, Some(0.0));
    assert_eq!(writes.duration, Some(0.0));
}

/// An error is set once, not rewritten while identical, and cleared by a
/// clean snapshot.
#[test]
fn playback_error_sets_once_and_clears() {
    let clean = view(false, false, 0.0, 0.0, None, false, false);
    let broken = observed(false, false, 0.0, 0.0, Some("stream failed"));
    assert_eq!(
        plan_snapshot_writes(&clean, &broken).playback_error,
        Some(Some("stream failed".to_string()))
    );
    let failing = view(false, false, 0.0, 0.0, Some("stream failed"), false, false);
    assert_eq!(
        plan_snapshot_writes(&failing, &broken).playback_error,
        None,
        "the same error is not rewritten every tick"
    );
    let recovered = observed(false, false, 0.0, 0.0, None);
    assert_eq!(
        plan_snapshot_writes(&failing, &recovered).playback_error,
        Some(None)
    );
}

/// ID3 `now_playing` belongs to live streams: it is cleared for a
/// non-live track and never for a live one or when nothing is set.
#[test]
fn now_playing_is_cleared_only_for_a_non_live_track() {
    let snap = observed(false, false, 0.0, 0.0, None);
    let live = view(false, false, 0.0, 0.0, None, true, true);
    assert!(!plan_snapshot_writes(&live, &snap).clear_now_playing);
    let track = view(false, false, 0.0, 0.0, None, true, false);
    assert!(plan_snapshot_writes(&track, &snap).clear_now_playing);
    let empty = view(false, false, 0.0, 0.0, None, false, false);
    assert!(!plan_snapshot_writes(&empty, &snap).clear_now_playing);
}

/// Regression test: calling `current_stream_is_hls()` inside a `use_effect`
/// must NOT subscribe the effect to the root `MUSIC_PLAYER` store.
///
/// Previously `current_stream_is_hls()` used `MUSIC_PLAYER.read()`, which
/// subscribed `PersistentMusicPlayer`'s bind effect to the whole store.
/// When the bind script completed and called `set_playback_error(None)`,
/// the effect re-ran synchronously in a microtask spin loop, freezing the
/// browser tab before `PlayerBar` could ever paint.
#[cfg(not(feature = "mobile_platform"))]
#[test]
fn current_stream_is_hls_does_not_subscribe_effect_to_music_player() {
    use dioxus::prelude::*;
    use dioxus::core::NoOpMutations;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static EFFECT_RUNS: AtomicUsize = AtomicUsize::new(0);
    EFFECT_RUNS.store(0, Ordering::SeqCst);

    #[component]
    fn EffectProbe() -> Element {
        use_effect(move || {
            let _ = super::current_stream_is_hls();
            EFFECT_RUNS.fetch_add(1, Ordering::SeqCst);
        });
        rsx! { div {} }
    }

    let mut vdom = VirtualDom::new(EffectProbe);
    vdom.rebuild_in_place();
    vdom.process_events();
    assert_eq!(EFFECT_RUNS.load(Ordering::SeqCst), 1);

    let rt = vdom.runtime();
    let _guard = dioxus::core::RuntimeGuard::new(rt.clone());
    rt.in_scope(ScopeId::ROOT, || {
        super::set_playback_error(Some("transient error".to_string()));
        super::set_playback_error(None);
        super::set_buffering(true);
        super::set_buffering(false);
        super::set_current_time(12.5);
    });
    vdom.process_events();
    vdom.render_immediate(&mut NoOpMutations);
    vdom.process_events();
    assert_eq!(
        EFFECT_RUNS.load(Ordering::SeqCst),
        1,
        "current_stream_is_hls() must peek MUSIC_PLAYER so unrelated store writes never re-trigger the audio bind effect"
    );
}

#[test]
fn parse_wavlake_release_date_supports_rfc3339_and_date() {
    assert!(parse_wavlake_release_date(Some("2025-03-14T12:00:00.000Z")).is_some());
    assert!(parse_wavlake_release_date(Some("2025-03-14")).is_some());
    assert_eq!(parse_wavlake_release_date(Some("")), None);
    assert_eq!(parse_wavlake_release_date(None), None);
}

#[test]
fn effective_playback_speed_locks_music_and_live_to_1x() {
    let base = MusicTrack {
        id: "1".to_string(),
        title: "T".to_string(),
        artist: "A".to_string(),
        album: None,
        media_url: String::new(),
        album_art_url: None,
        artist_art_url: None,
        duration: Some(120),
        artist_id: None,
        album_id: None,
        artist_npub: None,
        source: TrackSource::Wavlake {
            artist_id: String::new(),
            album_id: String::new(),
        },
        msat_total: None,
        created_at: None,
        is_podcast: false,
        is_live_stream: false,
        value_block: None,
        chapters_url: None,
        transcripts: Vec::new(),
        description: None,
        alternate_enclosures: Vec::new(),
    };
    assert_eq!(effective_playback_speed(Some(&base), 1.75), 1.0);
    let mut podcast = base.clone();
    podcast.source = TrackSource::RssPodcast {
        feed_url: "https://example.com/feed.xml".to_string(),
        podcast_id: None,
        episode_guid: "ep-1".to_string(),
        podcast_title: "Show".to_string(),
    };
    podcast.is_podcast = true;
    assert_eq!(effective_playback_speed(Some(&podcast), 1.75), 1.75);
    podcast.is_live_stream = true;
    assert_eq!(effective_playback_speed(Some(&podcast), 1.75), 1.0);
}

#[test]
fn player_profile_and_capabilities_cover_all_8_track_sources() {
    let make = |source: TrackSource, is_live_stream: bool| MusicTrack {
        id: "t".to_string(),
        title: "Title".to_string(),
        artist: "Artist".to_string(),
        album: Some("Album".to_string()),
        media_url: String::new(),
        album_art_url: None,
        artist_art_url: None,
        duration: Some(300),
        artist_id: None,
        album_id: None,
        artist_npub: None,
        source,
        msat_total: None,
        created_at: None,
        is_podcast: false,
        is_live_stream,
        value_block: None,
        chapters_url: None,
        transcripts: Vec::new(),
        description: None,
        alternate_enclosures: Vec::new(),
    };

    // 1. RSS Podcast VOD
    let pod = make(
        TrackSource::RssPodcast {
            feed_url: "https://a.com/rss".to_string(),
            podcast_id: Some(1),
            episode_guid: "g1".to_string(),
            podcast_title: "Show".to_string(),
        },
        false,
    );
    let pod_caps = pod.capabilities();
    assert_eq!(pod_caps.profile, PlayerProfile::Podcast);
    assert!(pod_caps.supports_variable_speed);
    assert!(pod_caps.supports_smart_rewind);
    assert!(pod_caps.supports_per_show_prefs);
    assert!(pod_caps.supports_monetization);
    assert!(pod_caps.android_content_type_speech);
    assert!(!pod_caps.supports_loop_shuffle);
    assert_eq!(pod_caps.skip_forward_secs, 30.0);

    // 2. Nostr Podcast Live
    let live_pod = make(
        TrackSource::NostrPodcast {
            pubkey: "pk".to_string(),
            podcast_title: "Show".to_string(),
            addr: crate::stores::nostr_music::PodcastAddr::F4 {
                event_id: "ev".to_string(),
            },
        },
        true,
    );
    let live_pod_caps = live_pod.capabilities();
    assert_eq!(live_pod_caps.profile, PlayerProfile::LivePodcast);
    assert!(!live_pod_caps.supports_variable_speed);
    assert!(!live_pod_caps.supports_seek);
    assert!(live_pod_caps.android_content_type_speech);

    // 3, 4, 5. Wavlake, Nostr 36787, RSS Music -> Music (1.0x locked, loop/shuffle enabled)
    for src in [
        TrackSource::Wavlake {
            artist_id: "a".to_string(),
            album_id: "b".to_string(),
        },
        TrackSource::Nostr {
            coordinate: "36787:pk:d".to_string(),
            pubkey: "pk".to_string(),
            d_tag: "d".to_string(),
        },
        TrackSource::RssMusic {
            feed_id: 1,
            feed_url: "https://m.com/rss".to_string(),
            episode_id: 2,
            album_title: "Alb".to_string(),
            artist: None,
        },
    ] {
        let m = make(src, false);
        let caps = m.capabilities();
        assert_eq!(caps.profile, PlayerProfile::Music);
        assert!(!caps.supports_variable_speed);
        assert!(caps.supports_loop_shuffle);
        assert!(caps.supports_monetization);
        assert!(!caps.supports_smart_rewind);
        assert!(!caps.android_content_type_speech);
    }

    // 6. Radio -> LiveRadio (1.0x locked, no loop/shuffle, "Zap Station")
    let radio = make(
        TrackSource::Radio {
            coordinate: "31237:pk:d".to_string(),
            pubkey: "pk".to_string(),
            d_tag: "d".to_string(),
            station_name: "Radio".to_string(),
        },
        true,
    );
    let radio_caps = radio.capabilities();
    assert_eq!(radio_caps.profile, PlayerProfile::LiveRadio);
    assert!(!radio_caps.supports_variable_speed);
    assert!(!radio_caps.supports_loop_shuffle);
    assert_eq!(radio_caps.monetization_label, "Zap Station");
    assert!(!radio_caps.android_content_type_speech);

    // 7. Bible -> ScriptureBible (variable speed, speech, NO monetization, NO smart rewind)
    let bible = make(
        TrackSource::Bible {
            translation: "BSB".to_string(),
            book: "JHN".to_string(),
            chapter: 3,
            reader: "Hays".to_string(),
        },
        false,
    );
    let bible_caps = bible.capabilities();
    assert_eq!(bible_caps.profile, PlayerProfile::ScriptureBible);
    assert!(bible_caps.supports_variable_speed);
    assert!(!bible_caps.supports_monetization);
    assert!(!bible_caps.supports_smart_rewind);
    assert!(bible_caps.android_content_type_speech);

    // 8. Quran -> ScriptureQuran (variable speed, speech, NO monetization, NO smart rewind)
    let quran = make(
        TrackSource::Quran {
            reciter: "ar.alafasy".to_string(),
            surah: 2,
            ayah: Some(255),
        },
        false,
    );
    let quran_caps = quran.capabilities();
    assert_eq!(quran_caps.profile, PlayerProfile::ScriptureQuran);
    assert!(quran_caps.supports_variable_speed);
    assert!(!quran_caps.supports_monetization);
    assert!(!quran_caps.supports_smart_rewind);
    assert!(quran_caps.android_content_type_speech);
    assert!(quran.context_subtitle(None).contains("Ayah 255"));
}

#[test]
fn smart_rewind_scales_by_pause_duration() {
    assert_eq!(smart_rewind_secs(0), 0.0);
    assert_eq!(smart_rewind_secs(9), 0.0);
    assert_eq!(smart_rewind_secs(15), 0.8);
    assert_eq!(smart_rewind_secs(120), 3.0);
    assert_eq!(smart_rewind_secs(600), 10.0);
    assert_eq!(smart_rewind_secs(3600), 20.0);
}

#[test]
fn sleep_timer_fade_and_remaining_math() {
    let timer = SleepTimerState::Countdown {
        ends_at_secs: 1000,
        fade_started: false,
    };
    assert_eq!(sleep_timer_remaining_secs(timer, 940), Some(60));
    assert_eq!(sleep_timer_remaining_secs(timer, 1005), Some(0));
    assert_eq!(sleep_fade_volume_factor(15), 1.0);
    assert!((sleep_fade_volume_factor(5) - 0.5).abs() < 1e-6);
    assert_eq!(sleep_fade_volume_factor(0), 0.0);
}

#[test]
fn music_track_and_queue_serde_backwards_compatible() {
    // Legacy JSON missing `description`, `alternate_enclosures`, `available_streams`, and `ayah`.
    let legacy_json = r#"{
        "version": 2,
        "playlist": [{
            "id": "quran-2-ar.alafasy-1",
            "title": "Al-Baqarah 2:1",
            "artist": "ar.alafasy",
            "album": null,
            "media_url": "https://cdn.example.com/1.mp3",
            "album_art_url": null,
            "artist_art_url": null,
            "duration": 12,
            "artist_id": null,
            "album_id": null,
            "artist_npub": null,
            "source": {"Quran": {"reciter": "ar.alafasy", "surah": 2}},
            "msat_total": null,
            "created_at": null,
            "is_podcast": true,
            "is_live_stream": false
        }],
        "current_index": 0,
        "progress_secs": 4
    }"#;
    let parsed: super::super::queue_state::PersistedQueueState =
        serde_json::from_str(legacy_json).expect("legacy persisted queue must deserialize");
    assert_eq!(parsed.playlist.len(), 1);
    assert!(parsed.available_streams.is_empty());
    assert!(parsed.playlist[0].alternate_enclosures.is_empty());
    assert!(parsed.playlist[0].description.is_none());
    assert!(matches!(
        parsed.playlist[0].source,
        TrackSource::Quran {
            surah: 2,
            ayah: None,
            ..
        }
    ));
}
