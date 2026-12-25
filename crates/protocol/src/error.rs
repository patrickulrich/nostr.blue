//! Error handling utilities for consistent error logging across the codebase.
/// Log a fetch/async operation error with context.
///
/// Provides consistent error logging format for fetch operations, making it
/// easier to track down issues in the logs. Uses `log::warn` level.
///
/// # Arguments
/// * `context` - A description of what operation failed (e.g., "profile metadata", "citation data")
/// * `error` - The error that occurred (implements Display)
///
/// # Examples
/// ```ignore
/// match fetch_profile(&pubkey).await {
///     Ok(profile) => // handle success
///     Err(e) => log_fetch_error("profile metadata", e),
/// }
/// ```
pub fn log_fetch_error(context: &str, error: impl std::fmt::Display) {
    log::warn!("[fetch] Failed to fetch {}: {}", context, error);
}
