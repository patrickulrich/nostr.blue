//! NUT-16 animated QR display for Cashu tokens.
//!
//! Tokens that fit a single QR frame render as a static code of the plain
//! `cashuA…`/`cashuB…` string (universally scannable, including by wallets
//! without NUT-16 support). Larger tokens are fountain-encoded as
//! `ur:bytes` fragments (UR payload = CBOR byte string of the serialized
//! token — the de-facto standard cashu.me and the cdk reference
//! implementation use) and cycled frame by frame until the receiver
//! completes. Frame parameters follow the reference implementations:
//! ~150 ms per frame, fragment size tuned for scanner reliability.

use dioxus::prelude::*;
use nostrblue_protocol::cashu_types::decode_cashu_token_offline;
use nostrblue_protocol::nips::cashu_ur::{CashuTokenUrEncoder, DEFAULT_MAX_FRAGMENT_LENGTH};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::components::QrCodeSvg;

/// Default milliseconds a fragment stays on screen before advancing.
/// cashu.me's default; fast enough for fountain codes to complete quickly,
/// slow enough for handheld scanners to lock on.
const FRAME_INTERVAL_MS: u32 = 150;

/// NUT-16 animated QR for a Cashu token.
///
/// Falls back to a single static frame when the token fits one QR. Shows
/// fragment progress (frame i of n); the fountain stream loops indefinitely,
/// so receivers can join mid-animation. On any encode failure the signals
/// stay empty — the caller's token string and copy button remain the
/// always-available channel.
#[component]
pub fn AnimatedQr(token: String) -> Element {
    let mut current_frame = use_signal(String::new);
    let mut frame_index = use_signal(|| 0usize);
    let mut fragment_count = use_signal(|| 0usize);
    let generation = use_stale_guard();

    use_effect(use_reactive(&token, move |token: String| {
        // Retire any previous animation loop, then start a fresh one.
        // `generation` is read UNTRACKED (`peek`): a tracked read here would
        // subscribe this effect to the very signal it writes on the next
        // line, re-running the effect forever. The loop below compares
        // against the signal untracked for the same reason — a frame tick
        // is a plain check, not a subscription.
        let my_gen = generation.bump();
        current_frame.set(String::new());
        frame_index.set(0);
        fragment_count.set(0);

        spawn(async move {
            if decode_cashu_token_offline(&token).is_err() {
                return;
            }
            let mut encoder = match CashuTokenUrEncoder::new(&token, DEFAULT_MAX_FRAGMENT_LENGTH) {
                Ok(e) => e,
                Err(_) => return,
            };
            let count = encoder.fragment_count();
            fragment_count.set(count);

            if count <= 1 {
                // Plain single-frame token: display the raw string, not
                // the UR form — scannable by every wallet, NUT-16 or not.
                current_frame.set(token.clone());
                frame_index.set(1);
                return;
            }

            loop {
                if generation.current() != my_gen {
                    break;
                }
                let part = match encoder.next_part() {
                    Ok(p) => p,
                    Err(_) => break,
                };
                let idx = encoder.current_index();
                current_frame.set(part);
                frame_index.set(idx);
                crate::platform::timer::sleep_ms(FRAME_INTERVAL_MS).await;
            }
        });
    }));


    rsx! {
        div { class: "flex flex-col items-center gap-2",
            div {
                class: "bg-white rounded-lg p-3 border border-border",
                QrCodeSvg {
                    // The frame changes about seven times a second; passing the signal directly
                    // lets `QrCodeSvg`'s `use_memo` redraw reactively without re-boxing.
                    value: current_frame,
                    label: "A QR code with the token, one frame at a time".to_string(),
                    class: "block w-[220px] h-[220px]".to_string(),
                }
            }
            if fragment_count() > 1 {
                div { class: "text-xs text-muted-foreground",
                    "frame {frame_index()} / {fragment_count()} — keep scanning until it completes"
                }
            }
        }
    }
}

