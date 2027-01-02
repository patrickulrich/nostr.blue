//! Pure-Rust encrypted My Kitchen NIP-78 models (`kind 30078`):
//! - Grocery List (`d = "nostr.blue/kitchen-grocery"`)
//! - Pantry Inventory (`d = "nostr.blue/kitchen-pantry"`)
//! - Weekly Meal Plan (`d = "nostr.blue/kitchen-mealplan"`)
//! - Pure offline "Cook From My Pantry" coverage matcher & "Dinner Changes" grocery diff.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const KITCHEN_SCHEMA_VERSION: u32 = 1;
pub const KITCHEN_GROCERY_D_TAG: &str = "nostr.blue/kitchen-grocery";
pub const KITCHEN_PANTRY_D_TAG: &str = "nostr.blue/kitchen-pantry";
pub const KITCHEN_MEALPLAN_D_TAG: &str = "nostr.blue/kitchen-mealplan";

fn default_kitchen_version() -> u32 {
    KITCHEN_SCHEMA_VERSION
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroceryItem {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub checked: bool,
    #[serde(default)]
    pub recipe_coord: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroceryList {
    #[serde(default = "default_kitchen_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub items: Vec<GroceryItem>,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl Default for GroceryList {
    fn default() -> Self {
        Self {
            schema_version: KITCHEN_SCHEMA_VERSION,
            items: Vec::new(),
            updated_at: 0,
            extra: BTreeMap::new(),
        }
    }
}

impl GroceryList {
    pub fn is_read_only_future_schema(&self) -> bool {
        self.schema_version > KITCHEN_SCHEMA_VERSION
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PantryItem {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub quantity: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PantryInventory {
    #[serde(default = "default_kitchen_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub items: Vec<PantryItem>,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl Default for PantryInventory {
    fn default() -> Self {
        Self {
            schema_version: KITCHEN_SCHEMA_VERSION,
            items: Vec::new(),
            updated_at: 0,
            extra: BTreeMap::new(),
        }
    }
}

impl PantryInventory {
    pub fn is_read_only_future_schema(&self) -> bool {
        self.schema_version > KITCHEN_SCHEMA_VERSION
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MealPlanSlot {
    pub id: String,
    /// Day name (`Mon`, `Tue`, `Wed`, `Thu`, `Fri`, `Sat`, `Sun`)
    pub day: String,
    /// Meal (`Breakfast`, `Lunch`, `Dinner`)
    pub meal: String,
    pub title: String,
    #[serde(default)]
    pub recipe_naddr: Option<String>,
    #[serde(default)]
    pub recipe_coord: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MealPlan {
    #[serde(default = "default_kitchen_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub slots: Vec<MealPlanSlot>,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl Default for MealPlan {
    fn default() -> Self {
        Self {
            schema_version: KITCHEN_SCHEMA_VERSION,
            slots: Vec::new(),
            updated_at: 0,
            extra: BTreeMap::new(),
        }
    }
}

impl MealPlan {
    pub fn is_read_only_future_schema(&self) -> bool {
        self.schema_version > KITCHEN_SCHEMA_VERSION
    }
}

/// Pure-Rust coverage result for "Cook From My Pantry".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PantryMatch {
    pub matched_count: usize,
    pub total_count: usize,
    pub missing_ingredients: Vec<String>,
}

impl PantryMatch {
    pub fn coverage_percent(&self) -> u8 {
        if self.total_count == 0 {
            return 0;
        }
        ((self.matched_count as f64 / self.total_count as f64) * 100.0).round() as u8
    }
}

fn ingredient_matches_item(ingredient_line: &str, needle: &str) -> bool {
    let ing = ingredient_line.to_ascii_lowercase();
    let n = needle.trim().to_ascii_lowercase();
    n.len() >= 2 && ing.contains(&n)
}

/// Score how many ingredients of a recipe are already stocked in the user's pantry.
pub fn match_pantry_coverage(ingredients: &[String], pantry: &PantryInventory) -> PantryMatch {
    let mut matched = 0usize;
    let mut total = 0usize;
    let mut missing = Vec::new();
    for line in ingredients {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("### ") {
            continue;
        }
        total += 1;
        let has_it = pantry
            .items
            .iter()
            .any(|p| ingredient_matches_item(trimmed, &p.name));
        if has_it {
            matched += 1;
        } else {
            missing.push(trimmed.to_string());
        }
    }
    PantryMatch {
        matched_count: matched,
        total_count: total,
        missing_ingredients: missing,
    }
}

/// Diff-reviewed "Dinner Changes" breakdown before adding a recipe's ingredients to the Grocery List.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GroceryDiff {
    pub to_buy: Vec<String>,
    pub already_in_pantry: Vec<String>,
    pub already_on_list: Vec<String>,
}

pub fn compute_grocery_diff(
    ingredients: &[String],
    pantry: &PantryInventory,
    grocery: &GroceryList,
) -> GroceryDiff {
    let mut diff = GroceryDiff::default();
    for line in ingredients {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("### ") {
            continue;
        }
        if pantry
            .items
            .iter()
            .any(|p| ingredient_matches_item(trimmed, &p.name))
        {
            diff.already_in_pantry.push(trimmed.to_string());
        } else if grocery.items.iter().any(|g| {
            !g.checked
                && (g.text.eq_ignore_ascii_case(trimmed)
                    || ingredient_matches_item(trimmed, &g.text))
        }) {
            diff.already_on_list.push(trimmed.to_string());
        } else {
            diff.to_buy.push(trimmed.to_string());
        }
    }
    diff
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pantry_coverage_and_dinner_changes_diff() {
        let pantry = PantryInventory {
            items: vec![
                PantryItem {
                    id: "1".into(),
                    name: "olive oil".into(),
                    quantity: None,
                    category: None,
                },
                PantryItem {
                    id: "2".into(),
                    name: "garlic".into(),
                    quantity: None,
                    category: None,
                },
            ],
            ..Default::default()
        };
        let grocery = GroceryList {
            items: vec![GroceryItem {
                id: "g1".into(),
                text: "pasta".into(),
                checked: false,
                recipe_coord: None,
            }],
            ..Default::default()
        };
        let ings = vec![
            "### Pasta".into(),
            "2 tbsp olive oil".into(),
            "3 cloves garlic".into(),
            "1 lb pasta".into(),
            "1 bunch fresh basil".into(),
        ];
        let cov = match_pantry_coverage(&ings, &pantry);
        assert_eq!(cov.total_count, 4);
        assert_eq!(cov.matched_count, 2);
        assert_eq!(cov.coverage_percent(), 50);

        let diff = compute_grocery_diff(&ings, &pantry, &grocery);
        assert_eq!(diff.already_in_pantry.len(), 2);
        assert_eq!(diff.already_on_list, vec!["1 lb pasta"]);
        assert_eq!(diff.to_buy, vec!["1 bunch fresh basil"]);
    }
}
