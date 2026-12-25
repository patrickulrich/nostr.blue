// Lazy Web Worker for SIP-0002 Scruple eCash Winterfell FRI STARK proving.
// Loaded on demand only when a user initiates a Scruple eCash swap/send/receive/melt.

let wasmModulePromise = null;

async function ensureProverLoaded() {
  if (!wasmModulePromise) {
    wasmModulePromise = (async () => {
      let mod;
      try {
        mod = await import('/scruple-prover/nostrblue_scruple_prover_wasm.js');
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        throw new Error(
          `Scruple STARK prover WASM asset could not be loaded (run npm run scruple-prover:build): ${msg}`
        );
      }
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
      if (typeof payloadJson !== 'string' || payloadJson.length === 0) {
        self.postMessage({
          id,
          ok: false,
          error: 'Missing or invalid payloadJson for prove_swap_melt',
        });
        return;
      }
      const result = prover.prove_swap_melt_json(payloadJson);
      self.postMessage({ id, ok: true, result });
    } else if (action === 'verify_swap_melt') {
      if (typeof payloadJson !== 'string' || typeof proofB64 !== 'string') {
        self.postMessage({
          id,
          ok: false,
          error: 'Missing payloadJson or proofB64 for verify_swap_melt',
        });
        return;
      }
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
