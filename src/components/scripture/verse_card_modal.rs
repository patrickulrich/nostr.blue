//! Visual Verse Share Card Generator Modal
//!
//! Styles any scripture passage (and optional reflection) into a crisp
//! high-resolution SVG / PNG verse card across 6 serene themes, with
//! 1-click download and quote copy.
use crate::components::icons::{DownloadIcon, ShareIcon};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::{
    Modal, PendingImageAttachment, ShareKind, ShareModal, ShareTarget,
};
use crate::platform::download;
use crate::stores::settings_store::get_canonical_external_origin;
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};

#[derive(Clone, Copy, PartialEq, Eq)]
struct VerseCardTheme {
    id: &'static str,
    label: &'static str,
    bg_start: &'static str,
    bg_end: &'static str,
    text_color: &'static str,
    accent_color: &'static str,
    muted_color: &'static str,
    preview_class: &'static str,
}

const VERSE_CARD_THEMES: &[VerseCardTheme] = &[
    VerseCardTheme {
        id: "parchment",
        label: "Warm Parchment",
        bg_start: "#FAF4E8",
        bg_end: "#EFE4CE",
        text_color: "#2C2218",
        accent_color: "#B47B2B",
        muted_color: "#6E5D4B",
        preview_class: "bg-gradient-to-br from-[#FAF4E8] to-[#EFE4CE] text-[#2C2218]",
    },
    VerseCardTheme {
        id: "midnight",
        label: "Midnight Study",
        bg_start: "#0F172A",
        bg_end: "#1E293B",
        text_color: "#F8FAFC",
        accent_color: "#EAB308",
        muted_color: "#94A3B8",
        preview_class: "bg-gradient-to-br from-[#0F172A] to-[#1E293B] text-[#F8FAFC]",
    },
    VerseCardTheme {
        id: "sanctuary",
        label: "Emerald Sanctuary",
        bg_start: "#064E3B",
        bg_end: "#022C22",
        text_color: "#ECFDF5",
        accent_color: "#FBBF24",
        muted_color: "#A7F3D0",
        preview_class: "bg-gradient-to-br from-[#064E3B] to-[#022C22] text-[#ECFDF5]",
    },
    VerseCardTheme {
        id: "dawn",
        label: "Golden Dawn",
        bg_start: "#FEF3C7",
        bg_end: "#FDE68A",
        text_color: "#451A03",
        accent_color: "#B45309",
        muted_color: "#78350F",
        preview_class: "bg-gradient-to-br from-[#FEF3C7] to-[#FDE68A] text-[#451A03]",
    },
    VerseCardTheme {
        id: "dusk",
        label: "Evening Violet",
        bg_start: "#312E81",
        bg_end: "#1E1B4B",
        text_color: "#EEF2FF",
        accent_color: "#C4B5FD",
        muted_color: "#A5B4FC",
        preview_class: "bg-gradient-to-br from-[#312E81] to-[#1E1B4B] text-[#EEF2FF]",
    },
    VerseCardTheme {
        id: "minimal",
        label: "Gallery White",
        bg_start: "#FFFFFF",
        bg_end: "#F4F4F5",
        text_color: "#18181B",
        accent_color: "#3F3F46",
        muted_color: "#71717A",
        preview_class: "bg-gradient-to-br from-white to-zinc-100 text-zinc-900",
    },
];

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn wrap_lines(text: &str, max_chars: usize, max_lines: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        let next_len = if current.is_empty() {
            word.chars().count()
        } else {
            current.chars().count() + 1 + word.chars().count()
        };
        if next_len > max_chars && !current.is_empty() {
            lines.push(std::mem::take(&mut current));
            if lines.len() >= max_lines {
                if let Some(last) = lines.last_mut()
                    && !last.ends_with('…')
                {
                    last.push('…');
                }
                return lines;
            }
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(word);
    }
    if !current.is_empty() && lines.len() < max_lines {
        lines.push(current);
    }
    lines
}

