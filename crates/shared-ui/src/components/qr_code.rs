//! A QR code, drawn as SVG elements.

use dioxus::prelude::*;
use qrcode::{Color, QrCode};

/// The blank margin around the code, in modules. A scanner needs it to see
/// where the code starts.
const QUIET_ZONE: usize = 4;

/// The drawing of a QR code for `value`: the side of the square (modules and
/// the margin) and its dark modules as one path, a closed square each.
///
/// A value too long to be a QR code is the blank square: the caller has the
/// value and should offer it as text beside the code.
fn drawing(value: &[u8]) -> (usize, String) {
    let Ok(code) = QrCode::new(value) else {
        return (2 * QUIET_ZONE, String::new());
    };
    let modules = code.width();
    let mut path = String::with_capacity(modules * modules / 2 * 12);
    for (at, color) in code.to_colors().into_iter().enumerate() {
        if color == Color::Dark {
            path.push_str(&format!(
                "M{} {}h1v1h-1z",
                at % modules + QUIET_ZONE,
                at / modules + QUIET_ZONE
            ));
        }
    }
    (modules + 2 * QUIET_ZONE, path)
}

/// Whether `value` is short enough to be a QR code.
pub fn is_encodable(value: &str) -> bool {
    QrCode::new(value.as_bytes()).is_ok()
}

/// A QR code for `value`. It is an SVG element, so it scales to whatever box
/// the caller gives it (`class`), and it is drawn as elements — not as an SVG
/// string pushed into the page as HTML.
#[component]
pub fn QrCodeSvg(
    value: ReadSignal<String>,
    /// What the code holds, for assistive technology.
    #[props(default)]
    label: Option<String>,
    #[props(default)]
    class: Option<String>,
) -> Element {
    let drawing = use_memo(move || drawing(value.read().as_bytes()));
    let (side, path) = &*drawing.read();

    rsx! {
        svg {
            class,
            view_box: "0 0 {side} {side}",
            shape_rendering: "crispEdges",
            role: "img",
            "aria-label": label.unwrap_or_else(|| "QR code".to_string()),
            rect { x: "0", y: "0", width: "{side}", height: "{side}", fill: "#ffffff" }
            path { d: "{path}", fill: "#000000" }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The drawing is a square with the margin on every side, and every dark
    /// module a closed square inside it — starting with the one a scanner
    /// looks for first, the top-left finder pattern's corner.
    #[test]
    fn the_drawing_is_a_square_of_closed_squares_with_a_margin() {
        let (side, path) = drawing(b"nostr.blue");
        assert_eq!(side, 21 + 2 * QUIET_ZONE, "version 1 is 21 modules");
        for square in path.split('z').filter(|square| !square.is_empty()) {
            let (x, y) = square
                .strip_prefix('M')
                .and_then(|square| square.strip_suffix("h1v1h-1"))
                .and_then(|place| place.split_once(' '))
                .unwrap_or_else(|| panic!("a closed unit square, got {square}"));
            for at in [x, y] {
                let at: usize = at.parse().expect("a number");
                assert!((QUIET_ZONE..side - QUIET_ZONE).contains(&at), "{square}");
            }
        }
        assert!(path.contains(&format!("M{QUIET_ZONE} {QUIET_ZONE}h1v1h-1z")));
    }

    /// A value that is not a QR code gives the blank square, not an error the
    /// caller has to handle.
    #[test]
    fn a_value_too_long_is_the_blank_square() {
        assert!(QrCode::new(vec![b'x'; 4000]).is_err());
        assert_eq!(drawing(&[b'x'; 4000]), (2 * QUIET_ZONE, String::new()));
        assert_ne!(drawing(b"lightning:lnbc1").1, String::new());
    }
}
