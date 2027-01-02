//! Granular fault-isolation boundaries (`PanelErrorBoundary` and
//! `CardErrorBoundary`).
//!
//! Note on Dioxus 0.7 semantics: on `wasm32` and in release builds
//! (`panic = "abort"`), Rust panics cannot unwind into an `ErrorBoundary`.
//! These boundaries isolate recoverable `Element::Err` / `?` / event-handler
//! `Result::Err` errors on all platforms (and unwindable panics in native dev
//! builds), complementing the panic-hardened render paths across the app.

use dioxus::prelude::*;

/// Isolates a sidebar, floating panel, modal, or viewer body so a render error
/// never unmounts sibling navigation chrome or `ViewerHeader`.
#[component]
pub fn PanelErrorBoundary(label: &'static str, children: Element) -> Element {
    rsx! {
        ErrorBoundary {
            handle_error: move |ctx: ErrorContext| {
                let detail = ctx.error().map(|e| e.to_string());
                rsx! {
                    div {
                        class: "rounded-lg border border-border bg-card/80 p-4 text-center text-sm",
                        role: "alert",
                        p { class: "font-medium text-foreground",
                            "Could not display {label}"
                        }
                        if cfg!(debug_assertions) {
                            if let Some(err) = detail {
                                p { class: "mt-1 text-xs text-muted-foreground break-words",
                                    "{err}"
                                }
                            }
                        }
                        button {
                            class: "mt-3 px-3 py-1.5 text-xs font-medium bg-primary text-primary-foreground rounded-md hover:bg-primary/90 transition",
                            onclick: move |_| ctx.clear_errors(),
                            "Retry"
                        }
                    }
                }
            },
            {children}
        }
    }
}

/// Lightweight per-card / per-embed boundary so one malformed item never
/// blanks out a feed, thread, or notification list.
#[component]
pub fn CardErrorBoundary(children: Element) -> Element {
    rsx! {
        ErrorBoundary {
            handle_error: move |ctx: ErrorContext| rsx! {
                div {
                    class: "p-3 my-1 rounded-lg border border-border bg-muted/40 flex items-center justify-between gap-2 text-xs text-muted-foreground",
                    role: "alert",
                    span { "Could not display this item." }
                    button {
                        class: "px-2 py-1 rounded border border-border bg-background text-foreground hover:bg-accent transition shrink-0",
                        onclick: move |_| ctx.clear_errors(),
                        "Retry"
                    }
                }
            },
            {children}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dioxus::core::{AttributeValue, ElementId, Template};

    #[component]
    fn AlwaysErrChild() -> Element {
        let res: Result<(), std::io::Error> = Err(std::io::Error::other("boom"));
        res?;
        rsx! { span { "unreachable" } }
    }

    #[component]
    fn IsolatedFeedFixture() -> Element {
        rsx! {
            div {
                CardErrorBoundary { AlwaysErrChild {} }
                div { id: "healthy-sibling", "Still visible" }
            }
        }
    }

    #[component]
    fn IsolatedPanelFixture() -> Element {
        rsx! {
            div {
                header { "Viewer Header" }
                PanelErrorBoundary { label: "note viewer",
                    AlwaysErrChild {}
                }
            }
        }
    }

    /// Collect static template text + dynamic text mutations emitted across
    /// initial mount (`rebuild`) and the immediate ErrorBoundary pass
    /// (`render_immediate`), without requiring `dioxus-ssr`.
    #[derive(Default)]
    struct TextCollector(String);

    impl dioxus::core::WriteMutations for TextCollector {
        fn append_children(&mut self, _: ElementId, _: usize) {}
        fn assign_node_id(&mut self, _: &'static [u8], _: ElementId) {}
        fn create_placeholder(&mut self, _: ElementId) {}
        fn create_text_node(&mut self, value: &str, _: ElementId) {
            self.0.push_str(value);
            self.0.push('\n');
        }
        fn load_template(&mut self, template: Template, _: usize, _: ElementId) {
            self.0.push_str(&format!("{:?}\n", template.roots));
        }
        fn replace_node_with(&mut self, _: ElementId, _: usize) {}
        fn replace_placeholder_with_nodes(&mut self, _: &'static [u8], _: usize) {}
        fn insert_nodes_after(&mut self, _: ElementId, _: usize) {}
        fn insert_nodes_before(&mut self, _: ElementId, _: usize) {}
        fn set_attribute(&mut self, _: &'static str, _: Option<&'static str>, _: &AttributeValue, _: ElementId) {}
        fn set_node_text(&mut self, value: &str, _: ElementId) {
            self.0.push_str(value);
            self.0.push('\n');
        }
        fn create_event_listener(&mut self, _: &'static str, _: ElementId) {}
        fn remove_event_listener(&mut self, _: &'static str, _: ElementId) {}
        fn remove_node(&mut self, _: ElementId) {}
        fn push_root(&mut self, _: ElementId) {}
    }

    fn collect_rendered_text(dom: &mut VirtualDom) -> String {
        let mut collector = TextCollector::default();
        dom.rebuild(&mut collector);
        dom.render_immediate(&mut collector);
        collector.0
    }

    #[test]
    fn card_error_boundary_isolates_failing_child_from_sibling() {
        let mut dom = VirtualDom::new(IsolatedFeedFixture);
        let rendered = collect_rendered_text(&mut dom);
        assert!(
            rendered.contains("Could not display this item."),
            "fallback missing: {rendered}"
        );
        assert!(
            rendered.contains("Still visible"),
            "sibling card should remain mounted: {rendered}"
        );
        assert!(!rendered.contains("unreachable"));
    }

    #[test]
    fn panel_error_boundary_preserves_header_chrome() {
        let mut dom = VirtualDom::new(IsolatedPanelFixture);
        let rendered = collect_rendered_text(&mut dom);
        assert!(rendered.contains("Viewer Header"), "header lost: {rendered}");
        assert!(
            rendered.contains("note viewer"),
            "panel fallback label missing: {rendered}"
        );
        assert!(
            rendered.contains("Could not display "),
            "panel fallback text missing: {rendered}"
        );
    }
}
