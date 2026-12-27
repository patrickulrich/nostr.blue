use super::*;
#[test]
fn test_stream_format_from_mime() {
    assert_eq!(
        StreamFormat::from_mime("application/vnd.apple.mpegurl"),
        StreamFormat::Hls,
    );
    assert_eq!(StreamFormat::from_mime("audio/mpeg"), StreamFormat::Mp3);
    assert_eq!(StreamFormat::from_mime("audio/aac"), StreamFormat::Aac);
    assert_eq!(StreamFormat::from_mime("audio/ogg"), StreamFormat::Ogg);
    assert_eq!(
        StreamFormat::from_mime("unknown/type"),
        StreamFormat::Unknown
    );
}
#[test]
fn test_stream_format_from_url() {
    assert_eq!(
        StreamFormat::from_url("https://example.com/stream.m3u8"),
        StreamFormat::Hls,
    );
    assert_eq!(
        StreamFormat::from_url("https://example.com/stream.mp3"),
        StreamFormat::Mp3,
    );
    assert_eq!(
        StreamFormat::from_url("https://example.com/stream.aac"),
        StreamFormat::Aac,
    );
    assert_eq!(
        StreamFormat::from_url("https://example.com/stream.ogg"),
        StreamFormat::Ogg,
    );
}
#[test]
fn test_select_best_stream() {
    let streams = vec![
        RadioStream::with_bitrate(
            "https://example.com/low.mp3".to_string(),
            Some("audio/mpeg"),
            Some(64),
            false,
        ),
        RadioStream::with_bitrate(
            "https://example.com/high.mp3".to_string(),
            Some("audio/mpeg"),
            Some(320),
            false,
        ),
    ];
    let best = select_best_stream(&streams);
    assert!(best.is_some());
    assert_eq!(best.unwrap().quality.bitrate, 320);
}
#[test]
fn test_select_best_stream_prefers_primary() {
    let streams = vec![
        RadioStream::with_bitrate(
            "https://example.com/high.mp3".to_string(),
            Some("audio/mpeg"),
            Some(320),
            false,
        ),
        RadioStream::with_bitrate(
            "https://example.com/primary.mp3".to_string(),
            Some("audio/mpeg"),
            Some(128),
            true,
        ),
    ];
    let best = select_best_stream(&streams);
    assert!(best.is_some());
    assert!(best.unwrap().is_primary);
}
#[test]
fn test_stream_quality_json_parsing() {
    let json = r#"{"bitrate":320,"codec":"mp3","sampleRate":44100}"#;
    let quality: StreamQuality = serde_json::from_str(json).unwrap();
    assert_eq!(quality.bitrate, 320);
    assert_eq!(quality.codec, "mp3");
    assert_eq!(quality.sample_rate, 44100);
}
#[test]
fn test_stream_quality_json_serialization() {
    let quality = StreamQuality {
        bitrate: 256,
        codec: "aac".to_string(),
        sample_rate: 48000,
    };
    let json = serde_json::to_string(&quality).unwrap();
    assert!(json.contains("256"));
    assert!(json.contains("aac"));
    assert!(json.contains("48000"));
}
#[test]
fn test_now_playing_display() {
    let np = NowPlaying {
        artist: Some("Artist".to_string()),
        title: Some("Song".to_string()),
        album_art: None,
    };
    assert_eq!(np.display_string(), Some("Artist - Song".to_string()));
    let np_title_only = NowPlaying {
        artist: None,
        title: Some("Song".to_string()),
        album_art: None,
    };
    assert_eq!(np_title_only.display_string(), Some("Song".to_string()));
}
#[test]
fn test_build_station_naddr() {
    let pubkey = "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
    let d_tag = "my-radio-station";
    let naddr = build_station_naddr(pubkey, d_tag);
    assert!(naddr.is_some());
    assert!(naddr.unwrap().starts_with("naddr1"));
}
#[test]
fn test_parse_station_naddr() {
    let pubkey = "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
    let d_tag = "my-radio-station";
    let naddr = build_station_naddr(pubkey, d_tag).unwrap();
    let (parsed_pubkey, parsed_d_tag) = parse_station_naddr(&naddr).unwrap();
    assert_eq!(parsed_pubkey, pubkey);
    assert_eq!(parsed_d_tag, d_tag);
}

