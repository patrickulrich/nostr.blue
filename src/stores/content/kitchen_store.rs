//! Encrypted My Kitchen Store (`kind 30078` NIP-44) & BYOK Sous Chef helper.
//!
//! Syncs private Grocery List (`nostr.blue/kitchen-grocery`), Pantry Inventory
//! (`nostr.blue/kitchen-pantry`), and Weekly Meal Plan (`nostr.blue/kitchen-mealplan`)
//! strictly via `kind 10013` Private Outbox relays when configured, with local
//! per-account offline mirror in `platform::storage`.

use crate::platform::storage;
use crate::platform::timestamp::now_secs;
use crate::stores::auth_store;
use crate::stores::nostr_client;
use crate::stores::publish_queue;
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::relay;
use dioxus::prelude::*;
use nostr::event::{EventBuilder, Kind, Tag};
use nostr::filter::Filter;
use nostr::key::PublicKey;
use nostrblue_protocol::recipes::kitchen::{
    GroceryItem, GroceryList, MealPlan, MealPlanSlot, PantryInventory, PantryItem,
    KITCHEN_GROCERY_D_TAG, KITCHEN_MEALPLAN_D_TAG, KITCHEN_PANTRY_D_TAG,
};
use serde::{de::DeserializeOwned, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::LazyLock;

const KIND_APP_DATA: u16 = 30078;

pub static GROCERY_LIST: GlobalSignal<GroceryList> = GlobalSignal::new(GroceryList::default);
pub static PANTRY_INVENTORY: GlobalSignal<PantryInventory> =
    GlobalSignal::new(PantryInventory::default);
pub static MEAL_PLAN: GlobalSignal<MealPlan> = GlobalSignal::new(MealPlan::default);
pub static KITCHEN_HYDRATED: GlobalSignal<bool> = GlobalSignal::new(|| false);

static GROCERY_LOCK: LazyLock<tokio::sync::Mutex<()>> =
    LazyLock::new(|| tokio::sync::Mutex::new(()));
static PANTRY_LOCK: LazyLock<tokio::sync::Mutex<()>> =
    LazyLock::new(|| tokio::sync::Mutex::new(()));
static MEALPLAN_LOCK: LazyLock<tokio::sync::Mutex<()>> =
    LazyLock::new(|| tokio::sync::Mutex::new(()));

/// Session generation at which each encrypted blob completed verified remote hydration (0 = unhydrated).
static GROCERY_HYDRATED_GEN: AtomicU64 = AtomicU64::new(0);
static PANTRY_HYDRATED_GEN: AtomicU64 = AtomicU64::new(0);
static MEALPLAN_HYDRATED_GEN: AtomicU64 = AtomicU64::new(0);

pub fn clear_kitchen_state() {
    GROCERY_HYDRATED_GEN.store(0, Ordering::Release);
    PANTRY_HYDRATED_GEN.store(0, Ordering::Release);
    MEALPLAN_HYDRATED_GEN.store(0, Ordering::Release);
    if dioxus::core::Runtime::try_current().is_some() {
        *GROCERY_LIST.write() = GroceryList::default();
        *PANTRY_INVENTORY.write() = PantryInventory::default();
        *MEAL_PLAN.write() = MealPlan::default();
        *KITCHEN_HYDRATED.write() = false;
    }
}

fn update_kitchen_hydrated_signal(generation: u64) {
    let all_ready = GROCERY_HYDRATED_GEN.load(Ordering::Acquire) == generation
        && PANTRY_HYDRATED_GEN.load(Ordering::Acquire) == generation
        && MEALPLAN_HYDRATED_GEN.load(Ordering::Acquire) == generation;
    if all_ready && dioxus::core::Runtime::try_current().is_some() {
        *KITCHEN_HYDRATED.write() = true;
    }
}

/// Load & verify a single encrypted kitchen blob symmetrically from `OUTBOX_RELAYS` (when configured)
/// or user `READ` relays, failing closed on fetch, decryption, or parse errors so callers never
/// overwrite remote data from an unhydrated or stale local snapshot.
async fn load_encrypted_blob_verified<T>(
    d_tag: &str,
    local_prefix: &str,
    updated_at: fn(&T) -> u64,
    generation: u64,
) -> Result<T, String>
where
    T: Default + Serialize + DeserializeOwned,
{
    let pubkey_hex = auth_store::get_pubkey().ok_or("Sign in to sync My Kitchen.")?;
    let local_key = format!("{local_prefix}:{pubkey_hex}");
    let mut best = storage::get::<T>(&local_key).unwrap_or_default();

    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("Signer is not attached yet.".to_string());
    }
    let pk = PublicKey::parse(&pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let filter = Filter::new()
        .author(pk)
        .kind(Kind::Custom(KIND_APP_DATA))
        .identifier(d_tag)
        .limit(3);
    let events = nostr_client::fetch_private_outbox_events_verified(
        filter,
        "kitchen_store::load_encrypted_blob",
    )
    .await?;
    if !auth_store::session_current(generation) {
        return Err("Account session changed during kitchen sync.".to_string());
    }
    if let Some(newest) = events
        .iter()
        .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
    {
        let signer = crate::stores::signer::get_signer()
            .ok_or("Signer not initialized")?
            .as_nostr_signer();
        let json = signer
            .nip44_decrypt(&pk, &newest.content)
            .await
            .map_err(|e| format!("Failed to decrypt {d_tag}: {e}"))?;
        let remote = serde_json::from_str::<T>(&json)
            .map_err(|e| format!("Failed to parse decrypted {d_tag}: {e}"))?;
        if !auth_store::session_current(generation) {
            return Err("Account session changed during kitchen sync.".to_string());
        }
        if updated_at(&remote) >= updated_at(&best) {
            best = remote;
            let _ = storage::set(&local_key, &best);
        }
    }
    Ok(best)
}

async fn ensure_grocery_hydrated_locked(generation: u64) -> Result<(), String> {
    if GROCERY_HYDRATED_GEN.load(Ordering::Acquire) == generation {
        return Ok(());
    }
    let grocery = load_encrypted_blob_verified::<GroceryList>(
        KITCHEN_GROCERY_D_TAG,
        "nostrblue_kitchen_grocery_v1",
        |g| g.updated_at,
        generation,
    )
    .await?;
    if !auth_store::session_current(generation) {
        return Err("Account session changed during grocery sync.".to_string());
    }
    if dioxus::core::Runtime::try_current().is_some() {
        *GROCERY_LIST.write() = grocery;
    }
    GROCERY_HYDRATED_GEN.store(generation, Ordering::Release);
    update_kitchen_hydrated_signal(generation);
    Ok(())
}

async fn ensure_pantry_hydrated_locked(generation: u64) -> Result<(), String> {
    if PANTRY_HYDRATED_GEN.load(Ordering::Acquire) == generation {
        return Ok(());
    }
    let pantry = load_encrypted_blob_verified::<PantryInventory>(
        KITCHEN_PANTRY_D_TAG,
        "nostrblue_kitchen_pantry_v1",
        |p| p.updated_at,
        generation,
    )
    .await?;
    if !auth_store::session_current(generation) {
        return Err("Account session changed during pantry sync.".to_string());
    }
    if dioxus::core::Runtime::try_current().is_some() {
        *PANTRY_INVENTORY.write() = pantry;
    }
    PANTRY_HYDRATED_GEN.store(generation, Ordering::Release);
    update_kitchen_hydrated_signal(generation);
    Ok(())
}

async fn ensure_mealplan_hydrated_locked(generation: u64) -> Result<(), String> {
    if MEALPLAN_HYDRATED_GEN.load(Ordering::Acquire) == generation {
        return Ok(());
    }
    let mealplan = load_encrypted_blob_verified::<MealPlan>(
        KITCHEN_MEALPLAN_D_TAG,
        "nostrblue_kitchen_mealplan_v1",
        |m| m.updated_at,
        generation,
    )
    .await?;
    if !auth_store::session_current(generation) {
        return Err("Account session changed during meal plan sync.".to_string());
    }
    if dioxus::core::Runtime::try_current().is_some() {
        *MEAL_PLAN.write() = mealplan;
    }
    MEALPLAN_HYDRATED_GEN.store(generation, Ordering::Release);
    update_kitchen_hydrated_signal(generation);
    Ok(())
}

async fn save_encrypted_blob<T: Serialize>(
    d_tag: &str,
    local_prefix: &str,
    alt_label: &str,
    value: &T,
    generation: u64,
) -> Result<(), String> {
    if !auth_store::session_current(generation) {
        return Err("Account session changed before saving.".to_string());
    }
    let Some(pubkey_hex) = auth_store::get_pubkey() else {
        return Err("Sign in to save My Kitchen.".to_string());
    };
    let local_key = format!("{local_prefix}:{pubkey_hex}");
    let _ = storage::set(&local_key, value);

    if !*nostr_client::HAS_SIGNER.peek() {
        return Ok(());
    }
    let pk = PublicKey::parse(&pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let json = serde_json::to_string(value).map_err(|e| format!("Serialize error: {e}"))?;
    let signer = crate::stores::signer::get_signer()
        .ok_or("Signer not initialized")?
        .as_nostr_signer();
    let ciphertext = signer
        .nip44_encrypt(&pk, &json)
        .await
        .map_err(|e| format!("Encrypt error: {e}"))?;
    if !auth_store::session_current(generation) {
        return Err("Account session changed before publishing.".to_string());
    }
    let builder = EventBuilder::new(Kind::Custom(KIND_APP_DATA), ciphertext).tags([
        Tag::identifier(d_tag),
        Tag::custom("alt", vec![alt_label.to_string()]),
    ]);
    let outbox = relay::nip65::OUTBOX_RELAYS.peek().clone();
    if !outbox.is_empty() {
        publish_queue::enqueue_builder_targeted(
            builder,
            QueueEventType::Other("kitchen".to_string()),
            outbox,
        )
        .await?;
    } else {
        publish_queue::enqueue_builder(builder, QueueEventType::Other("kitchen".to_string()))
            .await?;
    }
    Ok(())
}

/// Hydrate Grocery List, Pantry Inventory, and Meal Plan in parallel.
///
/// Each blob acquires its own mutex and only marks itself hydrated when remote sync
/// (via `OUTBOX_RELAYS` when configured) and decryption succeed.
pub async fn load_my_kitchen() {
    let generation = auth_store::session_generation();
    let (g_res, p_res, m_res) = futures::future::join3(
        async {
            let _guard = GROCERY_LOCK.lock().await;
            ensure_grocery_hydrated_locked(generation).await
        },
        async {
            let _guard = PANTRY_LOCK.lock().await;
            ensure_pantry_hydrated_locked(generation).await
        },
        async {
            let _guard = MEALPLAN_LOCK.lock().await;
            ensure_mealplan_hydrated_locked(generation).await
        },
    )
    .await;

    if let Err(e) = g_res {
        log::warn!("My Kitchen grocery hydration failed (fail-closed): {e}");
    }
    if let Err(e) = p_res {
        log::warn!("My Kitchen pantry hydration failed (fail-closed): {e}");
    }
    if let Err(e) = m_res {
        log::warn!("My Kitchen meal plan hydration failed (fail-closed): {e}");
    }
}

pub async fn add_grocery_items(
    items: Vec<String>,
    recipe_coord: Option<String>,
) -> Result<usize, String> {
    let generation = auth_store::session_generation();
    let _guard = GROCERY_LOCK.lock().await;
    ensure_grocery_hydrated_locked(generation).await?;

    let mut list = GROCERY_LIST.peek().clone();
    if list.is_read_only_future_schema() {
        return Err("Grocery list uses a newer schema version (read-only).".to_string());
    }
    let mut added = 0usize;
    for raw in items {
        let text = raw.trim().to_string();
        if text.is_empty() {
            continue;
        }
        list.items.push(GroceryItem {
            id: crate::utils::generate_option_id(),
            text,
            checked: false,
            recipe_coord: recipe_coord.clone(),
        });
        added += 1;
    }
    if added == 0 {
        return Ok(0);
    }
    list.updated_at = now_secs();
    if dioxus::core::Runtime::try_current().is_some() {
        *GROCERY_LIST.write() = list.clone();
    }
    save_encrypted_blob(
        KITCHEN_GROCERY_D_TAG,
        "nostrblue_kitchen_grocery_v1",
        "Encrypted kitchen grocery list",
        &list,
        generation,
    )
    .await?;
    Ok(added)
}

pub async fn toggle_grocery_item(id: &str) -> Result<(), String> {
    let generation = auth_store::session_generation();
    let _guard = GROCERY_LOCK.lock().await;
    ensure_grocery_hydrated_locked(generation).await?;

    let mut list = GROCERY_LIST.peek().clone();
    if list.is_read_only_future_schema() {
        return Err("Grocery list uses a newer schema version (read-only).".to_string());
    }
    if let Some(item) = list.items.iter_mut().find(|i| i.id == id) {
        item.checked = !item.checked;
    }
    list.updated_at = now_secs();
    if dioxus::core::Runtime::try_current().is_some() {
        *GROCERY_LIST.write() = list.clone();
    }
    save_encrypted_blob(
        KITCHEN_GROCERY_D_TAG,
        "nostrblue_kitchen_grocery_v1",
        "Encrypted kitchen grocery list",
        &list,
        generation,
    )
    .await
}

pub async fn remove_grocery_item(id: &str) -> Result<(), String> {
    let generation = auth_store::session_generation();
    let _guard = GROCERY_LOCK.lock().await;
    ensure_grocery_hydrated_locked(generation).await?;

    let mut list = GROCERY_LIST.peek().clone();
    if list.is_read_only_future_schema() {
        return Err("Grocery list uses a newer schema version (read-only).".to_string());
    }
    list.items.retain(|i| i.id != id);
    list.updated_at = now_secs();
    if dioxus::core::Runtime::try_current().is_some() {
        *GROCERY_LIST.write() = list.clone();
    }
    save_encrypted_blob(
        KITCHEN_GROCERY_D_TAG,
        "nostrblue_kitchen_grocery_v1",
        "Encrypted kitchen grocery list",
        &list,
        generation,
    )
    .await
}

pub async fn clear_checked_groceries() -> Result<(), String> {
    let generation = auth_store::session_generation();
    let _guard = GROCERY_LOCK.lock().await;
    ensure_grocery_hydrated_locked(generation).await?;

    let mut list = GROCERY_LIST.peek().clone();
    if list.is_read_only_future_schema() {
        return Err("Grocery list uses a newer schema version (read-only).".to_string());
    }
    list.items.retain(|i| !i.checked);
    list.updated_at = now_secs();
    if dioxus::core::Runtime::try_current().is_some() {
        *GROCERY_LIST.write() = list.clone();
    }
    save_encrypted_blob(
        KITCHEN_GROCERY_D_TAG,
        "nostrblue_kitchen_grocery_v1",
        "Encrypted kitchen grocery list",
        &list,
        generation,
    )
    .await
}

pub async fn add_pantry_item(name: String, quantity: Option<String>) -> Result<(), String> {
    let clean = name.trim().to_string();
    if clean.is_empty() {
        return Err("Item name cannot be empty".to_string());
    }
    let generation = auth_store::session_generation();
    let _guard = PANTRY_LOCK.lock().await;
    ensure_pantry_hydrated_locked(generation).await?;

    let mut pantry = PANTRY_INVENTORY.peek().clone();
    if pantry.is_read_only_future_schema() {
        return Err("Pantry uses a newer schema version (read-only).".to_string());
    }
    pantry.items.push(PantryItem {
        id: crate::utils::generate_option_id(),
        name: clean,
        quantity: quantity.filter(|q| !q.trim().is_empty()),
        category: None,
    });
    pantry.updated_at = now_secs();
    if dioxus::core::Runtime::try_current().is_some() {
        *PANTRY_INVENTORY.write() = pantry.clone();
    }
    save_encrypted_blob(
        KITCHEN_PANTRY_D_TAG,
        "nostrblue_kitchen_pantry_v1",
        "Encrypted kitchen pantry inventory",
        &pantry,
        generation,
    )
    .await
}

pub async fn remove_pantry_item(id: &str) -> Result<(), String> {
    let generation = auth_store::session_generation();
    let _guard = PANTRY_LOCK.lock().await;
    ensure_pantry_hydrated_locked(generation).await?;

    let mut pantry = PANTRY_INVENTORY.peek().clone();
    if pantry.is_read_only_future_schema() {
        return Err("Pantry uses a newer schema version (read-only).".to_string());
    }
    pantry.items.retain(|i| i.id != id);
    pantry.updated_at = now_secs();
    if dioxus::core::Runtime::try_current().is_some() {
        *PANTRY_INVENTORY.write() = pantry.clone();
    }
    save_encrypted_blob(
        KITCHEN_PANTRY_D_TAG,
        "nostrblue_kitchen_pantry_v1",
        "Encrypted kitchen pantry inventory",
        &pantry,
        generation,
    )
    .await
}

pub async fn add_meal_plan_slot(
    day: String,
    meal: String,
    title: String,
    recipe_naddr: Option<String>,
    recipe_coord: Option<String>,
) -> Result<(), String> {
    let clean_title = title.trim().to_string();
    if clean_title.is_empty() {
        return Err("Meal title cannot be empty".to_string());
    }
    let generation = auth_store::session_generation();
    let _guard = MEALPLAN_LOCK.lock().await;
    ensure_mealplan_hydrated_locked(generation).await?;

    let mut plan = MEAL_PLAN.peek().clone();
    if plan.is_read_only_future_schema() {
        return Err("Meal plan uses a newer schema version (read-only).".to_string());
    }
    plan.slots.push(MealPlanSlot {
        id: crate::utils::generate_option_id(),
        day,
        meal,
        title: clean_title,
        recipe_naddr,
        recipe_coord,
    });
    plan.updated_at = now_secs();
    if dioxus::core::Runtime::try_current().is_some() {
        *MEAL_PLAN.write() = plan.clone();
    }
    save_encrypted_blob(
        KITCHEN_MEALPLAN_D_TAG,
        "nostrblue_kitchen_mealplan_v1",
        "Encrypted kitchen meal plan",
        &plan,
        generation,
    )
    .await
}

pub async fn remove_meal_plan_slot(id: &str) -> Result<(), String> {
    let generation = auth_store::session_generation();
    let _guard = MEALPLAN_LOCK.lock().await;
    ensure_mealplan_hydrated_locked(generation).await?;

    let mut plan = MEAL_PLAN.peek().clone();
    if plan.is_read_only_future_schema() {
        return Err("Meal plan uses a newer schema version (read-only).".to_string());
    }
    plan.slots.retain(|s| s.id != id);
    plan.updated_at = now_secs();
    if dioxus::core::Runtime::try_current().is_some() {
        *MEAL_PLAN.write() = plan.clone();
    }
    save_encrypted_blob(
        KITCHEN_MEALPLAN_D_TAG,
        "nostrblue_kitchen_mealplan_v1",
        "Encrypted kitchen meal plan",
        &plan,
        generation,
    )
    .await
}

/// Optional BYOK AI Sous Chef / Importer / Nourish helper (playstore-safe: uses user's own configured provider).
#[cfg(feature = "ai_chat")]
pub async fn ask_sous_chef(system_prompt: &str, user_prompt: &str) -> Result<String, String> {
    use crate::services::ai_chat::{
        send_chat_message, ChatCompletionRequest, ChatMessage, ChatMessageContent, ChatRole,
    };
    use crate::stores::ai_provider_store;

    let state = ai_provider_store::load_provider_state()
        .await
        .unwrap_or_default();
    let providers = ai_provider_store::resolve_providers(&state);
    let provider = providers
        .iter()
        .find(|p| p.id == state.selected_provider_id && !p.requires_setup())
        .or_else(|| providers.iter().find(|p| !p.requires_setup()))
        .ok_or("Configure an AI provider key in Settings → AI first.")?;

    let model = provider
        .default_model
        .clone()
        .unwrap_or_else(|| "gpt-4o-mini".to_string());
    let req = ChatCompletionRequest::new(
        model,
        vec![
            ChatMessage {
                role: ChatRole::System,
                content: ChatMessageContent::Text(system_prompt.to_string()),
                tool_call_id: None,
                tool_calls: None,
            },
            ChatMessage {
                role: ChatRole::User,
                content: ChatMessageContent::Text(user_prompt.to_string()),
                tool_call_id: None,
                tool_calls: None,
            },
        ],
        None,
    );
    let resp = send_chat_message(provider, &req).await?;
    resp.choices
        .first()
        .and_then(|c| c.message.content.as_ref())
        .map(|content| match content {
            crate::services::ai_chat::AssistantContent::Text(t) => t.clone(),
            crate::services::ai_chat::AssistantContent::Parts(parts) => parts
                .iter()
                .filter_map(|p| match p {
                    crate::services::ai_chat::AssistantContentPart::Text { text } => {
                        Some(text.as_str())
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
        })
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "Empty Sous Chef response".to_string())
}
