// Lazy Web Worker for SIP-0002 Scruple eCash Winterfell FRI STARK proving.
// Loaded on demand only when a user initiates a Scruple eCash swap/send/receive/melt.

let wasmModulePromise = null;

async function ensureProverLoaded() {
  if (!wasmModulePromise) {
    wasmModulePromise = (async () => {
      const mod = await import('/scruple-prover/nostrblue_scruple_prover_wasm.js');
      await mod.default('/scruple-prover/nostrblue_scruple_prover_wasm_bg.wasm');
      return mod;
    })().catch((err) => {
      wasmModulePromise = null;
      throw err;
    });
  }
  return wasmModulePromise;
}

self.onmessage = async (event) => {
  const { id, action, payloadJson, proofB64 } = event.data || {};
  if (!id) return;

  try {
    const prover = await ensureProverLoaded();
    if (action === 'prove_swap_melt') {
      const result = prover.prove_swap_melt_json(payloadJson);
      self.postMessage({ id, ok: true, result });
    } else if (action === 'verify_swap_melt') {
      const result = prover.verify_swap_melt_json(payloadJson, proofB64);
      self.postMessage({ id, ok: true, result });
    } else if (action === 'warmup') {
      self.postMessage({ id, ok: true, result: 'ready' });
    } else {
      self.postMessage({ id, ok: false, error: `Unknown prover action: ${String(action)}` });
    }
  } catch (err) {
    self.postMessage({
      id,
      ok: false,
      error: err instanceof Error ? err.message : String(err),
    });
  }
};