fn build_verse_card_svg(
    verse_text: &str,
    reference: &str,
    reflection: Option<&str>,
    theme: &VerseCardTheme,
) -> String {
    let lines = wrap_lines(verse_text, 44, 9);
    let font_size = if lines.len() <= 4 {
        42
    } else if lines.len() <= 6 {
        36
    } else {
        30
    };
    let line_height = font_size + 16;
    let total_text_h = (lines.len() as i32) * line_height;
    let start_y = (520 - total_text_h / 2).max(200);

    let mut tspans = String::new();
    for (idx, line) in lines.iter().enumerate() {
        let y = start_y + (idx as i32) * line_height;
        tspans.push_str(&format!(
            r#"<text x="100" y="{y}" font-family="Georgia, 'Times New Roman', serif" font-size="{font_size}" fill="{}">{}</text>"#,
            theme.text_color,
            xml_escape(line)
        ));
    }

    let ref_y = start_y + total_text_h + 44;
    let refl_svg = match reflection.map(str::trim).filter(|s| !s.is_empty()) {
        Some(r) => {
            let rlines = wrap_lines(r, 62, 3);
            let mut out = String::new();
            for (idx, line) in rlines.iter().enumerate() {
                let y = ref_y + 56 + (idx as i32) * 32;
                out.push_str(&format!(
                    r#"<text x="100" y="{y}" font-family="system-ui, -apple-system, sans-serif" font-style="italic" font-size="22" fill="{}">{}</text>"#,
                    theme.muted_color,
                    xml_escape(line)
                ));
            }
            out
        }
        None => String::new(),
    };

    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="1080" height="1080" viewBox="0 0 1080 1080">
  <defs>
    <linearGradient id="bg" x1="0%" y1="0%" x2="100%" y2="100%">
      <stop offset="0%" stop-color="{bg0}" />
      <stop offset="100%" stop-color="{bg1}" />
    </linearGradient>
  </defs>
  <rect width="1080" height="1080" fill="url(#bg)" rx="36" />
  <rect x="44" y="44" width="992" height="992" fill="none" stroke="{accent}" stroke-opacity="0.28" stroke-width="2" rx="24" />
  <rect x="100" y="{bar_y}" width="64" height="5" rx="2.5" fill="{accent}" />
  {tspans}
  <text x="100" y="{ref_y}" font-family="system-ui, -apple-system, sans-serif" font-weight="600" font-size="26" letter-spacing="0.06em" fill="{accent}">— {ref_esc}</text>
  {refl_svg}
  <text x="100" y="990" font-family="system-ui, -apple-system, sans-serif" font-size="20" fill="{muted}" opacity="0.75">nostr.blue/faith</text>
</svg>"##,
        bg0 = theme.bg_start,
        bg1 = theme.bg_end,
        accent = theme.accent_color,
        muted = theme.muted_color,
        bar_y = start_y - 60,
        tspans = tspans,
        ref_y = ref_y,
        ref_esc = xml_escape(reference),
        refl_svg = refl_svg,
    )
}

