//! Create New Recipe Page (Kind 30023 · Recipe schema).
//!
//! Modernized on `ComposerShell` with `CreateAction::Recipe` orb header.

use crate::components::{ComposerShell, ComposerWidth, RecipeForm, RecipeFormData};
use crate::routes::Route;
use crate::stores::create_menu_store::CreateAction;
use crate::stores::recipe_store;
use dioxus::prelude::*;

#[component]
pub fn RecipeNew() -> Element {
    let navigator = use_navigator();
    let mut is_submitting = use_signal(|| false);
    let mut errors = use_signal(|| None::<Vec<String>>);

    let handle_submit = move |form_data: RecipeFormData| {
        if let Err(validation_errors) = form_data.validate() {
            errors.set(Some(validation_errors));
            return;
        }
        errors.set(None);
        is_submitting.set(true);
        spawn(async move {
            let content = form_data.to_markdown();
            let summary = if form_data.summary.trim().is_empty() {
                None
            } else {
                Some(form_data.summary.as_str())
            };
            let soundtrack = (!form_data.soundtrack_coord.trim().is_empty())
                .then(|| form_data.soundtrack_coord.trim().to_string());
            match recipe_store::publish_recipe_with_extras(
                &form_data.title,
                summary,
                &form_data.image_urls,
                &content,
                form_data.tags.clone(),
                recipe_store::RecipePublishExtras {
                    soundtrack_coord: soundtrack,
                    ..Default::default()
                },
            )
            .await
            {
                Ok(naddr) => {
                    navigator.push(Route::RecipeDetail { naddr });
                }
                Err(e) => {
                    errors.set(Some(vec![e]));
                    is_submitting.set(false);
                }
            }
        });
    };

    rsx! {
        ComposerShell {
            action: Some(CreateAction::Recipe),
            title: "Create Recipe".to_string(),
            subtitle: Some("Kind 30023 · Structured Markdown recipe".to_string()),
            width: ComposerWidth::Compact,
            back_route: Some(Route::RecipesHome {}),
            RecipeForm {
                submit_text: "Publish Recipe".to_string(),
                on_submit: handle_submit,
                is_submitting: *is_submitting.read(),
                errors: errors.read().clone(),
            }
        }
    }
}
