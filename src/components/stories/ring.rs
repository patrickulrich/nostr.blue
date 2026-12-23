//! The story ring: a circle around an avatar divided into one arc per
//! story of the last 24 hours — coloured when not yet watched, grey when
//! watched.

use dioxus::prelude::*;

/// Where the arcs of a ring of `count` equal parts start and how far they
/// sweep, **in degrees, clockwise from the top**. With one part the ring is
/// whole; with more, a small gap separates the parts, shrinking as the count
/// grows so every part stays visible.
pub fn ring_arcs(count: usize) -> Vec<(f64, f64)> {
    if count == 0 {
        return Vec::new();
    }
    let full = 360.0;
    let top = 0.0;
    if count == 1 {
        return vec![(top, full)];
    }
    let part = full / count as f64;
    // Radians in the reference design; degrees here.
    let gap = (0.16 * 180.0 / std::f64::consts::PI).min(part * 0.3);
    (0..count)
        .map(|i| (top + part * i as f64 + gap / 2.0, part - gap))
        .collect()
}

/// What one part of a ring says about its story.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RingSegment {
    /// Not watched yet (public): the brand gradient.
    Unseen,
    /// Not watched yet (Close Friends encrypted story): emerald accent.
    CloseFriends,
    /// Watched: a quiet grey.
    Seen,
}

/// Brand gradient of an unwatched ring: ember to twilight.
const RING_GRADIENT: [(&str, &str); 3] = [
    ("0%", "#FFB36B"),
    ("50%", "#EF6F8E"),
    ("100%", "#9B7BFF"),
];

/// Vivid emerald stroke for unseen Close Friends stories.
const CLOSE_FRIENDS_COLOR: &str = "#10B981";

/// Colour of a watched segment, legible on light and dark backgrounds.
const SEEN_COLOR: &str = "#8a8a97";

/// One ring, drawn as SVG arcs. `gradient_id` must be unique among the
/// gradients currently on screen (SVG ids are document-global).
///
/// Pass `container_class` (e.g. `"w-[106px] h-[106px] sm:w-[122px] sm:h-[122px]"`)
/// when the ring should scale responsively via SVG `viewBox` instead of a fixed
/// pixel inline style.
#[component]
pub fn StoryRing(
    segments: Vec<RingSegment>,
    gradient_id: String,
    #[props(default = 66)] size: u32,
    #[props(default = 2.5)] stroke_width: f64,
    #[props(default)] container_class: Option<String>,
    children: Element,
) -> Element {
    let total = size as f64;
    let radius = (total - stroke_width) / 2.0;
    let center = total / 2.0;
    let arcs = ring_arcs(segments.len());
    let responsive = container_class.is_some();
    let wrapper_class = match container_class {
        Some(cls) => format!("relative shrink-0 {cls}"),
        None => "relative shrink-0".to_string(),
    };
    let wrapper_style = if responsive {
        String::new()
    } else {
        format!("width:{total}px;height:{total}px;")
    };
    let svg_class = if responsive {
        "absolute inset-0 w-full h-full"
    } else {
        "absolute inset-0"
    };
    rsx! {
        div { class: "{wrapper_class}",
            style: "{wrapper_style}",
            svg {
                "aria-hidden": "true",
                width: if responsive { "100%".to_string() } else { format!("{total}") },
                height: if responsive { "100%".to_string() } else { format!("{total}") },
                view_box: "0 0 {total} {total}",
                class: "{svg_class}",
                defs {
                    linearGradient {
                        id: "{gradient_id}",
                        x1: "0%", y1: "0%", x2: "100%", y2: "100%",
                        for (offset, color) in RING_GRADIENT {
                            stop { offset: "{offset}", stop_color: "{color}" }
                        }
                    }
                }
                if segments.len() == 1 {
                    circle {
                        cx: "{center}",
                        cy: "{center}",
                        r: "{radius}",
                        fill: "none",
                        stroke: segment_stroke(segments.first().copied().unwrap_or(RingSegment::Unseen), &gradient_id),
                        stroke_width: "{stroke_width}",
                    }
                } else {
                    for (i, (start, sweep)) in arcs.iter().enumerate() {
                        path {
                            d: arc_path(center, center, radius, *start, *sweep),
                            fill: "none",
                            stroke: segment_stroke(segments.get(i).copied().unwrap_or(RingSegment::Unseen), &gradient_id),
                            stroke_width: "{stroke_width}",
                            stroke_linecap: "round",
                        }
                    }
                }
            }
            div {
                class: "absolute inset-0 flex items-center justify-center",
                {children}
            }
        }
    }
}