fn station_tags(extra: Vec<Tag>) -> Tags {
    let mut tags = vec![
        Tag::custom("d", vec!["st-1".to_string()]),
        Tag::custom("name", vec!["Test FM".to_string()]),
    ];
    tags.extend(extra);
    Tags::from_list(tags)
}

/// WaveFunc genre shape: `["c", genre, "genre"]` parses; a bare `c` tag
/// without the marker is ignored.
#[test]
fn test_genre_parse_c_marker() {
    let tags = station_tags(vec![
        Tag::custom("c", vec!["Jazz".to_string(), "genre".to_string()]),
        Tag::custom("c", vec!["world".to_string(), "genre".to_string()]),
        Tag::custom("c", vec!["france".to_string(), "country".to_string()]),
        Tag::custom("c", vec!["music".to_string()]),
    ]);
    assert_eq!(parse_genre_tags(&tags), vec!["jazz", "world"]);
}

/// Legacy `t` hashtag genres still parse and merge with `c` tags,
/// lowercased and deduplicated.
#[test]
fn test_genre_merge_t_legacy_dedupe_lowercase() {
    let tags = station_tags(vec![
        Tag::custom("c", vec!["Jazz".to_string(), "genre".to_string()]),
        Tag::custom("t", vec!["jazz".to_string()]),
        Tag::custom("t", vec!["Rock".to_string()]),
    ]);
    assert_eq!(parse_genre_tags(&tags), vec!["jazz", "rock"]);
}

/// The exact FIP example tag shape from wavefunc/SPEC.md (c genre tags)
/// yields the expected genre list via `from_event`.
#[test]
fn test_from_event_fip_spec_genres() {
    let keys = nostr::key::Keys::generate();
    let tags = station_tags(vec![
        Tag::custom("c", vec!["jazz".to_string(), "genre".to_string()]),
        Tag::custom("c", vec!["world".to_string(), "genre".to_string()]),
        Tag::custom("c",
            vec!["electronic".to_string(), "genre".to_string()],
        ),
        Tag::custom("stream",
            vec!["https://example.com/live.aac".to_string(), "audio/aac".to_string()],
        ),
    ]);
    let event = EventBuilder::new(Kind::Custom(KIND_RADIO_STATION), "")
        .tags(tags)
        .finalize(&keys)
        .unwrap();
    let station = RadioStation::from_event(&event).unwrap();
    assert_eq!(station.genres, vec!["jazz", "world", "electronic"]);
}

/// Strict WaveFunc SPEC.md shape: `title` is not an alias for `name`.
/// The "disco-vault" Discogs-collection squatter on kind 31237
/// (`d` + `title` + `artist`/`label`/`year`, no stream) must NOT parse
/// as a station.
#[test]
fn test_from_event_rejects_title_without_name() {
    let keys = nostr::key::Keys::generate();
    let tags = Tags::from_list(vec![
        Tag::custom("d", vec!["disco-vault:23".to_string()]),
        Tag::custom(
            "title",
            vec!["Moonshine Recordings Presents Steppin' Forward".to_string()],
        ),
        Tag::custom("artist", vec!["Various Artists".to_string()]),
        Tag::custom("type", vec!["music".to_string()]),
        Tag::custom("year", vec!["2014".to_string()]),
    ]);
    let event = EventBuilder::new(Kind::Custom(KIND_RADIO_STATION), "http://discogs.com/release")
        .tags(tags)
        .finalize(&keys)
        .unwrap();
    let err = RadioStation::from_event(&event).unwrap_err();
    assert!(err.contains("'name' tag"), "unexpected error: {err}");
}

