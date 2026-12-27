// Lazy Web Worker for Marmot OpenMLS encrypted group messaging (`nostrblue-marmot-wasm`).
// Loaded on demand ONLY when a user interacts with MLS groups or receives kind 444/445 events,
// keeping OpenMLS/HPKE/k256 completely out of the main nostr.blue WASM bundle.

let wasmModulePromise = null;

async function resolveVersionSuffix() {
  try {
    const resp = await fetch('/marmot-sdk/version.json', { cache: 'no-store' });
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

async function ensureMarmotWasmLoaded() {
  if (!wasmModulePromise) {
    wasmModulePromise = (async () => {
      const verSuffix = await resolveVersionSuffix();
      let mod;
      try {
        mod = await import(`/marmot-sdk/nostrblue_marmot_wasm.js${verSuffix}`);
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        throw new Error(
          `Marmot MLS WASM sidecar could not be loaded (run npm run marmot-wasm:build): ${msg}`
        );
      }
      await mod.default(`/marmot-sdk/nostrblue_marmot_wasm_bg.wasm${verSuffix}`);
      mod.marmot_wasm_init();
      return mod;
    })().catch((err) => {
      wasmModulePromise = null;
      throw err;
    });
  }
  return wasmModulePromise;
}

self.onmessage = async (event) => {
  const { id, payloadJson } = event.data || {};
  if (!id) return;

  try {
    if (typeof payloadJson !== 'string' || payloadJson.length === 0) {
      self.postMessage({
        type: 'response',
        id,
        ok: false,
        error: 'Missing or invalid payloadJson for Marmot worker call',
      });
      return;
    }
    const mod = await ensureMarmotWasmLoaded();
    const result = mod.marmot_wasm_call(payloadJson);
    self.postMessage({ type: 'response', id, ok: true, result });
  } catch (err) {
    const msg =
      err instanceof Error ? err.message : typeof err === 'string' ? err : String(err);
    self.postMessage({ type: 'response', id, ok: false, error: msg });
  }
};
