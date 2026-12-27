// Lazy Web Worker fallback for QR decoding via `rqrr` WASM on browsers that
// lack the native `BarcodeDetector` API (e.g. Firefox, desktop Safari).
// Loaded on demand ONLY when the user activates QR scanning on such browsers.

let wasmModulePromise = null;

async function ensureQrWasmLoaded() {
  if (!wasmModulePromise) {
    wasmModulePromise = (async () => {
      let mod;
      try {
        mod = await import('/qr-sdk/nostrblue_qr_wasm.js');
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        throw new Error(
          `QR decoder WASM sidecar could not be loaded (run npm run qr-wasm:build): ${msg}`
        );
      }
      await mod.default('/qr-sdk/nostrblue_qr_wasm_bg.wasm');
      return mod;
    })().catch((err) => {
      wasmModulePromise = null;
      throw err;
    });
  }
  return wasmModulePromise;
}

self.onmessage = async (event) => {
  const { id, width, height, luma } = event.data || {};
  if (!id) return;
  try {
    if (!Number.isInteger(width) || !Number.isInteger(height) || !(luma instanceof Uint8Array)) {
      self.postMessage({ id, ok: false, error: 'Invalid QR decode payload' });
      return;
    }
    const mod = await ensureQrWasmLoaded();
    const decoded = mod.decode_qr_luma(width >>> 0, height >>> 0, luma);
    self.postMessage({ id, ok: true, decoded: decoded ?? null });
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    self.postMessage({ id, ok: false, error: msg });
  }
};