/// `streaming`/`image` (alternate convention) are ignored: only the
/// spec's `stream` tag counts as a stream, and `name` is the only name.
#[test]
fn test_from_event_ignores_streaming_and_image_tags() {
    let keys = nostr::key::Keys::generate();
    let tags = Tags::from_list(vec![
        Tag::custom("d", vec!["st-9".to_string()]),
        Tag::custom("name", vec!["WaveFunc Name".to_string()]),
        Tag::custom("streaming", vec!["https://alt.example/a.mp3".to_string()]),
        Tag::custom("image", vec!["https://alt.example/logo.jpg".to_string()]),
        Tag::custom(
            "stream",
            vec!["https://wavefunc.example/b.mp3".to_string()],
        ),
    ]);
    let event = EventBuilder::new(Kind::Custom(KIND_RADIO_STATION), "")
        .tags(tags)
        .finalize(&keys)
        .unwrap();
    let station = RadioStation::from_event(&event).unwrap();
    assert_eq!(station.name, "WaveFunc Name");
    assert_eq!(station.thumbnail, None); // `image` is not `thumbnail`
    assert_eq!(station.streams.len(), 1); // `streaming` does not count
    assert_eq!(station.streams[0].url, "https://wavefunc.example/b.mp3");
}

/// SPEC.md requires "at least one" stream: `d` + `name` with no
/// `stream` tag and no content-JSON streams is not a station.
#[test]
fn test_from_event_rejects_missing_streams() {
    let keys = nostr::key::Keys::generate();
    let tags = Tags::from_list(vec![
        Tag::custom("d", vec!["st-10".to_string()]),
        Tag::custom("name", vec!["No Streams FM".to_string()]),
    ]);
    let event = EventBuilder::new(Kind::Custom(KIND_RADIO_STATION), "")
        .tags(tags)
        .finalize(&keys)
        .unwrap();
    let err = RadioStation::from_event(&event).unwrap_err();
    assert!(err.contains("no stream"), "unexpected error: {err}");
}

/// Kind 31237 without a `d` tag is malformed for an addressable kind —
/// no coordinate can be built, so it stays rejected (the alternate
/// convention sometimes omits it).
#[test]
fn test_from_event_rejects_missing_d_tag() {
    let keys = nostr::key::Keys::generate();
    let tags = Tags::from_list(vec![
        Tag::custom("name", vec!["No D Tag".to_string()]),
        Tag::custom("stream", vec!["https://example.com/x.mp3".to_string()]),
    ]);
    let event = EventBuilder::new(Kind::Custom(KIND_RADIO_STATION), "")
        .tags(tags)
        .finalize(&keys)
        .unwrap();
    let err = RadioStation::from_event(&event).unwrap_err();
    assert!(err.contains("'d' tag"), "unexpected error: {err}");
}

/// Coalesced coordinate-filter chunker: emits ONE single `Filter` per chunk
/// (avoiding multi-filter REQs rejected as rate-limited by
/// `wss://relay.wavefunc.live`), deduplicating authors and `#d` identifiers.
#[test]
fn test_station_coordinate_filters_chunks() {
    let pk1 = "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
    let pk2 = "c6047f9441ed7d6d3045406e95c07cd85c778e4b8cef3ca7abac09b95c709ee5";
    let coords: Vec<(String, String)> = (0..115)
        .map(|i| {
            let pk = if i % 2 == 0 { pk1 } else { pk2 };
            (pk.to_string(), format!("st-{i}"))
        })
        .collect();
    let filters = station_coordinate_filters(&coords, 50).unwrap();
    assert_eq!(filters.len(), 3); // 50 + 50 + 15 -> 3 single-filter REQs
    let first = &filters[0];
    assert_eq!(first.kinds.as_ref().map(|k| k.len()), Some(1));
    assert_eq!(
        first.authors.as_ref().map(|a| a.len()),
        Some(2),
        "coalesced filter deduplicates authors within a chunk"
    );
    assert_eq!(
        first
            .generic_tags
            .get(&SingleLetterTag::from_char('d').unwrap())
            .map(|ds| ds.len()),
        Some(50),
        "coalesced filter batches all d-tags of the chunk into one REQ"
    );
    assert_eq!(
        filters[2]
            .generic_tags
            .get(&SingleLetterTag::from_char('d').unwrap())
            .map(|ds| ds.len()),
        Some(15)
    );
    // Cross-product verification set matches exact (author, d_tag) pairs only.
    let req_set = requested_coordinate_set(&[
        (pk1.to_string(), "alpha".to_string()),
        (pk2.to_string(), "beta".to_string()),
    ])
    .unwrap();
    assert!(req_set.contains(&(pk1.to_string(), "alpha".to_string())));
    assert!(req_set.contains(&(pk2.to_string(), "beta".to_string())));
    assert!(!req_set.contains(&(pk1.to_string(), "beta".to_string())));
    assert!(!req_set.contains(&(pk2.to_string(), "alpha".to_string())));

    // Featured lists also coalesce into one filter.
    let list_filter = featured_list_coordinate_filter(&[
        (pk1.to_string(), "list-a".to_string()),
        (pk1.to_string(), "list-b".to_string()),
        (pk2.to_string(), "list-c".to_string()),
    ])
    .expect("featured list filter");
    assert_eq!(list_filter.authors.as_ref().map(|a| a.len()), Some(2));
    assert_eq!(
        list_filter
            .generic_tags
            .get(&SingleLetterTag::from_char('d').unwrap())
            .map(|ds| ds.len()),
        Some(3)
    );

    // Invalid pubkey rejects the whole batch (fail closed).
    assert!(station_coordinate_filters(&[("not-a-pubkey".to_string(), "d".to_string())], 50)
        .is_err());
}

