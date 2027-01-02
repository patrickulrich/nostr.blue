use nostr::event::Event;
use regex::Regex;

/// Base tag prefix for recipe filtering (used when publishing)
pub const RECIPE_TAG_PREFIX: &str = "nostrcooking";
/// Alternative community recipe tag prefix
pub const RECIPE_TAG_PREFIX_ALT: &str = "zapcooking";
/// All supported recipe tag prefixes for reading/filtering
pub const RECIPE_TAG_PREFIXES: &[&str] = &[RECIPE_TAG_PREFIX, RECIPE_TAG_PREFIX_ALT];

/// Recipe details extracted from the Details section
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RecipeDetails {
    pub prep_time: Option<String>,
    pub cook_time: Option<String>,
    pub total_time: Option<String>,
    pub servings: Option<String>,
}

/// Parsed recipe content from markdown (lossless for custom sections & subheadings)
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ParsedRecipe {
    pub chef_notes: Option<String>,
    pub details: RecipeDetails,
    pub ingredients: Vec<String>,
    pub directions: Vec<String>,
    pub equipment: Vec<String>,
    pub additional_resources: Option<String>,
    /// Unrecognized `## Heading` sections preserved losslessly on edit/round-trip.
    pub other_sections: Vec<(String, String)>,
}

/// Recipe metadata extracted from event tags
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RecipeMetadata {
    pub title: String,
    pub summary: Option<String>,
    /// All images from the recipe (supports multiple images)
    pub images: Vec<String>,
    pub identifier: Option<String>,
    pub published_at: u64,
    pub tags: Vec<String>,
    /// Optional upstream recipe coordinate (`["forked-from", "30023:<pk>:<d>"]`).
    pub forked_from: Option<String>,
    /// Optional attached Kitchen Soundtrack (`["a", "34139:..." | "31237:...", relay?, "soundtrack"]`).
    pub soundtrack_coord: Option<String>,
    /// Optional attached NIP-A0 Voice Kitchen Tip event IDs (`["e", "<id>", relay?, "voice-tip"]`).
    pub voice_tip_ids: Vec<String>,
    /// Optional external source URL (`["r", "https://..."]`).
    pub source_url: Option<String>,
}

impl RecipeMetadata {
    /// Get primary (first) image for display in cards/thumbnails
    pub fn primary_image(&self) -> Option<&String> {
        self.images.first()
    }
}

/// Validation error types
#[derive(Clone, Debug, PartialEq)]
pub enum ValidationError {
    MissingSections,
    NoIngredients,
    NoDirections,
    InvalidDirectionFormat(String),
    ChefNotesTooLong,
    PrepTimeTooLong,
    CookTimeTooLong,
    ServingsTooLong,
    IngredientTooLong,
    DirectionTooLong,
}

impl std::fmt::Display for ValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ValidationError::MissingSections => write!(f, "Recipe sections are missing"),
            ValidationError::NoIngredients => {
                write!(f, "At least one ingredient is required")
            }
            ValidationError::NoDirections => {
                write!(f, "At least one direction step is required")
            }
            ValidationError::InvalidDirectionFormat(msg) => {
                write!(f, "Invalid direction format: {}", msg)
            }
            ValidationError::ChefNotesTooLong => {
                write!(f, "Chef's notes exceed character limit")
            }
            ValidationError::PrepTimeTooLong => {
                write!(f, "Prep time exceeds character limit")
            }
            ValidationError::CookTimeTooLong => {
                write!(f, "Cook time exceeds character limit")
            }
            ValidationError::ServingsTooLong => {
                write!(f, "Servings exceed character limit")
            }
            ValidationError::IngredientTooLong => {
                write!(f, "An ingredient exceeds character limit")
            }
            ValidationError::DirectionTooLong => {
                write!(f, "A direction step exceeds character limit")
            }
        }
    }
}

/// Check if a line is a `### Subheading` (strictly requires space after hashes so `#10 can` is never misparsed).
pub fn parse_subheading(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    if let Some(rest) = trimmed.strip_prefix("### ") {
        let heading = rest.trim().trim_end_matches(':').trim();
        if !heading.is_empty() {
            return Some(heading);
        }
    }
    None
}

