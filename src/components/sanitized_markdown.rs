//! Shared sanitized Markdown prose renderer (`pulldown-cmark` + `ammonia`).
//!
//! Confines `dangerous_inner_html` to this reviewed module (registered in
//! `INNER_HTML_SANCTIONED` in `tests/source_hygiene.rs`) and applies strict
//! wrapping (`min-w-0 max-w-full overflow-hidden [overflow-wrap:anywhere]`) so
//! long unbroken URLs and `naddr1...` tokens never overflow their container.

use crate::utils::markdown::render_markdown;
use dioxus::prelude::*;

pub const DEFAULT_SANITIZED_MARKDOWN_CLASS: &str = "text-sm text-foreground/90 min-w-0 max-w-full overflow-hidden [overflow-wrap:anywhere] [&_a]:text-primary [&_a]:underline [&_a]:underline-offset-2 [&_a]:[overflow-wrap:anywhere] [&_p]:leading-relaxed [&_p+p]:mt-2.5 [&_ul]:list-disc [&_ul]:pl-5 [&_ul]:space-y-1 [&_ol]:list-decimal [&_ol]:pl-5 [&_ol]:space-y-1 [&_blockquote]:border-l-2 [&_blockquote]:border-border [&_blockquote]:pl-3 [&_blockquote]:text-muted-foreground [&_code]:bg-muted [&_code]:px-1 [&_code]:py-0.5 [&_code]:rounded [&_code]:text-xs [&_pre]:overflow-x-auto [&_pre]:max-w-full [&_pre]:bg-muted [&_pre]:p-3 [&_pre]:rounded-lg";

#[component]
pub fn SanitizedMarkdown(
    content: String,
    #[props(default = DEFAULT_SANITIZED_MARKDOWN_CLASS.to_string())] class: String,
) -> Element {
    let html = use_memo(use_reactive(&content, |md| render_markdown(&md)));
    rsx! {
        div {
            class: "{class}",
            dangerous_inner_html: "{html}",
        }
    }
}