#[test]
fn test_fallback_walk_continues_policy() {
    // Full matching page accumulated -> stop.
    assert!(!fallback_walk_continues(25, 25, 50));
    // Sparse window but feed not exhausted and page incomplete -> continue.
    assert!(fallback_walk_continues(3, 25, 50));
    // Short window means end of feed -> stop even with an incomplete page.
    assert!(!fallback_walk_continues(3, 25, 10));
    // Empty window (end of feed) -> stop.
    assert!(!fallback_walk_continues(0, 25, 0));
}

#[test]
fn test_genre_fallback_memo() {
    const GENRE: &str = "memo-test-genre";
    mark_genre_fallback(GENRE);
    assert!(genre_fallback_active(GENRE));
    assert!(!genre_fallback_active("never-marked-genre"));
}

/// Rejection classification matches the `from_event` error strings
/// (which other tests pin), so telemetry buckets stay stable.
#[test]
fn test_rejection_class_mapping() {
    assert_eq!(rejection_class("Missing required 'd' tag (station ID)"), "missing-d-tag");
    assert_eq!(
        rejection_class("Missing required 'name' tag (station name)"),
        "missing-name-tag"
    );
    assert_eq!(
        rejection_class("Station 'X' has no stream in tags or content"),
        "no-playable-stream"
    );
    assert_eq!(rejection_class("Expected kind 31237, got 1"), "other");
    assert_eq!(rejection_class("anything else"), "other");
}

/// Telemetry counts per class; the disco-vault shape (the live
/// squatter) lands in missing-name-tag, never in no-playable-stream
/// confusion.
#[test]
fn test_note_rejection_counts_by_class() {
    let before = *rejection_counts()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get("missing-name-tag")
        .unwrap_or(&0);
    note_rejection("Missing required 'name' tag (station name)");
    note_rejection("Missing required 'name' tag (station name)");
    let after = *rejection_counts()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get("missing-name-tag")
        .unwrap_or(&0);
    assert_eq!(after, before + 2);
}

#[test]
fn test_station_share_naddr_rebuilds_from_coordinate() {
    let keys = nostr::key::Keys::generate();
    let tags = station_tags(vec![Tag::custom("stream",
        vec!["https://example.com/live.mp3".to_string(), "audio/mpeg".to_string()],
    )]);
    let event = EventBuilder::new(Kind::Custom(KIND_RADIO_STATION), "")
        .tags(tags)
        .finalize(&keys)
        .unwrap();
    let mut station = RadioStation::from_event(&event).unwrap();

    // Stored naddr wins when present.
    station.naddr = Some("naddr1stored".to_string());
    assert_eq!(station_share_naddr(&station, "raw"), "naddr1stored");

    // Missing naddr: rebuilt from the coordinate as a valid bech32
    // naddr — never the raw `31237:pubkey:d` coordinate.
    station.naddr = None;
    let rebuilt = station_share_naddr(&station, "raw");
    assert!(rebuilt.starts_with("naddr1"));
    assert_ne!(rebuilt, station.coordinate);
    let (pubkey, d_tag) = parse_station_naddr(&rebuilt).unwrap();
    assert_eq!(pubkey, keys.public_key().to_hex());
    assert_eq!(d_tag, "st-1");
}