/// Normalize a markdown key label by stripping leading emojis, symbols, bold/italic markers, and whitespace.
fn normalize_detail_key(raw: &str) -> String {
    let stripped = raw
        .trim()
        .trim_matches('*')
        .trim_matches('_')
        .trim();
    let mut started = false;
    let mut out = String::new();
    for ch in stripped.chars() {
        if !started {
            if ch.is_ascii_alphabetic() {
                started = true;
                out.push(ch.to_ascii_lowercase());
            }
        } else if ch.is_ascii_alphanumeric() || ch.is_ascii_whitespace() {
            out.push(ch.to_ascii_lowercase());
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Parse and validate recipe markdown content (lenient on emoji-prefixed Details, case-insensitive headings,
/// `### Subheadings` guarded against `#10 can`, and lossless for custom `##` sections).
pub fn parse_recipe(markdown: &str) -> Result<ParsedRecipe, ValidationError> {
    parse_recipe_inner(markdown, true)
}

/// Lenient reader parser for wild Nostr recipes that may use bullets/arbitrary numbers in Directions
/// or omit formal `##` headers while still having recipe content.
pub fn parse_recipe_lenient(markdown: &str) -> ParsedRecipe {
    parse_recipe_inner(markdown, false).unwrap_or_else(|_| ParsedRecipe {
        chef_notes: (!markdown.trim().is_empty()).then(|| markdown.trim().to_string()),
        ..Default::default()
    })
}

fn parse_recipe_inner(markdown: &str, strict: bool) -> Result<ParsedRecipe, ValidationError> {
    let mut recipe = ParsedRecipe::default();
    let mut found_sections = false;
    let lines: Vec<&str> = markdown.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if let Some(raw_section) = line.strip_prefix("## ") {
            found_sections = true;
            let section_name = raw_section.trim();
            let section_norm = normalize_detail_key(section_name);
            let mut content_lines = Vec::new();
            i += 1;
            while i < lines.len() && !lines[i].starts_with("## ") {
                content_lines.push(lines[i]);
                i += 1;
            }
            let content = content_lines.join("\n").trim().to_string();
            match section_norm.as_str() {
                "chefs notes" | "chef notes" | "notes" | "about" | "story" => {
                    if content.len() > 99999 {
                        return Err(ValidationError::ChefNotesTooLong);
                    }
                    if !content.is_empty() {
                        recipe.chef_notes = Some(content);
                    }
                }
                "details" | "info" | "overview" => {
                    parse_details(&content, &mut recipe.details)?;
                }
                "ingredients" => {
                    recipe.ingredients = parse_ingredients(&content)?;
                }
                "directions" | "instructions" | "steps" | "method" | "preparation" => {
                    recipe.directions = parse_directions(&content, strict)?;
                }
                "equipment" | "tools" | "kitchen tools" => {
                    recipe.equipment = parse_ingredients(&content)?;
                }
                "additional resources" | "resources" | "tips" => {
                    if !content.is_empty() {
                        recipe.additional_resources = Some(content);
                    }
                }
                _ => {
                    if !content.is_empty() {
                        recipe
                            .other_sections
                            .push((section_name.to_string(), content));
                    }
                }
            }
        } else {
            i += 1;
        }
    }
    if !found_sections {
        return Err(ValidationError::MissingSections);
    }
    if recipe.ingredients.is_empty() {
        return Err(ValidationError::NoIngredients);
    }
    if recipe.directions.is_empty() {
        return Err(ValidationError::NoDirections);
    }
    Ok(recipe)
}

/// Parse the Details section content (handles plain and emoji-prefixed bullets like `- ⏲️ Prep time: 10 min`).
fn parse_details(content: &str, details: &mut RecipeDetails) -> Result<(), ValidationError> {
    for line in content.lines() {
        let line = line.trim();
        let rest = line
            .strip_prefix("- ")
            .or_else(|| line.strip_prefix("* "))
            .unwrap_or(line);
        if let Some((raw_key, raw_val)) = rest.split_once(':') {
            let value = raw_val.trim().trim_matches('*').trim();
            if value.is_empty() {
                continue;
            }
            match normalize_detail_key(raw_key).as_str() {
                "prep time" | "prep" => {
                    if value.len() > 999 {
                        return Err(ValidationError::PrepTimeTooLong);
                    }
                    details.prep_time = Some(value.to_string());
                }
                "cook time" | "cook" | "bake time" => {
                    if value.len() > 999 {
                        return Err(ValidationError::CookTimeTooLong);
                    }
                    details.cook_time = Some(value.to_string());
                }
                "total time" | "total" => {
                    if value.len() <= 999 {
                        details.total_time = Some(value.to_string());
                    }
                }
                "servings" | "serves" | "yield" => {
                    if value.len() > 999 {
                        return Err(ValidationError::ServingsTooLong);
                    }
                    details.servings = Some(value.to_string());
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// Parse ingredients from bullet list (preserving `### Subheading` markers while ignoring `#10 can`).
fn parse_ingredients(content: &str) -> Result<Vec<String>, ValidationError> {
    let mut ingredients = Vec::new();
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(sub) = parse_subheading(line) {
            ingredients.push(format!("### {sub}"));
            continue;
        }
        let item = line
            .strip_prefix("- ")
            .or_else(|| line.strip_prefix("* "))
            .or_else(|| line.strip_prefix("• "));
        if let Some(stripped) = item {
            let ingredient = stripped.trim();
            if ingredient.len() > 9999 {
                return Err(ValidationError::IngredientTooLong);
            }
            if !ingredient.is_empty() {
                ingredients.push(ingredient.to_string());
            }
        }
    }
    Ok(ingredients)
}

/// Parse directions from numbered or bulleted list (supports continuation lines & `### Subheading` parts).
fn parse_directions(content: &str, strict: bool) -> Result<Vec<String>, ValidationError> {
    let mut directions: Vec<String> = Vec::new();
    let number_re = Regex::new(r"^(\d+)[.)]\s*(.*)$").unwrap();
    let mut expected_step = 1usize;
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(sub) = parse_subheading(line) {
            directions.push(format!("### {sub}"));
            // Reset step numbering if a new `### Part` restarts at 1
            continue;
        }
        if let Some(cap) = number_re.captures(line) {
            let step_num: usize = cap.get(1).unwrap().as_str().parse().unwrap_or(0);
            let step_text = cap.get(2).map(|m| m.as_str().trim()).unwrap_or("");
            if strict && step_num != expected_step && step_num != 1 {
                return Err(ValidationError::InvalidDirectionFormat(format!(
                    "Expected step {}, found step {}",
                    expected_step, step_num,
                )));
            }
            directions.push(step_text.to_string());
            expected_step = step_num.saturating_add(1);
        } else if !strict && (line.starts_with("- ") || line.starts_with("* ")) {
            let text = line[2..].trim();
            if !text.is_empty() {
                directions.push(text.to_string());
            }
        } else if let Some(current_step) = directions.last_mut()
            && !current_step.starts_with("### ")
        {
            if current_step.is_empty() {
                *current_step = line.to_string();
            } else {
                current_step.push('\n');
                current_step.push_str(line);
            }
        } else if !strict {
            directions.push(line.to_string());
        }
    }
    for direction in &directions {
        if direction.len() > 9999 {
            return Err(ValidationError::DirectionTooLong);
        }
    }
    directions.retain(|d| !d.trim().is_empty());
    Ok(directions)
}

/// Extract recipe metadata from a Kind 30023 event
#[allow(clippy::field_reassign_with_default)]
pub fn extract_metadata(event: &Event) -> RecipeMetadata {
    let mut meta = RecipeMetadata::default();
    meta.title = event
        .tags
        .iter()
        .find(|tag| tag.kind() == "title")
        .and_then(|tag| tag.content())
        .map(|s| s.to_string())
        .unwrap_or_else(|| "Untitled Recipe".to_string());
    meta.summary = event
        .tags
        .iter()
        .find(|tag| tag.kind() == "summary")
        .and_then(|tag| tag.content())
        .map(|s| s.to_string());
    meta.images = event
        .tags
        .iter()
        .filter(|tag| tag.kind() == "image")
        .filter_map(|tag| tag.content().map(|s| s.to_string()))
        .collect();
    meta.identifier = event.tags.identifier().map(|s| s.to_string());
    meta.published_at = event
        .tags
        .iter()
        .find(|tag| tag.kind() == "published_at")
        .and_then(|tag| tag.content())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or_else(|| event.created_at.as_secs());
    meta.forked_from = event
        .tags
        .iter()
        .find(|tag| tag.kind() == "forked-from")
        .and_then(|tag| tag.content())
        .map(|s| s.to_string());
    meta.source_url = event
        .tags
        .iter()
        .find(|tag| tag.kind() == "r")
        .and_then(|tag| tag.content())
        .map(|s| s.to_string());

    for tag in event.tags.iter() {
        let s = tag.as_slice();
        if s.first().map(String::as_str) == Some("a")
            && s.get(3).map(String::as_str) == Some("soundtrack")
            && let Some(coord) = s.get(1)
        {
            meta.soundtrack_coord = Some(coord.clone());
        } else if s.first().map(String::as_str) == Some("e")
            && s.get(3).map(String::as_str) == Some("voice-tip")
            && let Some(eid) = s.get(1)
        {
            meta.voice_tip_ids.push(eid.clone());
        }
    }

    meta.tags = event
        .tags
        .hashtags()
        .filter(|tag| {
            RECIPE_TAG_PREFIXES
                .iter()
                .any(|prefix| tag.starts_with(prefix) && *tag != *prefix)
        })
        .map(|tag| {
            for prefix in RECIPE_TAG_PREFIXES {
                if let Some(stripped) = tag.strip_prefix(&format!("{}-", prefix)) {
                    return stripped.to_string();
                }
            }
            tag.to_string()
        })
        .collect();
    meta
}

/// Check if an event is a recipe (has nostrcooking or zapcooking tag)
pub fn is_recipe_event(event: &Event) -> bool {
    event
        .tags
        .hashtags()
        .any(|tag| RECIPE_TAG_PREFIXES.contains(&tag))
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID_RECIPE: &str = r#"## Chef's notes

This is a simple test recipe.

## Details

- ⏲️ Prep time: 10 minutes
- 🍳 Cook time: 20 minutes
- 🍽️ Servings: 4

## Ingredients

### Dough
- 2 cups flour
- 1 #10 can crushed tomatoes
- 1 egg

## Directions

1. Mix dry ingredients
2. Add wet ingredients
3. Bake at 350F

## Wine Pairing

Pairs nicely with Chianti.

## Additional Resources

Check out my other recipes!
"#;

    #[test]
    fn test_parse_valid_recipe_with_emojis_subheadings_and_lossless_sections() {
        let recipe = parse_recipe(VALID_RECIPE).expect("valid recipe");
        assert_eq!(
            recipe.chef_notes,
            Some("This is a simple test recipe.".to_string())
        );
        assert_eq!(recipe.details.prep_time, Some("10 minutes".to_string()));
        assert_eq!(recipe.details.cook_time, Some("20 minutes".to_string()));
        assert_eq!(recipe.details.servings, Some("4".to_string()));
        assert_eq!(recipe.ingredients[0], "### Dough");
        assert_eq!(recipe.ingredients[2], "1 #10 can crushed tomatoes");
        assert_eq!(recipe.directions.len(), 3);
        assert_eq!(recipe.other_sections.len(), 1);
        assert_eq!(recipe.other_sections[0].0, "Wine Pairing");
        assert!(recipe.additional_resources.is_some());
    }

    #[test]
    fn test_minimal_recipe() {
        let minimal = "## Ingredients\n\n- Water\n\n## Directions\n\n1. Pour water\n";
        let recipe = parse_recipe(minimal).unwrap();
        assert_eq!(recipe.ingredients.len(), 1);
        assert_eq!(recipe.directions.len(), 1);
    }

    #[test]
    fn test_missing_ingredients() {
        let no_ingredients = "## Directions\n\n1. Do something\n";
        assert!(matches!(
            parse_recipe(no_ingredients),
            Err(ValidationError::NoIngredients)
        ));
    }

    #[test]
    fn test_missing_directions() {
        let no_directions = "## Ingredients\n\n- Something\n";
        assert!(matches!(
            parse_recipe(no_directions),
            Err(ValidationError::NoDirections)
        ));
    }

    #[test]
    fn test_hash_10_can_is_not_subheading() {
        assert_eq!(parse_subheading("#10 can tomatoes"), None);
        assert_eq!(parse_subheading("### Sauce:"), Some("Sauce"));
    }

    #[test]
    fn test_parse_directions_handles_usize_max_step_without_overflow() {
        let content = format!(
            "## Ingredients\n\n- Water\n\n## Directions\n\n{}. Boil water\n",
            usize::MAX
        );
        let recipe = parse_recipe_lenient(&content);
        assert_eq!(recipe.directions, vec!["Boil water".to_string()]);
    }
}
