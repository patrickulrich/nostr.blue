//! Shared per-container map bridge for the hub and embedded views.
use std::sync::atomic::AtomicU64;
mod engine;
pub use engine::*;
pub use nostrblue_protocol::places::Point;

static MAP_INSTANCE_COUNTER: AtomicU64 = AtomicU64::new(0);