#[test]
fn test_from_event_content_description_country_code_and_legacy_language() {
    let keys = nostr::key::Keys::generate();
    let content = serde_json::json!({
        "description": "Late night ambient broadcasts",
        "streams": [
            {
                "url": "https://stream.example/ambient.mp3",
                "format": "audio/mpeg",
                "quality": { "bitrate": 128000, "codec": "mp3", "sampleRate": 44100 },
                "primary": true
            }
        ]
    })
    .to_string();
    let tags = station_tags(vec![
        Tag::custom("countryCode", vec!["us".to_string()]),
        Tag::custom("language", vec!["EN".to_string()]),
        Tag::custom("l", vec!["de".to_string()]),
        Tag::custom("l", vec!["en".to_string()]),
    ]);
    let event = EventBuilder::new(Kind::Custom(KIND_RADIO_STATION), content)
        .tags(tags)
        .finalize(&keys)
        .unwrap();
    let station = RadioStation::from_event(&event).unwrap();
    assert_eq!(
        station.description.as_deref(),
        Some("Late night ambient broadcasts")
    );
    assert_eq!(station.country_code.as_deref(), Some("US"));
    assert_eq!(station.languages, vec!["en", "de"]);
    assert_eq!(station.streams.len(), 1);
    assert_eq!(station.streams[0].bitrate(), Some(128));
    assert_eq!(station.streams[0].format, StreamFormat::Mp3);
}

#[test]
fn test_from_event_iso3166_country_and_empty_mime_codec_fallback() {
    let keys = nostr::key::Keys::generate();
    let tags = station_tags(vec![
        Tag::custom("c", vec!["de".to_string(), "ISO 3166-1".to_string()]),
        Tag::custom(
            "stream",
            vec![
                "https://stream.example/live".to_string(),
                "".to_string(),
                r#"{"bitrate":192000,"codec":"audio/aac","sampleRate":48000}"#.to_string(),
                "primary".to_string(),
            ],
        ),
    ]);
    let event = EventBuilder::new(Kind::Custom(KIND_RADIO_STATION), "")
        .tags(tags)
        .finalize(&keys)
        .unwrap();
    let station = RadioStation::from_event(&event).unwrap();
    assert_eq!(station.country_code.as_deref(), Some("DE"));
    assert_eq!(station.streams[0].format, StreamFormat::Aac);
    assert_eq!(station.streams[0].bitrate(), Some(192));
}

#[test]
fn test_unified_stream_ranking_prefers_https_and_matches_select_best() {
    let streams = vec![
        RadioStream::with_bitrate(
            "http://example.com/high.mp3".to_string(),
            Some("audio/mpeg"),
            Some(320),
            false,
        ),
        RadioStream::with_bitrate(
            "https://example.com/hls.m3u8".to_string(),
            Some("application/vnd.apple.mpegurl"),
            Some(128),
            false,
        ),
        RadioStream::with_bitrate(
            "https://example.com/med.mp3".to_string(),
            Some("audio/mpeg"),
            Some(128),
            false,
        ),
    ];
    let ranked = rank_streams(&streams);
    assert_eq!(ranked[0], 1, "HTTPS HLS should outrank HTTPS MP3 and HTTP MP3");
    assert_eq!(ranked[1], 2, "HTTPS MP3 should outrank HTTP MP3");
    assert_eq!(ranked[2], 0, "HTTP MP3 ranks last");
    assert_eq!(select_best_stream(&streams), Some(&streams[ranked[0]]));
}

