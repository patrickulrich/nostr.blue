//! NIP-92 `imeta` waveform parser and interactive scrubbable `VoiceWaveform`.
use crate::hooks::use_stale_guard;
use dioxus::prelude::*;
use nostr_sdk::prelude::Event as NostrEvent;
use std::rc::Rc;

/// Parse NIP-92 `imeta` `waveform <s0> <s1> ...` samples (`0..=100`) from an event.
///
/// Falls back to a subtle deterministic contour seeded from `event.id` bytes
/// when the event carries no `waveform` field in `imeta`, so every clip still
/// renders a tactile, scrubbable bar display.
pub fn parse_imeta_waveform(event: &NostrEvent) -> Vec<u8> {
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(|s| s.as_str()) != Some("imeta") {
            continue;
        }
        for entry in slice.iter().skip(1) {
            if let Some(rest) = entry.strip_prefix("waveform ") {
                let parsed: Vec<u8> = rest
                    .split_whitespace()
                    .filter_map(|tok| tok.parse::<u16>().ok())
                    .map(|v| v.min(100) as u8)
                    .collect();
                if !parsed.is_empty() {
                    return parsed;
                }
            }
        }
    }
    // Deterministic fallback contour (gentle speech-like envelope) from event ID.
    let bytes = event.id.as_bytes();
    (0..48usize)
        .map(|i| {
            let b = bytes[i % bytes.len()] as f32 / 255.0;
            let env = ((i as f32 / 47.0) * std::f32::consts::PI).sin().max(0.25);
            ((18.0 + b * 68.0) * env).round().clamp(14.0, 92.0) as u8
        })
        .collect()
}

/// Resample arbitrary waveform sample arrays to `target_bars` normalized bar
/// heights (`0.14..=1.0`).
pub fn normalize_waveform_bars(samples: &[u8], target_bars: usize) -> Vec<f32> {
    if target_bars == 0 {
        return Vec::new();
    }
    if samples.is_empty() {
        return vec![0.2; target_bars];
    }
    let peak = samples.iter().copied().max().unwrap_or(0).max(1) as f32;
    let scale = if peak > 100.0 { peak } else { 100.0_f32.max(peak) };
    (0..target_bars)
        .map(|i| {
            let start = (i * samples.len()) / target_bars;
            let end = (((i + 1) * samples.len()) / target_bars).max(start + 1).min(samples.len());
            let mut max_v = 0u8;
            for &s in &samples[start..end] {
                if s > max_v {
                    max_v = s;
                }
            }
            let ratio = (max_v as f32 / scale).clamp(0.0, 1.0);
            (0.14 + ratio * 0.86).clamp(0.14, 1.0)
        })
        .collect()
}

