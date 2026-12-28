//! Onboarding `/welcome` route wrapped in its own lightweight `wasm-split`
//! chunk (`module = "welcome"`) so signed-out first-time visitors only fetch
//! the small welcome flow rather than the full `extras` chunk, while returning
//! signed-in visitors pay zero bytes for onboarding.

use dioxus::prelude::*;

use crate::components::lazy_vertical::LazyVerticalBoundary;

#[derive(Clone, PartialEq)]
pub enum WelcomeChunkArgs {
    Welcome,
}

fn render_welcome_chunk(args: WelcomeChunkArgs) -> Element {
    match args {
        WelcomeChunkArgs::Welcome => rsx! { crate::routes::welcome::Welcome {} },
    }
}

crate::define_vertical_loader!(
    pub static WELCOME_LOADER: WelcomeChunkArgs,
    module = "welcome",
    entry = render_welcome_chunk
);

#[component]
pub fn Welcome() -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: WELCOME_LOADER,
            args: WelcomeChunkArgs::Welcome,
            label: "Welcome".to_string(),
        }
    }
}
