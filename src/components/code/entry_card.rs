//! The card an issue and a pull request share in a list.

use super::status_badge::{BadgeSize, CodeStatusBadge, StatusDisplayContext};
use crate::routes::Route;
use crate::utils::nips::nip34::IssueStatus;
use dioxus::prelude::*;

/// An issue or a pull request in a list: its status, its title, a line
/// under it, and what the list adds below.
#[derive(Props, Clone, PartialEq)]
pub struct CodeEntryCardProps {
    /// The address the card leads to.
    pub address: String,
    pub status: IssueStatus,
    pub context: StatusDisplayContext,
    pub title: String,
    /// The line under the title.
    pub meta: Element,
    #[props(default)]
    pub footer: Option<Element>,
}

#[component]
pub fn CodeEntryCard(props: CodeEntryCardProps) -> Element {
    rsx! {
        Link {
            to: Route::AddressViewer {
                address: props.address.clone(),
            },
            class: "block p-4 border border-border rounded-lg hover:bg-accent/50 transition",
            div { class: "flex items-start gap-3",
                CodeStatusBadge {
                    status: props.status,
                    size: BadgeSize::Small,
                    context: props.context,
                }
                div { class: "flex-1 min-w-0",
                    h3 { class: "font-medium text-foreground line-clamp-2", "{props.title}" }
                    div { class: "mt-1 flex items-center gap-2 text-sm text-muted-foreground",
                        {props.meta}
                    }
                }
            }
            {props.footer}
        }
    }
}
