//! Reusable 1-Tap Quick-Zap button for `NoteCard`, `PhotoCard`, and `ThreadedComment`.
//!
//! - When `quick_zap_enabled` is `false`: single click opens `ZapModal` (`on_open_modal(())`).
//! - When `quick_zap_enabled` is `true`:
//!   - Single click fires 1-tap Quick-Zap at the first configured preset amount
//!     with an inline spinning progress ring and optimistic zap total + toast feedback.
//!   - Right-click (desktop), pointer long-press (`PointerEvent` timer), or clicking
//!     the inline chevron reveals a floating preset chip bar to pick another preset
//!     amount or open the full `ZapModal`.
//!   - When no automated wallet rail is ready (`QuickZapOutcome::OpenModal`),
//!     automatically falls back to `on_open_modal(())`.

use std::time::Duration;

use dioxus::html::input_data::MouseButton;
use dioxus::prelude::*;
use nostr::event::Tag;
use nostrblue_protocol::zap_splits::ZapSplit;
use nostrblue_ui::toast::{consume_toast, ToastOptions, Toasts};

use crate::components::icons::{ChevronDownIcon, ZapIcon};
use crate::components::PopoverBackdrop;
use crate::hooks::use_stale_guard;
use crate::services::payments::quick_zap::{self, QuickZapOutcome, QuickZapRequest};
use crate::utils::format_sats_compact;
use crate::utils::nips::dip03::ZapVisibility;

/// Pointer hold duration before opening the Quick-Zap preset bar.
const LONG_PRESS_MS: u32 = 450;

#[derive(Clone)]
struct QuickZapTarget {
    recipient_pubkey: String,
    recipient_name: String,
    lud16: Option<String>,
    lud06: Option<String>,
    event_id: Option<String>,
    target_coordinate: Option<String>,
    target_kind: Option<u16>,
    relay_hints: Option<Vec<String>>,
    extra_tags: Vec<Tag>,
    zap_splits: Vec<ZapSplit>,
}

#[allow(clippy::too_many_arguments)]
fn launch_quick_zap(
    target: QuickZapTarget,
    amount_override: Option<u64>,
    zap_guard: crate::hooks::StaleGuard,
    mut is_zapping: Signal<bool>,
    mut optimistic_added_sats: Signal<u64>,
    mut optimistic_zapped: Signal<bool>,
    on_open_modal: EventHandler<()>,
    on_quick_zap_success: Option<EventHandler<u64>>,
    toast: Toasts,
) {
    if *is_zapping.peek() {
        return;
    }
    if crate::stores::privacy_lock::is_scope_locked_sync(
        crate::stores::privacy_lock::LockScope::Wallet,
    ) {
        on_open_modal.call(());
        return;
    }
    let token = zap_guard.bump();
    let session_gen = crate::stores::auth_store::session_generation();
    let recipient_label = target.recipient_name.clone();
    is_zapping.set(true);

    spawn(async move {
        let outcome = quick_zap::execute_quick_zap(QuickZapRequest {
            recipient_pubkey: target.recipient_pubkey,
            recipient_name: target.recipient_name,
            lud16: target.lud16,
            lud06: target.lud06,
            event_id: target.event_id,
            target_coordinate: target.target_coordinate,
            target_kind: target.target_kind,
            relay_hints: target.relay_hints,
            extra_tags: target.extra_tags,
            zap_splits: target.zap_splits,
            amount_sats: amount_override,
            visibility: None,
            comment: None,
        })
        .await;

        if zap_guard.is_stale(token) || !crate::stores::auth_store::session_current(session_gen) {
            return;
        }
        is_zapping.set(false);

        match outcome {
            QuickZapOutcome::Paid {
                amount_sats,
                via,
                visibility,
            } => {
                if let Some(cb) = on_quick_zap_success {
                    cb.call(amount_sats);
                } else {
                    let prev = *optimistic_added_sats.peek();
                    optimistic_added_sats.set(prev.saturating_add(amount_sats));
                }
                optimistic_zapped.set(true);

                let mode_suffix = match visibility {
                    ZapVisibility::Public => "",
                    ZapVisibility::Anonymous => " (Anonymous)",
                    ZapVisibility::Private => " (Private)",
                    ZapVisibility::NonZap => " (Non-Zap)",
                };
                let title = if visibility == ZapVisibility::NonZap {
                    format!("Paid {amount_sats} sats!")
                } else {
                    format!("Zapped {amount_sats} sats!")
                };
                toast.success(
                    title,
                    ToastOptions::new()
                        .description(format!("Sent to {recipient_label} via {via}{mode_suffix}"))
                        .duration(Duration::from_secs(2))
                        .permanent(false),
                );
            }
            QuickZapOutcome::OpenModal {
                reason,
                suggested_amount,
            } => {
                log::debug!(
                    "Quick-Zap opening ZapModal ({suggested_amount} sats): {reason}"
                );
                on_open_modal.call(());
            }
            QuickZapOutcome::Ambiguous { rail_label, reason } => {
                toast.warning(
                    format!("Zap status uncertain ({rail_label})"),
                    ToastOptions::new()
                        .description(format!(
                            "{reason}. Check your wallet activity before retrying."
                        ))
                        .duration(Duration::from_secs(6))
                        .permanent(false),
                );
            }
            QuickZapOutcome::Failed(err) => {
                toast.error(
                    "Quick-Zap failed".to_string(),
                    ToastOptions::new()
                        .description(err)
                        .duration(Duration::from_secs(4))
                        .permanent(false),
                );
            }
        }
    });
}

