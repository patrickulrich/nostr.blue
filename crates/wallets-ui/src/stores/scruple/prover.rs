//! Platform Winterfell FRI STARK prover backend for SIP-0002 Scruple eCash:
//! - Desktop & FOSS Android (`feature = "scruple_native"`): offloads `NativeStarkProver::prove_sync`
//!   onto `tokio::task::spawn_blocking` so UI frames stay responsive.
//! - Web WASM (`target_arch = "wasm32"`): pre-warms the unified `/scruple-worker.js` sidecar,
//!   which executes Winterfell FRI STARK proving (`+simd128`) directly alongside the Scruple engine.

#[cfg(feature = "scruple_native")]
use async_trait::async_trait;
#[cfg(feature = "scruple_native")]
use nostrblue_scruple::{ScrupleError, ScrupleResult, StarkProveRequest, StarkProverBackend};

#[cfg(feature = "scruple_native")]
use super::operation_gate::set_proving_in_progress_with_detail;

/// Human-readable STARK trace-cliff progress label based on input count (`P3-1`).
pub fn trace_cliff_progress_label(input_count: usize) -> &'static str {
    match input_count {
        0 | 1 => "Proving STARK (16K trace rows · ~1–2s)…",
        2 => "Proving STARK (32K trace rows · ~2–4s)…",
        _ => "Proving STARK (65K trace rows · ~4–8s)…",
    }
}

/// Non-blocking pre-warm of the lazy Web Worker Scruple WASM sidecar (`P3-1`).
/// Call when mounting `/scruplewallet` or opening `ZapModal` on Scruple so the WASM
/// binary downloads and compiles before the user clicks Send. No-op on native builds.
pub fn warmup() {
    super::engine_client::warmup_worker();
}

/// Native in-process SIP-0002 Winterfell FRI STARK prover (`spawn_blocking` off the UI thread).
#[cfg(feature = "scruple_native")]
#[derive(Debug, Clone, Default)]
pub struct PlatformStarkProver;

#[cfg(feature = "scruple_native")]
struct ProvingIndicatorGuard;

#[cfg(feature = "scruple_native")]
impl ProvingIndicatorGuard {
    fn new(input_count: usize) -> Self {
        set_proving_in_progress_with_detail(
            true,
            Some(trace_cliff_progress_label(input_count).to_string()),
        );
        Self
    }
}

#[cfg(feature = "scruple_native")]
impl Drop for ProvingIndicatorGuard {
    fn drop(&mut self) {
        set_proving_in_progress_with_detail(false, None);
    }
}

#[cfg(feature = "scruple_native")]
#[async_trait(?Send)]
impl StarkProverBackend for PlatformStarkProver {
    async fn prove_swap_melt(&self, request: &StarkProveRequest) -> ScrupleResult<String> {
        let _indicator = ProvingIndicatorGuard::new(request.inputs.len());
        let req = request.clone();
        tokio::task::spawn_blocking(move || nostrblue_scruple::NativeStarkProver::prove_sync(&req))
            .await
            .map_err(|e| ScrupleError::Prover(format!("STARK proving thread panicked: {e}")))?
    }
}

#[cfg(test)]
mod tests {
    use super::trace_cliff_progress_label;

    #[test]
    fn trace_cliff_labels_reflect_input_count() {
        assert!(trace_cliff_progress_label(1).contains("16K"));
        assert!(trace_cliff_progress_label(2).contains("32K"));
        assert!(trace_cliff_progress_label(4).contains("65K"));
    }
}
