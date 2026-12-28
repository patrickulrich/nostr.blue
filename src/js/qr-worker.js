// Lazy Web Worker fallback for QR decoding via `rqrr` WASM on browsers that
// lack the native `BarcodeDetector` API (e.g. Firefox, desktop Safari).
// Loaded on demand ONLY when the user activates QR scanning on such browsers.

let wasmModulePromise = null;

async function resolveVersionSuffix() {
  try {
    const resp = await fetch('/qr-sdk/version.json', { cache: 'no-store' });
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

async function ensureQrWasmLoaded() {
  if (!wasmModulePromise) {
    wasmModulePromise = (async () => {
      const verSuffix = await resolveVersionSuffix();
      let mod;
      try {
        mod = await import(`/qr-sdk/nostrblue_qr_wasm.js${verSuffix}`);
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        throw new Error(
          `QR decoder WASM sidecar could not be loaded (run npm run qr-wasm:build): ${msg}`
        );
      }
      await mod.default(`/qr-sdk/nostrblue_qr_wasm_bg.wasm${verSuffix}`);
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
