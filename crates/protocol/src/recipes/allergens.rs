//! Pure-Rust allergen detection & common culinary ingredient swaps.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Allergen {
    Gluten,
    Dairy,
    Eggs,
    TreeNuts,
    Peanuts,
    Soy,
    Shellfish,
    Fish,
    Sesame,
}

impl Allergen {
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Gluten => "Gluten",
            Self::Dairy => "Dairy",
            Self::Eggs => "Eggs",
            Self::TreeNuts => "Tree Nuts",
            Self::Peanuts => "Peanuts",
            Self::Soy => "Soy",
            Self::Shellfish => "Shellfish",
            Self::Fish => "Fish",
            Self::Sesame => "Sesame",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SwapSuggestion {
    pub keyword: &'static str,
    pub substitute: &'static str,
    pub note: &'static str,
}

pub const COMMON_SWAPS: &[SwapSuggestion] = &[
    SwapSuggestion {
        keyword: "buttermilk",
        substitute: "1 cup milk + 1 tbsp lemon juice or vinegar",
        note: "Let stand 5 minutes before using.",
    },
    SwapSuggestion {
        keyword: "heavy cream",
        substitute: "3/4 cup milk + 1/4 cup melted butter (or coconut cream)",
        note: "Works well in sauces and soups (not for whipping).",
    },
    SwapSuggestion {
        keyword: "sour cream",
        substitute: "Equal amount plain Greek yogurt",
        note: "1:1 swap with extra protein.",
    },
    SwapSuggestion {
        keyword: "butter",
        substitute: "Olive oil (3/4 amount) or vegan butter (1:1)",
        note: "Use solid coconut oil for baking.",
    },
    SwapSuggestion {
        keyword: "egg",
        substitute: "1 tbsp ground flaxseed + 3 tbsp water (per egg)",
        note: "Rest 5 minutes; ideal for baking.",
    },
    SwapSuggestion {
        keyword: "all-purpose flour",
        substitute: "1:1 gluten-free flour blend or oat flour",
        note: "Add 1/4 tsp xanthan gum per cup if blend omits it.",
    },
    SwapSuggestion {
        keyword: "soy sauce",
        substitute: "Tamari (gluten-free) or coconut aminos",
        note: "Coconut aminos is slightly sweeter and lower sodium.",
    },
    SwapSuggestion {
        keyword: "brown sugar",
        substitute: "1 cup white sugar + 1 tbsp molasses (or maple syrup)",
        note: "Mix well until uniform.",
    },
    SwapSuggestion {
        keyword: "breadcrumbs",
        substitute: "Crushed oats, cornflakes, or almond meal",
        note: "Almond meal keeps breading gluten-free.",
    },
    SwapSuggestion {
        keyword: "shallot",
        substitute: "Yellow onion + pinch of garlic",
        note: "Use roughly 1/2 small onion per shallot.",
    },
    SwapSuggestion {
        keyword: "white wine",
        substitute: "Broth + 1 tsp lemon juice or apple cider vinegar",
        note: "Alcohol-free deglazing swap.",
    },
    SwapSuggestion {
        keyword: "ricotta",
        substitute: "Blended cottage cheese or tofu ricotta",
        note: "Drain excess liquid before layering.",
    },
];

/// Detect major allergens mentioned across a recipe's ingredient list.
pub fn detect_allergens(ingredients: &[String]) -> Vec<Allergen> {
    let joined = ingredients
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join("\n");
    let mut found = Vec::new();
    let checks: &[(Allergen, &[&str])] = &[
        (
            Allergen::Gluten,
            &["wheat", "flour", "bread", "pasta", "noodle", "barley", "rye", "couscous", "soy sauce", "panko"],
        ),
        (
            Allergen::Dairy,
            &["milk", "butter", "cream", "cheese", "yogurt", "parmesan", "mozzarella", "cheddar", "ricotta", "ghee", "whey"],
        ),
        (Allergen::Eggs, &["egg", "eggs", "mayonnaise", "mayo"]),
        (
            Allergen::TreeNuts,
            &["almond", "walnut", "pecan", "cashew", "pistachio", "hazelnut", "macadamia", "pine nut"],
        ),
        (Allergen::Peanuts, &["peanut", "peanuts"]),
        (Allergen::Soy, &["soy", "tofu", "tempeh", "edamame", "miso", "tamari"]),
        (
            Allergen::Shellfish,
            &["shrimp", "prawn", "crab", "lobster", "clam", "mussel", "oyster", "scallop"],
        ),
        (
            Allergen::Fish,
            &["salmon", "tuna", "cod", "anchovy", "sardine", "fish sauce", "halibut", "trout"],
        ),
        (Allergen::Sesame, &["sesame", "tahini"]),
    ];
    for (allergen, keywords) in checks {
        if keywords.iter().any(|kw| joined.contains(kw)) {
            // Avoid false positive for "gluten-free flour" or "almond milk" on milk alone when obvious
            if *allergen == Allergen::Gluten && joined.contains("gluten-free") && !joined.contains("wheat") {
                continue;
            }
            found.push(*allergen);
        }
    }
    found
}

/// Find helpful ingredient swap suggestions relevant to a recipe's ingredients.
pub fn find_swaps_for_ingredients(ingredients: &[String]) -> Vec<&'static SwapSuggestion> {
    let joined = ingredients
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join("\n");
    COMMON_SWAPS
        .iter()
        .filter(|s| joined.contains(s.keyword))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_allergens_and_swaps() {
        let ings = vec![
            "2 cups all-purpose flour".into(),
            "1 cup buttermilk".into(),
            "2 large eggs".into(),
            "1 tbsp soy sauce".into(),
        ];
        let allergens = detect_allergens(&ings);
        assert!(allergens.contains(&Allergen::Gluten));
        assert!(allergens.contains(&Allergen::Dairy));
        assert!(allergens.contains(&Allergen::Eggs));
        assert!(allergens.contains(&Allergen::Soy));

        let swaps = find_swaps_for_ingredients(&ings);
        assert!(swaps.iter().any(|s| s.keyword == "buttermilk"));
        assert!(swaps.iter().any(|s| s.keyword == "soy sauce"));
    }
}
