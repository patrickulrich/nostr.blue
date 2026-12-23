//! The card an issue and a pull request share in a list.

use super::status_badge::{BadgeSize, CodeStatusBadge, StatusDisplayContext};
use crate::components::NoteFollowReportBanner;
use crate::routes::Route;
use crate::utils::nips::nip34::IssueStatus;
use dioxus::prelude::*;

/// An issue or a pull request in a list: its status, its title, a line
/// under it, and what the list adds below.
#[derive(Props, Clone, PartialEq)]
pub struct CodeEntryCardProps {
    /// The address the card leads to.
    pub address: String,
    #[props(default)]
    pub event_id: Option<String>,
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
        div { class: "rounded-2xl bg-card border border-border/60 shadow-xs hover:border-primary/40 transition overflow-hidden",
            if let Some(ref eid) = props.event_id {
                NoteFollowReportBanner { event_id: eid.clone() }
            }
            Link {
                to: Route::AddressViewer {
                    address: props.address.clone(),
                },
                class: "block p-4 hover:bg-accent/30 transition",
                div { class: "flex items-start gap-3",
                    CodeStatusBadge {
                        status: props.status,
                        size: BadgeSize::Small,
                        context: props.context,
                    }
                    div { class: "flex-1 min-w-0",
                        h3 { class: "font-semibold text-sm sm:text-base text-foreground line-clamp-2", "{props.title}" }
                        div { class: "mt-1.5 flex items-center flex-wrap gap-x-2 gap-y-1 text-xs text-muted-foreground",
                            {props.meta}
                        }
                    }
                }
                {props.footer}
            }
        }
    }
}