#[derive(Props, Clone, PartialEq)]
pub struct QuickZapButtonProps {
    /// Target recipient hex pubkey (or npub).
    pub recipient_pubkey: String,
    /// Display name used in toast feedback and tooltips.
    pub recipient_name: String,
    /// Optional kind-0 `lud16` Lightning Address.
    #[props(default)]
    pub lud16: Option<String>,
    /// Optional kind-0 `lud06` bech32 LNURL.
    #[props(default)]
    pub lud06: Option<String>,
    /// Optional target event ID (hex) for note/photo/comment zaps.
    #[props(default)]
    pub event_id: Option<String>,
    /// Optional NIP-33 coordinate (`kind:pubkey:d-tag`) for addressable targets.
    #[props(default)]
    pub target_coordinate: Option<String>,
    /// Optional target Nostr event kind (forwarded in `k` tag).
    #[props(default)]
    pub target_kind: Option<u16>,
    /// Optional relay hints for NIP-57 zap requests.
    #[props(default)]
    pub relay_hints: Option<Vec<String>>,
    /// Extra tags attached to kind-9734 zap requests.
    #[props(default)]
    pub extra_tags: Vec<Tag>,
    /// Optional NIP-57 zap splits from the target event.
    #[props(default)]
    pub zap_splits: Vec<ZapSplit>,
    /// Current verified zap total in satoshis to display beside the icon.
    #[props(default = 0)]
    pub zap_amount_sats: u64,
    /// Whether the current user has already zapped this target.
    #[props(default = false)]
    pub is_zapped: bool,
    /// Optional custom Tailwind classes for the main button.
    #[props(default)]
    pub button_class: String,
    /// Tailwind classes for the `ZapIcon` (defaults to `"h-4 w-4"`).
    #[props(default = "h-4 w-4".to_string())]
    pub icon_class: String,
    /// Tailwind classes for the displayed satoshi count (defaults to `"text-xs"`).
    #[props(default = "text-xs".to_string())]
    pub count_class: String,
    /// Accessible button label (defaults to `"Zap"`).
    #[props(default = "Zap".to_string())]
    pub aria_label: String,
    /// Opens the full `ZapModal` (used when quick-zap is disabled, no automated
    /// rail is ready, splits need review, or the user picks "Custom…").
    pub on_open_modal: EventHandler<()>,
    /// Optional callback invoked with the paid `amount_sats` on 1-tap Quick-Zap success.
    #[props(default)]
    pub on_quick_zap_success: Option<EventHandler<u64>>,
    /// Optional hover hook (e.g. prefetching recipient payment metadata).
    #[props(default)]
    pub on_mouse_enter: Option<EventHandler<()>>,
}

