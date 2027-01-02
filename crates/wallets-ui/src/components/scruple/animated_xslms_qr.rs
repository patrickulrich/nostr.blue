//! Animated `xslms1:` / `xslms1:c:` QR Code Player for Scruple Multisig Ceremonies & Cosigning.
//!
//! Renders a static QR for single-frame payloads (`<= 1,200` chars) and a smooth,
//! user-controllable animated QR loop for multi-frame `xslms1:c:` streams, strictly
//! obeying Dioxus 0.7 reactivity rules (`use_stale_guard`, `interval_ms.peek()`,
//! `frame_index.with_mut`, `platform::timer::sleep_ms`, panic-free `use_drop`).

use dioxus::core::use_drop;
use dioxus::prelude::*;
use nostrblue_ui::use_stale_guard;

use crate::components::copy_button::CopyButton;
use crate::components::QrCodeSvg;

#[component]
pub fn AnimatedXslmsQr(
    frames: ReadSignal<Vec<String>>,
    #[props(default)]
    full_payload: Option<String>,
    #[props(default)]
    label: Option<String>,
) -> Element {
    let mut frame_index = use_signal(|| 0usize);
    let mut paused = use_signal(|| false);
    let mut interval_ms = use_signal(|| 300u32);
    let guard = use_stale_guard();

    use_effect(move || {
        let len = frames.read().len();
        let is_paused = *paused.read();
        let my_gen = guard.bump();
        if len == 0 || *frame_index.peek() >= len {
            frame_index.set(0);
        }
        if len <= 1 || is_paused {
            return;
        }
        spawn(async move {
            loop {
                let delay = *interval_ms.peek();
                crate::platform::timer::sleep_ms(delay).await;
                if guard.is_stale(my_gen) || *paused.peek() {
                    break;
                }
                let cur_len = frames.peek().len();
                if cur_len <= 1 {
                    break;
                }
                frame_index.with_mut(|i| *i = (*i + 1) % cur_len);
            }
        });
    });

    use_drop(move || {
        let _ = guard.try_bump();
    });

    let all_frames = frames.read();
    let total = all_frames.len();
    if total == 0 {
        return rsx! {
            div { class: "p-4 rounded-xl border border-border bg-muted/30 text-center text-xs text-muted-foreground",
                "No QR frames to display."
            }
        };
    }

    let idx = (*frame_index.read()).min(total - 1);
    let active_frame = all_frames[idx].clone();
    drop(all_frames);

    let copy_value = full_payload.unwrap_or_else(|| active_frame.clone());
    let cur_speed = *interval_ms.read();

    rsx! {
        div { class: "space-y-3 text-center",
            if let Some(ref lbl) = label {
                p { class: "text-xs font-medium text-foreground", "{lbl}" }
            }

            div { class: "flex justify-center",
                div { class: "p-3 rounded-2xl bg-white border border-border shadow-xs",
                    QrCodeSvg {
                        value: active_frame,
                        label: Some(format!("Scruple multisig QR frame {}/{total}", idx + 1)),
                        class: Some("w-60 h-60".to_string()),
                    }
                }
            }

            if total > 1 {
                div { class: "space-y-2",
                    div { class: "flex flex-wrap items-center justify-center gap-2 text-[11px]",
                        span { class: "px-2.5 py-1 rounded-full bg-teal-500/12 text-teal-700 dark:text-teal-300 font-mono font-semibold tabular-nums",
                            "Frame {idx + 1} / {total}"
                        }
                        button {
                            r#type: "button",
                            class: "px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent font-medium text-foreground cursor-pointer",
                            onclick: move |_| {
                                let len = frames.peek().len();
                                if len > 0 {
                                    frame_index.with_mut(|i| *i = (*i + len - 1) % len);
                                }
                            },
                            "Prev"
                        }
                        button {
                            r#type: "button",
                            class: "px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent font-medium text-foreground cursor-pointer",
                            onclick: move |_| {
                                let next = !*paused.peek();
                                paused.set(next);
                            },
                            if *paused.read() { "Resume" } else { "Pause" }
                        }
                        button {
                            r#type: "button",
                            class: "px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent font-medium text-foreground cursor-pointer",
                            onclick: move |_| {
                                let len = frames.peek().len();
                                if len > 0 {
                                    frame_index.with_mut(|i| *i = (*i + 1) % len);
                                }
                            },
                            "Next"
                        }
                    }

                    div { class: "inline-flex items-center p-0.5 rounded-lg bg-muted/60 border border-border/70 gap-0.5 text-[10px]",
                        for (ms, name) in [(500u32, "Slow"), (300u32, "Normal"), (180u32, "Fast")] {
                            button {
                                key: "{name}",
                                r#type: "button",
                                class: if cur_speed == ms {
                                    "px-2 py-0.5 rounded-md bg-background text-foreground font-semibold shadow-xs cursor-pointer"
                                } else {
                                    "px-2 py-0.5 rounded-md text-muted-foreground hover:text-foreground font-medium cursor-pointer"
                                },
                                onclick: move |_| interval_ms.set(ms),
                                "{name} ({ms}ms)"
                            }
                        }
                    }
                }
            }

            div { class: "flex justify-center",
                CopyButton {
                    value: copy_value,
                    label: Some("Copy Full xslms1: Payload".to_string()),
                    icon: true,
                }
            }
        }
    }
}
