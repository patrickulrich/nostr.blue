//! ConditionBadge component - displays product condition
use crate::components::{PillTone, StatusPill};
use dioxus::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub struct ConditionBadgeProps {
    pub condition: String,
}

/// Badge showing product condition (New, Used, etc.)
#[component]
pub fn ConditionBadge(props: ConditionBadgeProps) -> Element {
    let (tone, label): (PillTone, String) = match props.condition.to_lowercase().as_str() {
        "new" => (PillTone::Green, "New".to_string()),
        "like_new" | "like new" => (PillTone::Blue, "Like New".to_string()),
        "used" | "good" => (PillTone::Amber, match props.condition.to_lowercase().as_str() {
            "used" => "Used",
            _ => "Good",
        }
        .to_string()),
        "fair" => (PillTone::Orange, "Fair".to_string()),
        "refurbished" => (PillTone::Purple, "Refurbished".to_string()),
        _ => (PillTone::Neutral, props.condition.clone()),
    };
    rsx! {
        StatusPill { tone, label }
    }
}
