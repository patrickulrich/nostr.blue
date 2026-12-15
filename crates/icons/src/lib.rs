use dioxus::prelude::*;

/// Shared props for SVG icon components.
#[derive(Props, Clone, PartialEq)]
pub struct IconProps {
    #[props(default = "w-7 h-7".to_string())]
    pub class: String,
    #[props(default = false)]
    pub filled: bool,
}

mod code;
mod editor;
mod media;
mod misc;
mod nav;
mod social;
mod wallet;

pub use code::*;
pub use editor::*;
pub use media::*;
pub use misc::*;
pub use nav::*;
pub use social::*;
pub use wallet::*;