fn segment_stroke(segment: RingSegment, gradient_id: &str) -> String {
    match segment {
        RingSegment::Unseen => format!("url(#{gradient_id})"),
        RingSegment::CloseFriends => CLOSE_FRIENDS_COLOR.to_string(),
        RingSegment::Seen => SEEN_COLOR.to_string(),
    }
}

/// SVG path of one arc: centre `(cx, cy)`, radius `r`, starting
/// `start_deg` clockwise from the top and sweeping `sweep_deg`.
fn arc_path(cx: f64, cy: f64, r: f64, start_deg: f64, sweep_deg: f64) -> String {
    let point = |deg: f64| {
        let rad = deg.to_radians();
        (cx + r * rad.sin(), cy - r * rad.cos())
    };
    let (x1, y1) = point(start_deg);
    let (x2, y2) = point(start_deg + sweep_deg);
    let large = if sweep_deg > 180.0 { 1 } else { 0 };
    format!("M {x1:.3} {y1:.3} A {r} {r} 0 {large} 1 {x2:.3} {y2:.3}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_single_story_is_a_whole_ring() {
        assert_eq!(ring_arcs(1), vec![(0.0, 360.0)]);
    }

    #[test]
    fn nobody_no_ring() {
        assert!(ring_arcs(0).is_empty());
    }

    #[test]
    fn n_stories_divide_the_ring_into_n_equal_parts() {
        for n in [2usize, 3, 4, 5, 9] {
            let arcs = ring_arcs(n);
            assert_eq!(arcs.len(), n);
            let part = 360.0 / n as f64;
            let gap = (0.16 * 180.0 / std::f64::consts::PI).min(part * 0.3);
            for (i, (start, sweep)) in arcs.iter().enumerate() {
                let expected_start = part * i as f64 + gap / 2.0;
                assert!(
                    (start - expected_start).abs() < 1e-9,
                    "segment {i} of {n} starts at {start}, expected {expected_start}"
                );
                assert!((sweep - (part - gap)).abs() < 1e-9);
            }
            // Full coverage, no overlap.
            let total: f64 = arcs.iter().map(|(_, s)| s).sum();
            assert!(total < 360.0 && total > 360.0 * 0.7, "total sweep {total}");
        }
    }

    #[test]
    fn a_crowd_of_stories_keeps_every_part_visible() {
        // The gap shrinks with the part so sweeps stay positive.
        let arcs = ring_arcs(60);
        assert_eq!(arcs.len(), 60);
        assert!(arcs.iter().all(|(_, sweep)| *sweep > 0.5));
    }

    #[test]
    fn the_first_story_starts_at_the_top_running_clockwise() {
        let (start, _) = ring_arcs(4)[0];
        assert!(start > 0.0 && start < 15.0);
        // Clockwise from the top: the second arc starts further along.
        assert!(ring_arcs(4)[1].0 > ring_arcs(4)[0].0);
    }

    #[test]
    fn arc_paths_reach_the_top_starting_point() {
        // An arc starting at 0° (top) begins at (cx, cy - r).
        let d = arc_path(33.0, 33.0, 30.0, 0.0, 90.0);
        assert!(d.starts_with("M 33.000 3.000"), "path was {d}");
        // And one sweeping 90° clockwise ends at (cx + r, cy).
        assert!(d.ends_with("A 30 30 0 0 1 63.000 33.000"), "path was {d}");
    }

    #[test]
    fn close_friends_segment_uses_emerald_stroke() {
        assert_eq!(segment_stroke(RingSegment::CloseFriends, "g1"), CLOSE_FRIENDS_COLOR);
        assert_eq!(segment_stroke(RingSegment::Unseen, "g1"), "url(#g1)");
        assert_eq!(segment_stroke(RingSegment::Seen, "g1"), SEEN_COLOR);
    }
}