#[component]
pub fn QuickZapButton(props: QuickZapButtonProps) -> Element {
    let quick_zap_on = quick_zap::is_quick_zap_enabled_tracked();
    let presets = quick_zap::current_zap_presets_tracked();
    let default_preset = presets.first().copied().unwrap_or(quick_zap::DEFAULT_ZAP_PRESETS[0]);

    let mut is_zapping = use_signal(|| false);
    let mut show_preset_bar = use_signal(|| false);
    let mut optimistic_added_sats = use_signal(|| 0u64);
    let mut optimistic_zapped = use_signal(|| false);
    let mut long_press_fired = use_signal(|| false);

    let press_guard = use_stale_guard();
    let zap_guard = use_stale_guard();
    let toast = consume_toast();

    // Reset transient optimistic state if this button is recycled for a different target.
    {
        let pk_key = props.recipient_pubkey.clone();
        let eid_key = props.event_id.clone();
        use_effect(use_reactive!(|pk_key, eid_key| {
            let _ = (&pk_key, &eid_key);
            zap_guard.bump();
            press_guard.bump();
            is_zapping.set(false);
            show_preset_bar.set(false);
            optimistic_added_sats.set(0);
            optimistic_zapped.set(false);
            long_press_fired.set(false);
        }));
    }

    let effective_zapped = props.is_zapped || *optimistic_zapped.read();
    let displayed_sats = props
        .zap_amount_sats
        .saturating_add(*optimistic_added_sats.read());

    let main_btn_class = if props.button_class.is_empty() {
        if effective_zapped {
            "flex items-center gap-1 text-amber-500 hover:text-amber-600 hover:bg-amber-500/10 transition px-2 py-1.5 rounded cursor-pointer".to_string()
        } else {
            "flex items-center gap-1 text-muted-foreground hover:text-amber-500 hover:bg-amber-500/10 transition px-2 py-1.5 rounded cursor-pointer".to_string()
        }
    } else {
        props.button_class.clone()
    };

    let target = QuickZapTarget {
        recipient_pubkey: props.recipient_pubkey.clone(),
        recipient_name: props.recipient_name.clone(),
        lud16: props.lud16.clone(),
        lud06: props.lud06.clone(),
        event_id: props.event_id.clone(),
        target_coordinate: props.target_coordinate.clone(),
        target_kind: props.target_kind,
        relay_hints: props.relay_hints.clone(),
        extra_tags: props.extra_tags.clone(),
        zap_splits: props.zap_splits.clone(),
    };

    let target_for_click = target.clone();
    let on_open_modal = props.on_open_modal;
    let on_quick_zap_success = props.on_quick_zap_success;
    let on_mouse_enter = props.on_mouse_enter;

    let tooltip = if quick_zap_on {
        format!("Quick-Zap {default_preset} sats · right-click or hold for presets")
    } else {
        "Zap".to_string()
    };

    rsx! {
        div {
            class: "relative inline-flex items-center",
            onclick: move |e: MouseEvent| e.stop_propagation(),

            button {
                r#type: "button",
                class: "{main_btn_class}",
                aria_label: "{props.aria_label}",
                title: "{tooltip}",
                disabled: *is_zapping.read(),
                onmouseenter: move |_| {
                    if let Some(cb) = on_mouse_enter {
                        cb.call(());
                    }
                },
                onpointerdown: move |evt: PointerEvent| {
                    if !quick_zap_on || *is_zapping.peek() {
                        return;
                    }
                    if let Some(btn) = evt.data().trigger_button()
                        && btn != MouseButton::Primary
                    {
                        return;
                    }
                    long_press_fired.set(false);
                    let token = press_guard.bump();
                    spawn(async move {
                        crate::platform::timer::sleep_ms(LONG_PRESS_MS).await;
                        if !press_guard.is_stale(token) {
                            long_press_fired.set(true);
                            show_preset_bar.set(true);
                        }
                    });
                },
                onpointerup: move |_| {
                    press_guard.bump();
                },
                onpointerleave: move |_| {
                    press_guard.bump();
                },
                onpointercancel: move |_| {
                    press_guard.bump();
                },
                oncontextmenu: move |e: MouseEvent| {
                    if !quick_zap_on || cfg!(feature = "mobile_platform") {
                        return;
                    }
                    e.prevent_default();
                    e.stop_propagation();
                    press_guard.bump();
                    let cur = *show_preset_bar.peek();
                    show_preset_bar.set(!cur);
                },
                onclick: move |e: MouseEvent| {
                    e.stop_propagation();
                    press_guard.bump();
                    if *long_press_fired.peek() {
                        long_press_fired.set(false);
                        return;
                    }
                    if !quick_zap_on {
                        on_open_modal.call(());
                        return;
                    }
                    launch_quick_zap(
                        target_for_click.clone(),
                        Some(default_preset),
                        zap_guard,
                        is_zapping,
                        optimistic_added_sats,
                        optimistic_zapped,
                        on_open_modal,
                        on_quick_zap_success,
                        toast,
                    );
                },
                if *is_zapping.read() {
                    span {
                        class: "relative inline-flex items-center justify-center",
                        aria_label: "Sending quick-zap",
                        span {
                            class: "absolute -inset-1 rounded-full border-2 border-amber-500/25 border-t-amber-500 animate-spin",
                        }
                        ZapIcon {
                            class: format!("{} text-amber-500", props.icon_class),
                            filled: true,
                        }
                    }
                } else {
                    ZapIcon {
                        class: props.icon_class.clone(),
                        filled: effective_zapped,
                    }
                }
                if displayed_sats > 0 {
                    span { class: "{props.count_class}",
                        "{format_sats_compact(displayed_sats)}"
                    }
                }
            }

            if quick_zap_on {
                button {
                    r#type: "button",
                    class: "inline-flex items-center justify-center px-0.5 py-1.5 rounded text-muted-foreground hover:text-amber-500 hover:bg-amber-500/10 transition cursor-pointer disabled:opacity-40",
                    aria_label: "Choose zap preset or open Zap dialog",
                    title: "Presets & full Zap dialog",
                    disabled: *is_zapping.read(),
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        let cur = *show_preset_bar.peek();
                        show_preset_bar.set(!cur);
                    },
                    ChevronDownIcon { class: "w-3 h-3".to_string() }
                }
            }

            if *show_preset_bar.read() {
                PopoverBackdrop {
                    on_close: move |_| show_preset_bar.set(false),
                }
                div {
                    class: "absolute bottom-full left-0 mb-1.5 z-50 flex items-center gap-1 rounded-xl border border-border bg-popover text-popover-foreground shadow-lg p-1.5 whitespace-nowrap",
                    role: "menu",
                    aria_label: "Quick-Zap presets",
                    onclick: move |e: MouseEvent| e.stop_propagation(),

                    for (idx, preset_sats) in presets.iter().copied().enumerate() {
                        {
                            let preset_target = target.clone();
                            let label = format_sats_compact(preset_sats);
                            let chip_class = if idx == 0 {
                                "px-2 py-1 rounded-lg text-xs font-semibold bg-amber-500/15 text-amber-700 dark:text-amber-300 hover:bg-amber-500 hover:text-white transition cursor-pointer tabular-nums"
                            } else {
                                "px-2 py-1 rounded-lg text-xs font-medium bg-secondary text-secondary-foreground hover:bg-amber-500 hover:text-white transition cursor-pointer tabular-nums"
                            };
                            rsx! {
                                button {
                                    key: "qz-preset-{preset_sats}",
                                    r#type: "button",
                                    role: "menuitem",
                                    class: "{chip_class}",
                                    onclick: move |e: MouseEvent| {
                                        e.stop_propagation();
                                        show_preset_bar.set(false);
                                        launch_quick_zap(
                                            preset_target.clone(),
                                            Some(preset_sats),
                                            zap_guard,
                                            is_zapping,
                                            optimistic_added_sats,
                                            optimistic_zapped,
                                            on_open_modal,
                                            on_quick_zap_success,
                                            toast,
                                        );
                                    },
                                    "⚡ {label}"
                                }
                            }
                        }
                    }

                    span { class: "w-px h-4 bg-border mx-0.5 shrink-0" }

                    button {
                        r#type: "button",
                        role: "menuitem",
                        class: "px-2 py-1 rounded-lg text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            show_preset_bar.set(false);
                            on_open_modal.call(());
                        },
                        "Custom…"
                    }
                }
            }
        }
    }
}