#[component]
pub fn VerseCardModal(
    verse_text: String,
    reference: String,
    #[props(default)] initial_reflection: Option<String>,
    #[props(default)] share_url: Option<String>,
    #[props(default = false)] is_quran: bool,
    on_close: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let mut selected_theme = use_signal(|| 0usize);
    let mut reflection = use_signal(move || initial_reflection.unwrap_or_default());
    let mut active_share_target = use_signal(|| Option::<ShareTarget>::None);
    let toast = consume_toast();

    let theme = &VERSE_CARD_THEMES[*selected_theme.read()];
    let refl_val = reflection.read().clone();
    let refl_opt = if refl_val.trim().is_empty() {
        None
    } else {
        Some(refl_val.as_str())
    };

    let verse_for_dl = verse_text.clone();
    let ref_for_dl = reference.clone();
    let verse_for_share = verse_text.clone();
    let ref_for_share = reference.clone();
    let share_url_owned = share_url.clone();

    rsx! {
        Modal {
            open,
            size: ModalSize::Lg,
            class: "max-h-[90vh] overflow-hidden flex flex-col".to_string(),
            on_close: Some(EventHandler::new(move |_| on_close.call(()))),
            div { class: "flex items-center justify-between px-5 py-4 border-b border-border shrink-0",
                DialogTitle { class: "text-lg font-bold", "Create Verse Card" }
                button {
                    r#type: "button",
                    class: "p-1 hover:bg-accent rounded-lg transition",
                    aria_label: "Close",
                    onclick: move |_| on_close.call(()),
                    crate::components::icons::XMarkAlt2Icon { class: "w-5 h-5".to_string() }
                }
            }
            div { class: "p-5 overflow-y-auto scrollbar-styled space-y-4",
                // Live visual card preview
                div {
                    class: "rounded-2xl p-8 sm:p-10 shadow-md border border-black/10 dark:border-white/10 space-y-5 {theme.preview_class}",
                    div {
                        class: "w-12 h-1 rounded-full",
                        style: "background-color: {theme.accent_color};",
                    }
                    p { class: "font-serif text-xl sm:text-2xl leading-relaxed",
                        "“{verse_text}”"
                    }
                    p {
                        class: "text-sm font-semibold tracking-wide uppercase",
                        style: "color: {theme.accent_color};",
                        "— {reference}"
                    }
                    if let Some(r) = refl_opt {
                        p {
                            class: "text-sm italic leading-relaxed pt-1",
                            style: "color: {theme.muted_color};",
                            "{r}"
                        }
                    }
                    p {
                        class: "text-xs opacity-70 pt-2",
                        style: "color: {theme.muted_color};",
                        "nostr.blue/faith"
                    }
                }

                // Theme picker
                div { class: "space-y-1.5",
                    p { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground", "Card Style" }
                    div { class: "grid grid-cols-3 sm:grid-cols-6 gap-2",
                        for (idx, t) in VERSE_CARD_THEMES.iter().enumerate() {
                            button {
                                key: "{t.id}",
                                r#type: "button",
                                class: if *selected_theme.read() == idx {
                                    "p-2 rounded-xl border-2 border-primary text-center text-[11px] font-semibold {t.preview_class} transition"
                                } else {
                                    "p-2 rounded-xl border border-border text-center text-[11px] font-medium {t.preview_class} opacity-85 hover:opacity-100 transition"
                                },
                                onclick: move |_| selected_theme.set(idx),
                                "{t.label}"
                            }
                        }
                    }
                }

                // Optional reflection caption
                div { class: "space-y-1",
                    label {
                        class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                        r#for: "verse-card-reflection",
                        "Add a Personal Reflection (Optional)"
                    }
                    input {
                        id: "verse-card-reflection",
                        class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm",
                        placeholder: "A short thought or prayer to appear beneath the verse...",
                        value: "{reflection}",
                        oninput: move |e| reflection.set(e.value()),
                    }
                }
            }
            div { class: "flex flex-wrap items-center justify-end gap-2 px-5 py-3.5 border-t border-border shrink-0",
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-lg border border-border hover:bg-accent text-sm font-medium transition",
                    onclick: move |_| {
                        let t = &VERSE_CARD_THEMES[*selected_theme.read()];
                        let r = reflection.read().trim().to_string();
                        let svg = build_verse_card_svg(
                            &verse_for_dl,
                            &ref_for_dl,
                            if r.is_empty() { None } else { Some(r.as_str()) },
                            t,
                        );
                        let safe_name: String = ref_for_dl
                            .chars()
                            .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
                            .collect();
                        let filename = format!("verse-card-{}.svg", safe_name.trim_matches('-'));
                        if let Err(err) = download::save_file(&filename, &svg, "image/svg+xml") {
                            toast.error(
                                "Download failed".to_string(),
                                ToastOptions::new().description(err),
                            );
                        } else {
                            toast.success("Verse card saved!".to_string(), ToastOptions::new());
                        }
                    },
                    DownloadIcon { class: "w-4 h-4".to_string() }
                    "Download Card (.svg)"
                }
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 text-sm font-semibold transition",
                    onclick: move |_| {
                        let t = &VERSE_CARD_THEMES[*selected_theme.read()];
                        let r = reflection.read().trim().to_string();
                        let svg = build_verse_card_svg(
                            &verse_for_share,
                            &ref_for_share,
                            if r.is_empty() { None } else { Some(r.as_str()) },
                            t,
                        );
                        let quote_body = if r.is_empty() {
                            format!("“{verse_for_share}”")
                        } else {
                            format!("“{verse_for_share}”\n\n{r}")
                        };
                        let url = share_url_owned
                            .clone()
                            .unwrap_or_else(|| format!("{}/faith", get_canonical_external_origin()));
                        let kind = if is_quran {
                            ShareKind::QuranAyah
                        } else {
                            ShareKind::BibleVerse
                        };
                        let target = ShareTarget::content(
                            ref_for_share.clone(),
                            url,
                            kind,
                            None,
                            Some(quote_body),
                        )
                        .with_pending_image(PendingImageAttachment {
                            bytes: svg.into_bytes(),
                            content_type: "image/svg+xml".to_string(),
                            alt: Some(format!("Verse card: {ref_for_share}")),
                            dim: Some((1080, 1080)),
                        });
                        active_share_target.set(Some(target));
                    },
                    ShareIcon { class: "w-4 h-4".to_string() }
                    "Share on Nostr"
                }
            }
        }

        if let Some(target) = active_share_target.read().clone() {
            ShareModal {
                target,
                on_close: move |_| active_share_target.set(None),
            }
        }
    }
}