/// Interactive scrubbable bar waveform for voice message playback & preview.
///
/// Supports click and drag scrubbing across Web, Desktop, and Android via
/// `MountedData::get_client_rect()`.
#[component]
pub fn VoiceWaveform(
    samples: Vec<u8>,
    /// Playback progress fraction (`0.0..=1.0`).
    progress: f64,
    #[props(default = 44)] bar_count: usize,
    #[props(default = false)] active: bool,
    #[props(default)] on_seek: Option<EventHandler<f64>>,
) -> Element {
    let mut mounted: Signal<Option<Rc<MountedData>>> = use_signal(|| None);
    let mut is_scrubbing = use_signal(|| false);
    let mut scrub_fraction = use_signal(|| None::<f64>);
    let mut cached_rect = use_signal(|| (0.0f64, 1.0f64));
    let scrub_guard = use_stale_guard();

    let bars = normalize_waveform_bars(&samples, bar_count);
    let display_progress = scrub_fraction.read().unwrap_or(progress).clamp(0.0, 1.0);
    let interactive = on_seek.is_some();

    rsx! {
        div {
            class: if interactive {
                "relative h-10 flex items-center gap-[2px] cursor-pointer touch-none select-none w-full"
            } else {
                "relative h-10 flex items-center gap-[2px] select-none w-full"
            },
            role: if interactive { "slider" } else { "presentation" },
            aria_label: if interactive { "Audio waveform scrubber" } else { "" },
            aria_valuemin: "0",
            aria_valuemax: "100",
            aria_valuenow: "{(display_progress * 100.0).round() as u32}",
            onmounted: move |evt| mounted.set(Some(evt.data())),
            onclick: move |evt: MouseEvent| {
                if interactive {
                    evt.stop_propagation();
                }
            },
            onpointerdown: move |evt: Event<PointerData>| {
                if !interactive {
                    return;
                }
                evt.stop_propagation();
                let client_x = evt.client_coordinates().x;
                let stamp = scrub_guard.bump();
                let Some(el) = mounted.read().clone() else {
                    return;
                };
                spawn(async move {
                    if let Ok(rect) = el.get_client_rect().await {
                        if scrub_guard.is_stale(stamp) {
                            return;
                        }
                        let left = rect.origin.x;
                        let width = rect.size.width.max(1.0);
                        let frac = ((client_x - left) / width).clamp(0.0, 1.0);
                        cached_rect.set((left, width));
                        scrub_fraction.set(Some(frac));
                        is_scrubbing.set(true);
                    }
                });
            },
            onpointermove: move |evt: Event<PointerData>| {
                if !interactive || !*is_scrubbing.read() {
                    return;
                }
                evt.stop_propagation();
                let (left, width) = *cached_rect.read();
                if width > 1.0 {
                    let frac = ((evt.client_coordinates().x - left) / width).clamp(0.0, 1.0);
                    scrub_fraction.set(Some(frac));
                }
            },
            onpointerup: move |evt: Event<PointerData>| {
                if !interactive {
                    return;
                }
                evt.stop_propagation();
                let _ = scrub_guard.bump();
                let target = scrub_fraction.read().to_owned();
                is_scrubbing.set(false);
                scrub_fraction.set(None);
                if let (Some(frac), Some(cb)) = (target, on_seek) {
                    cb.call(frac);
                }
            },
            onpointercancel: move |_| {
                let _ = scrub_guard.bump();
                is_scrubbing.set(false);
                scrub_fraction.set(None);
            },
            onpointerleave: move |_| {
                if *is_scrubbing.read() {
                    let _ = scrub_guard.bump();
                    let target = scrub_fraction.read().to_owned();
                    is_scrubbing.set(false);
                    scrub_fraction.set(None);
                    if let (Some(frac), Some(cb)) = (target, on_seek) {
                        cb.call(frac);
                    }
                }
            },
            for (idx, h) in bars.iter().enumerate() {
                {
                    let bar_frac = (idx as f64 + 0.5) / (bars.len().max(1) as f64);
                    let played = bar_frac <= display_progress;
                    let pct_h = (*h * 100.0).round().clamp(14.0, 100.0);
                    let bar_class = if played {
                        if active {
                            "flex-1 rounded-full bg-blue-500 transition-colors duration-75"
                        } else {
                            "flex-1 rounded-full bg-blue-500/80 transition-colors duration-75"
                        }
                    } else {
                        "flex-1 rounded-full bg-muted-foreground/30 hover:bg-muted-foreground/50 transition-colors duration-75"
                    };
                    rsx! {
                        div {
                            key: "bar-{idx}",
                            class: "{bar_class}",
                            style: "height: {pct_h:.0}%; min-width: 2px;",
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Kind, Tag};
    use nostr::key::Keys;

    #[test]
    fn parse_imeta_waveform_extracts_clamped_samples() {
        let keys = Keys::generate();
        let ev = EventBuilder::new(Kind::VoiceMessage, "https://cdn.example/v.webm")
            .tag(Tag::custom(
                "imeta",
                [
                    "url https://cdn.example/v.webm",
                    "m audio/webm",
                    "duration 12",
                    "waveform 0 25 50 100 180",
                ],
            ))
            .finalize(&keys)
            .unwrap();
        assert_eq!(parse_imeta_waveform(&ev), vec![0, 25, 50, 100, 100]);
    }

    #[test]
    fn parse_imeta_waveform_falls_back_deterministically_when_missing() {
        let keys = Keys::generate();
        let ev = EventBuilder::new(Kind::VoiceMessage, "https://cdn.example/v.webm")
            .finalize(&keys)
            .unwrap();
        let w1 = parse_imeta_waveform(&ev);
        let w2 = parse_imeta_waveform(&ev);
        assert_eq!(w1.len(), 48);
        assert_eq!(w1, w2);
        assert!(w1.iter().all(|&v| (14..=92).contains(&v)));
    }

    #[test]
    fn normalize_waveform_bars_resamples_and_clamps() {
        let bars = normalize_waveform_bars(&[0, 50, 100, 25], 8);
        assert_eq!(bars.len(), 8);
        assert!(bars.iter().all(|&h| (0.14..=1.0).contains(&h)));
        assert!(bars[4] > bars[0]);
    }
}
