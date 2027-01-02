//! Pure-Rust helpers for Recipe Printing/Export, PlatedBy, Bites, Keepers, and Dinner Party / Potluck (NBIP-02).

use super::recipe::{ParsedRecipe, RecipeMetadata};
use nostr::event::Event;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// `d` tag for the encrypted/personal Recipe Keepers list (`kind 30078`).
pub const KITCHEN_KEEPERS_D_TAG: &str = "nostr.blue/kitchen-keepers";

/// Hashtags recognized for short-form cooking video **Bites** (`kind 22` / `34236`).
pub const RECIPE_BITE_HASHTAGS: &[&str] = &[
    "nostrcooking",
    "zapcooking",
    "foodstr",
    "cooking",
    "recipe",
    "recipebite",
];

/// Check whether a short video event (`kind 22` or `34236`) belongs in the Recipe Bites shelf.
pub fn is_recipe_bite_event(event: &Event) -> bool {
    let k = event.kind.as_u16();
    if k != 22 && k != 34236 {
        return false;
    }
    event.tags.hashtags().any(|tag| {
        let lower = tag.to_ascii_lowercase();
        RECIPE_BITE_HASHTAGS
            .iter()
            .any(|h| lower == *h || lower.starts_with("nostrcooking-") || lower.starts_with("zapcooking-"))
    })
}

/// Extract NBIP-02 Dinner Party linked recipe coordinates (`["a", "30023:...", relay?, "recipe"]`).
pub fn extract_dinner_party_recipes(event: &Event) -> Vec<String> {
    event
        .tags
        .iter()
        .filter_map(|tag| {
            let s = tag.as_slice();
            if s.first().map(String::as_str) == Some("a")
                && s.get(3).map(String::as_str) == Some("recipe")
            {
                s.get(1).cloned()
            } else {
                None
            }
        })
        .collect()
}

/// Extract NBIP-02 Dinner Party potluck slots (`["potluck", "<slot-id>", "<label>"]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PotluckSlot {
    pub id: String,
    pub label: String,
}

pub fn extract_potluck_slots(event: &Event) -> Vec<PotluckSlot> {
    event
        .tags
        .iter()
        .filter_map(|tag| {
            let s = tag.as_slice();
            if s.first().map(String::as_str) == Some("potluck") && s.len() >= 3 {
                Some(PotluckSlot {
                    id: s[1].clone(),
                    label: s[2].clone(),
                })
            } else {
                None
            }
        })
        .collect()
}

/// Check if an RSVP (`kind 31925`) claims a specific potluck slot (`["potluck", "<slot-id>", "<dish>"]`).
pub fn extract_rsvp_potluck_claim(event: &Event) -> Option<(String, String)> {
    event.tags.iter().find_map(|tag| {
        let s = tag.as_slice();
        if s.first().map(String::as_str) == Some("potluck") && s.len() >= 2 {
            Some((
                s[1].clone(),
                s.get(2).cloned().unwrap_or_else(|| "Bringing this!".to_string()),
            ))
        } else {
            None
        }
    })
}

/// Current schema version for [`KitchenKeepers`].
pub const KITCHEN_KEEPERS_SCHEMA_VERSION: u32 = 1;

/// Personal Recipe Keepers payload stored in `kind 30078` (`d = "nostr.blue/kitchen-keepers"`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KitchenKeepers {
    #[serde(default = "default_keepers_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub recipe_coords: Vec<String>,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl Default for KitchenKeepers {
    fn default() -> Self {
        Self {
            schema_version: KITCHEN_KEEPERS_SCHEMA_VERSION,
            recipe_coords: Vec::new(),
            updated_at: 0,
            extra: BTreeMap::new(),
        }
    }
}

impl KitchenKeepers {
    pub fn is_read_only_future_schema(&self) -> bool {
        self.schema_version > KITCHEN_KEEPERS_SCHEMA_VERSION
    }
}

fn default_keepers_version() -> u32 {
    KITCHEN_KEEPERS_SCHEMA_VERSION
}

/// Render a standalone Markdown export for a recipe (for offline backup / cookbook download).
pub fn render_recipe_markdown(meta: &RecipeMetadata, parsed: &ParsedRecipe) -> String {
    let mut out = format!("# {}\n\n", meta.title);
    if let Some(ref sum) = meta.summary
        && !sum.trim().is_empty()
    {
        out.push_str(&format!("*{sum}*\n\n"));
    }
    if parsed.details.prep_time.is_some()
        || parsed.details.cook_time.is_some()
        || parsed.details.servings.is_some()
    {
        out.push_str("## Details\n\n");
        if let Some(ref p) = parsed.details.prep_time {
            out.push_str(&format!("- Prep time: {p}\n"));
        }
        if let Some(ref c) = parsed.details.cook_time {
            out.push_str(&format!("- Cook time: {c}\n"));
        }
        if let Some(ref s) = parsed.details.servings {
            out.push_str(&format!("- Servings: {s}\n"));
        }
        out.push('\n');
    }
    if let Some(ref notes) = parsed.chef_notes
        && !notes.trim().is_empty()
    {
        out.push_str("## Chef's notes\n\n");
        out.push_str(notes.trim());
        out.push_str("\n\n");
    }
    out.push_str("## Ingredients\n\n");
    for ing in &parsed.ingredients {
        if let Some(sub) = ing.strip_prefix("### ") {
            out.push_str(&format!("\n### {sub}\n\n"));
        } else {
            out.push_str(&format!("- {ing}\n"));
        }
    }
    out.push_str("\n## Directions\n\n");
    let mut step_num = 1usize;
    for dir in &parsed.directions {
        if let Some(sub) = dir.strip_prefix("### ") {
            out.push_str(&format!("\n### {sub}\n\n"));
        } else {
            out.push_str(&format!("{step_num}. {dir}\n"));
            step_num += 1;
        }
    }
    if !parsed.other_sections.is_empty() {
        for (heading, body) in &parsed.other_sections {
            out.push_str(&format!("\n## {heading}\n\n{body}\n"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recipes::recipe::parse_recipe;

    #[test]
    fn test_markdown_export_roundtrip() {
        let src = "## Details\n\n- Prep time: 5m\n- Servings: 2\n\n## Ingredients\n\n- 1 cup oats\n\n## Directions\n\n1. Simmer oats\n";
        let parsed = parse_recipe(src).unwrap();
        let meta = RecipeMetadata {
            title: "Morning Oats".into(),
            summary: Some("Warm and hearty".into()),
            ..Default::default()
        };
        let md = render_recipe_markdown(&meta, &parsed);
        assert!(md.contains("# Morning Oats"));
        assert!(md.contains("- 1 cup oats"));
        assert!(md.contains("1. Simmer oats"));
    }
}