#[test]
fn test_build_playback_candidates_cleartext_upgrade_and_preferred_rotation() {
    let streams = vec![
        RadioStream::new(
            "http://radio.example/stream.mp3".to_string(),
            Some("audio/mpeg"),
            StreamQuality {
                bitrate: 128,
                codec: "mp3".to_string(),
                sample_rate: 44100,
            },
            true,
        ),
        RadioStream::new(
            "http://radio.example/live".to_string(),
            Some("application/vnd.apple.mpegurl"),
            StreamQuality {
                bitrate: 96,
                codec: "aac".to_string(),
                sample_rate: 44100,
            },
            false,
        ),
        RadioStream::new(
            "javascript:alert(1)".to_string(),
            Some("audio/mpeg"),
            StreamQuality::default(),
            false,
        ),
    ];

    // On HTTPS Web / Android (`cleartext_blocked = true`), HTTP upgrades to HTTPS
    // and MIME-declared HLS preserves `is_hls = true` even without `.m3u8` in URL.
    let (upgraded, all_http_only) = build_playback_candidates(&streams, Some(1), true);
    assert!(all_http_only);
    assert_eq!(upgraded.len(), 2);
    assert_eq!(upgraded[0].url, "https://radio.example/live");
    assert!(upgraded[0].is_hls);
    assert!(upgraded[0].was_http_upgraded);
    assert_eq!(upgraded[1].url, "https://radio.example/stream.mp3");
    assert!(!upgraded[1].is_hls);
    assert!(upgraded[1].was_http_upgraded);

    // On Desktop (`cleartext_blocked = false`), raw HTTP is preserved untouched.
    let (desktop, desktop_all_http) = build_playback_candidates(&streams, None, false);
    assert!(desktop_all_http);
    assert_eq!(desktop[0].url, "http://radio.example/stream.mp3");
    assert!(!desktop[0].was_http_upgraded);
}

#[test]
fn test_build_station_naddr_includes_radio_relay_hint() {
    let pubkey = "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
    let naddr = build_station_naddr(pubkey, "my-station").unwrap();
    let (parsed_pk, parsed_d, hints) = parse_station_naddr_with_hints(&naddr).unwrap();
    assert_eq!(parsed_pk, pubkey);
    assert_eq!(parsed_d, "my-station");
    assert!(
        hints
            .iter()
            .any(|h| h.trim_end_matches('/') == crate::stores::relay::specialty_urls::RADIO),
        "expected radio relay hint in {hints:?}"
    );
}

#[test]
fn test_sanitize_nip50_query_and_tokenized_search_matcher() {
    assert_eq!(sanitize_nip50_radio_query(""), None);
    assert_eq!(sanitize_nip50_radio_query("a"), None);
    assert_eq!(sanitize_nip50_radio_query(" a "), None);
    assert_eq!(sanitize_nip50_radio_query("fm"), Some("fm".to_string()));
    let long = "x".repeat(120);
    assert_eq!(sanitize_nip50_radio_query(&long).unwrap().len(), 80);

    let station = RadioStation {
        event_id: "ev".to_string(),
        pubkey: "aa".repeat(32),
        d_tag: "flux".to_string(),
        coordinate: format!("31237:{}:flux", "aa".repeat(32)),
        naddr: None,
        name: "FLUX FM-KlubRadio".to_string(),
        description: Some("Berlin indie and electronic".to_string()),
        thumbnail: None,
        website: None,
        location: Some("Berlin".to_string()),
        country_code: Some("DE".to_string()),
        genres: vec!["electronic".to_string(), "indie".to_string()],
        languages: vec!["de".to_string()],
        streams: Vec::new(),
        created_at: 100,
    };
    assert!(matches_station_search(&station, "flux fm"));
    assert!(matches_station_search(&station, "berlin indie"));
    assert!(matches_station_search(&station, "de electronic"));
    assert!(!matches_station_search(&station, "flux jazz"));
}

