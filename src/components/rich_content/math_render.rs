//! Native Dioxus RSX MathML renderer for LaTeX expressions inside [`RichContent`].
//!
//! Renders [`MathMlNode`] ASTs directly onto native `dioxus-html 0.7.10` MathML
//! Core elements with **ZERO `dangerous_inner_html`**.

use dioxus::prelude::*;
use nostrblue_protocol::parsing::latex::{parse_latex_to_mathml, MathMlNode, MathMlTag};

/// Render an inline (`$...$`) or display (`$$...$$`) LaTeX expression using
/// native Dioxus RSX MathML elements.
#[component]
pub fn MathRenderer(tex: String, #[props(default = false)] display: bool) -> Element {
    let ast = use_memo(use_reactive!(|tex, display| parse_latex_to_mathml(&tex, display)));
    let node = ast.read();

    if display {
        rsx! {
            div {
                class: "my-2 py-2.5 px-3.5 rounded-xl bg-muted/30 border border-border/50 overflow-x-auto text-center text-base leading-normal",
                role: "math",
                aria_label: "{tex}",
                onclick: move |e: MouseEvent| e.stop_propagation(),
                {render_mathml_node(&node)}
            }
        }
    } else {
        rsx! {
            span {
                class: "inline-block align-baseline mx-0.5 max-w-full overflow-x-auto",
                role: "math",
                aria_label: "{tex}",
                {render_mathml_node(&node)}
            }
        }
    }
}

/// Recursively map a validated [`MathMlNode`] onto native `dioxus-html 0.7.10`
/// MathML RSX elements (all 26 verified valid-namespace elements; zero raw HTML).
fn render_mathml_node(node: &MathMlNode) -> Element {
    match node {
        MathMlNode::Text(text) => rsx! { "{text}" },
        MathMlNode::Element {
            tag,
            attrs,
            children,
        } => {
            let rsx_attrs: Vec<Attribute> = attrs
                .iter()
                .map(|(attr, val)| Attribute::new(attr.as_str(), val.clone(), None, false))
                .collect();
            let rendered_children: Vec<Element> = children.iter().map(render_mathml_node).collect();
            let child_iter = rendered_children.into_iter();

            match tag {
                MathMlTag::Math => rsx! { math { ..rsx_attrs, {child_iter} } },
                MathMlTag::Mrow => rsx! { mrow { ..rsx_attrs, {child_iter} } },
                MathMlTag::Mi => rsx! { mi { ..rsx_attrs, {child_iter} } },
                MathMlTag::Mn => rsx! { mn { ..rsx_attrs, {child_iter} } },
                MathMlTag::Mo => rsx! { mo { ..rsx_attrs, {child_iter} } },
                MathMlTag::Mtext => rsx! { mtext { ..rsx_attrs, {child_iter} } },
                MathMlTag::Mspace => rsx! { mspace { ..rsx_attrs } },
                MathMlTag::Mfrac => rsx! { mfrac { ..rsx_attrs, {child_iter} } },
                MathMlTag::Msqrt => rsx! { msqrt { ..rsx_attrs, {child_iter} } },
                MathMlTag::Mroot => rsx! { mroot { ..rsx_attrs, {child_iter} } },
                MathMlTag::Msup => rsx! { msup { ..rsx_attrs, {child_iter} } },
                MathMlTag::Msub => rsx! { msub { ..rsx_attrs, {child_iter} } },
                MathMlTag::Msubsup => rsx! { msubsup { ..rsx_attrs, {child_iter} } },
                MathMlTag::Munder => rsx! { munder { ..rsx_attrs, {child_iter} } },
                MathMlTag::Mover => rsx! { mover { ..rsx_attrs, {child_iter} } },
                MathMlTag::Munderover => rsx! { munderover { ..rsx_attrs, {child_iter} } },
                MathMlTag::Mtable => rsx! { mtable { ..rsx_attrs, {child_iter} } },
                MathMlTag::Mtr => rsx! { mtr { ..rsx_attrs, {child_iter} } },
                MathMlTag::Mtd => rsx! { mtd { ..rsx_attrs, {child_iter} } },
                MathMlTag::Mstyle => rsx! { mstyle { ..rsx_attrs, {child_iter} } },
                MathMlTag::Merror => rsx! { merror { ..rsx_attrs, {child_iter} } },
                MathMlTag::Mpadded => rsx! { mpadded { ..rsx_attrs, {child_iter} } },
                MathMlTag::Mphantom => rsx! { mphantom { ..rsx_attrs, {child_iter} } },
                MathMlTag::Ms => rsx! { ms { ..rsx_attrs, {child_iter} } },
                MathMlTag::Semantics => rsx! { semantics { ..rsx_attrs, {child_iter} } },
                MathMlTag::Annotation => rsx! { annotation { ..rsx_attrs, {child_iter} } },
            }
        }
    }
}
