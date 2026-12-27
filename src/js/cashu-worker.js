// Lazy Web Worker for Cashu ecash (`nostrblue-cashu-wasm` / CDK 0.18.8 + IndexedDB).
// Loaded on demand ONLY when Cashu wallet functionality is initialized or invoked,
// keeping `cdk`, `cdk-common`, `cashu`, `ciborium`, and `lightning` out of the
// main Web WASM bundle.

let wasmModulePromise = null;

async function resolveVersionSuffix() {
  try {
    const resp = await fetch('/cashu-sdk/version.json', { cache: 'no-store' });
    if (resp.ok) {
      const meta = await resp.json();
      if (meta && typeof meta.hash === 'string' && /^[a-f0-9]{8,64}$/i.test(meta.hash)) {
        return `?v=${meta.hash}`;
      }
    }
  } catch {
    // Fall back cleanly to unversioned sidecar paths when version.json is absent.
  }
  return '';
}

async function ensureCashuWasmLoaded() {
  if (!wasmModulePromise) {
    wasmModulePromise = (async () => {
      const verSuffix = await resolveVersionSuffix();
      let mod;
      try {
        mod = await import(`/cashu-sdk/nostrblue_cashu_wasm.js${verSuffix}`);
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        throw new Error(
          `Cashu WASM sidecar could not be loaded (run npm run cashu-wasm:build): ${msg}`
        );
      }
      await mod.default(`/cashu-sdk/nostrblue_cashu_wasm_bg.wasm${verSuffix}`);
      mod.cashu_wasm_init();
      return mod;
    })().catch((err) => {
      wasmModulePromise = null;
      throw err;
    });
  }
  return wasmModulePromise;
}

self.onmessage = async (event) => {
  const { id, action, payloadJson } = event.data || {};
  if (!id) return;

  try {
    const mod = await ensureCashuWasmLoaded();
    if (action === 'warmup') {
      self.postMessage({ type: 'response', id, ok: true, result: 'ready' });
      return;
    }
    if (typeof payloadJson !== 'string' || payloadJson.length === 0) {
      self.postMessage({
        type: 'response',
        id,
        ok: false,
        error: 'Missing or invalid payloadJson for Cashu worker call',
      });
      return;
    }
    const result = await mod.cashu_wasm_call(payloadJson);
    self.postMessage({ type: 'response', id, ok: true, result });
  } catch (err) {
    const msg =
      err instanceof Error ? err.message : typeof err === 'string' ? err : String(err);
    self.postMessage({ type: 'response', id, ok: false, error: msg });
  }
};