#[test]
fn test_parse_observer_ranking_health_and_track_events() {
    let keys = nostr::key::Keys::generate();
    let now = 2_000_000_000u64;
    let coord = format!("31237:{}:soma", keys.public_key().to_hex());

    let ranking_ev = EventBuilder::new(
        Kind::Custom(KIND_STATION_RANKING),
        serde_json::json!({
            "metric": "best-signal",
            "window": "latest",
            "generatedAt": now,
            "entries": [{ "stationAddress": coord, "value": 98.5 }]
        })
        .to_string(),
    )
    .tags([
        Tag::custom("d", vec!["best-signal:latest"]),
        Tag::custom("expiration", vec![(now + 3600).to_string()]),
    ])
    .finalize(&keys)
    .unwrap();
    let parsed = parse_station_ranking_event(&ranking_ev, now).unwrap();
    assert_eq!(parsed.metric, "best-signal");
    assert_eq!(parsed.entries.len(), 1);
    // Expired snapshot must be dropped.
    assert!(parse_station_ranking_event(&ranking_ev, now + 4000).is_none());

    let health_ev = EventBuilder::new(
        Kind::Custom(KIND_STATION_HEALTH),
        serde_json::json!({
            "stationAddress": coord,
            "status": "up",
            "score": 96,
            "checkedAt": now,
            "latencyMs": 140,
            "insecure": false
        })
        .to_string(),
    )
    .tags([
        Tag::custom("d", vec![coord.clone()]),
        Tag::custom("a", vec![coord.clone()]),
    ])
    .finalize(&keys)
    .unwrap();
    let health = parse_station_health_event(&health_ev, now).unwrap();
    assert_eq!(health.status, "up");
    assert_eq!(health.latency_ms, Some(140));

    let track_ev = EventBuilder::new(
        Kind::Custom(KIND_STATION_NOW_PLAYING),
        serde_json::json!({
            "stationAddress": coord,
            "observedAt": now,
            "artist": "Boards of Canada",
            "title": "Roygbiv"
        })
        .to_string(),
    )
    .tags([
        Tag::custom("d", vec![coord.clone()]),
        Tag::custom("a", vec![coord]),
    ])
    .finalize(&keys)
    .unwrap();
    let track = parse_station_observed_track_event(&track_ev, now).unwrap();
    assert_eq!(
        track.display_string().as_deref(),
        Some("Boards of Canada - Roygbiv")
    );
}

#[test]
fn test_split_window_isolates_wavefunc_cursor_from_old_pool_events() {
    let keys = nostr::key::Keys::generate();
    let make_station_event = |d: &str, name: &str, ts: u64| {
        EventBuilder::new(Kind::Custom(KIND_RADIO_STATION), "")
            .tags([
                Tag::custom("d", vec![d.to_string()]),
                Tag::custom("name", vec![name.to_string()]),
                Tag::custom(
                    "stream",
                    vec![format!("https://stream.example.com/{d}.mp3"), "audio/mpeg".to_string()],
                ),
            ])
            .custom_created_at(Timestamp::from_secs(ts))
            .finalize(&keys)
            .unwrap()
    };

    // WaveFunc returns a full page (limit = 2) of recent 2026 stations.
    let wavefunc_events = vec![
        make_station_event("wf-1", "WF Newest", 1_770_000_200),
        make_station_event("wf-2", "WF Second", 1_770_000_100),
    ];
    // General pool is sparse and returns a single 2023 station.
    let pool_events = vec![make_station_event("pool-old", "Old Pool Station", 1_690_000_000)];

    let prev = RadioBrowseCursor::default();
    let existing = HashSet::new();
    let (stations, next) = process_split_station_window(
        Some(&wavefunc_events),
        Some(&pool_events),
        &prev,
        2,
        &existing,
        None,
        true,
        true,
    );

    assert_eq!(stations.len(), 3);
    // Deterministic newest-first sort.
    assert_eq!(stations[0].d_tag, "wf-1");
    assert_eq!(stations[1].d_tag, "wf-2");
    assert_eq!(stations[2].d_tag, "pool-old");
    // WaveFunc cursor MUST stay at 2026 (not dragged to 2023!) and remain non-exhausted.
    assert_eq!(next.radio_relay_until, Some(1_770_000_100));
    assert!(!next.radio_relay_exhausted);
    // General pool returned 1 < 2 raw events so only the pool is exhausted.
    assert_eq!(next.pool_until, Some(1_690_000_000));
    assert!(next.pool_exhausted);
    assert!(next.has_more());
}

#[test]
fn test_split_window_uses_raw_count_for_exhaustion_with_squatters_and_collisions() {
    let keys = nostr::key::Keys::generate();
    let valid_ev = EventBuilder::new(Kind::Custom(KIND_RADIO_STATION), "")
        .tags([
            Tag::custom("d", vec!["valid-1".to_string()]),
            Tag::custom("name", vec!["Valid FM".to_string()]),
            Tag::custom(
                "stream",
                vec!["https://stream.example.com/valid.mp3".to_string(), "audio/mpeg".to_string()],
            ),
        ])
        .custom_created_at(Timestamp::from_secs(1_770_000_500))
        .finalize(&keys)
        .unwrap();
    // Non-station kind-31237 squatter (missing name & stream) rejected by parser.
    let squatter_ev = EventBuilder::new(Kind::Custom(KIND_RADIO_STATION), "disco")
        .tags([Tag::custom("d", vec!["squatter-1".to_string()])])
        .custom_created_at(Timestamp::from_secs(1_770_000_400))
        .finalize(&keys)
        .unwrap();

    // Limit = 2, raw count = 2, parsed count = 1: MUST NOT declare exhaustion!
    let (stations, next) = process_split_station_window(
        Some(&[valid_ev.clone(), squatter_ev.clone()]),
        None,
        &RadioBrowseCursor::default(),
        2,
        &HashSet::new(),
        None,
        true,
        false,
    );
    assert_eq!(stations.len(), 1);
    assert!(!next.radio_relay_exhausted);
    assert_eq!(next.radio_relay_until, Some(1_770_000_400));

    // Bulk-migration collision: all raw events share the exact previous cursor second
    // and produce zero new unique stations -> cursor steps to ts - 1.
    let mut existing = HashSet::new();
    existing.insert(stations[0].coordinate.clone());
    let dup_ts = 1_770_000_500;
    let same_sec_squatter = EventBuilder::new(Kind::Custom(KIND_RADIO_STATION), "disco2")
        .tags([Tag::custom("d", vec!["squatter-2".to_string()])])
        .custom_created_at(Timestamp::from_secs(dup_ts))
        .finalize(&keys)
        .unwrap();
    let prev = RadioBrowseCursor {
        radio_relay_until: Some(dup_ts),
        radio_relay_exhausted: false,
        pool_until: None,
        pool_exhausted: true,
    };
    let (_stations2, stepped) = process_split_station_window(
        Some(&[valid_ev, same_sec_squatter]),
        None,
        &prev,
        2,
        &existing,
        None,
        true,
        false,
    );
    assert!(!stepped.radio_relay_exhausted);
    assert_eq!(stepped.radio_relay_until, Some(dup_ts - 1));
}

#[test]
fn test_dedupe_and_sort_stations_keeps_newest_revision_per_coordinate() {
    let keys = nostr::key::Keys::generate();
    let mk = |d: &str, name: &str, ts: u64| {
        let ev = EventBuilder::new(Kind::Custom(KIND_RADIO_STATION), "")
            .tags([
                Tag::custom("d", vec![d.to_string()]),
                Tag::custom("name", vec![name.to_string()]),
                Tag::custom(
                    "stream",
                    vec![format!("https://stream.example.com/{d}.mp3"), "audio/mpeg".to_string()],
                ),
            ])
            .custom_created_at(Timestamp::from_secs(ts))
            .finalize(&keys)
            .unwrap();
        RadioStation::from_event(&ev).unwrap()
    };

    let old_rev = mk("same-station", "Old Name", 100);
    let new_rev = mk("same-station", "New Name", 200);
    let other = mk("other-station", "Other", 150);

    let result = dedupe_and_sort_stations(vec![old_rev, other, new_rev]);
    assert_eq!(result.len(), 2);
    assert_eq!(result[0].name, "New Name");
    assert_eq!(result[1].name, "Other");
}
