// Lazy Web Worker for Bitcoin Cash (`nostrblue-bch-wasm`) & Fulcrum WSS.
// Loaded on demand ONLY when a user opens `/bchwallet`, pays via BCH, or verifies BCH tips,
// keeping `nostrblue-bch` out of the main nostr.blue WASM bundle and off the UI thread.

const DB_NAME = 'nostrblue_bch_v1';
const STORE_NAME = 'vault';

let dbPromise = null;
let wasmModulePromise = null;

function openBchDb() {
  if (!dbPromise) {
    dbPromise = new Promise((resolve, reject) => {
      const req = self.indexedDB.open(DB_NAME, 1);
      req.onupgradeneeded = () => {
        const db = req.result;
        if (!db.objectStoreNames.contains(STORE_NAME)) {
          db.createObjectStore(STORE_NAME);
        }
      };
      req.onsuccess = () => resolve(req.result);
      req.onerror = () => {
        dbPromise = null;
        reject(req.error || new Error('Failed to open BCH IndexedDB'));
      };
    });
  }
  return dbPromise;
}

async function idbLoad(key) {
  const db = await openBchDb();
  return new Promise((resolve, reject) => {
    const tx = db.transaction(STORE_NAME, 'readonly');
    const req = tx.objectStore(STORE_NAME).get(key);
    req.onsuccess = () => resolve(typeof req.result === 'string' ? req.result : null);
    req.onerror = () => reject(req.error || new Error('BCH IDB read failed'));
  });
}

async function idbSave(key, b64) {
  const db = await openBchDb();
  return new Promise((resolve, reject) => {
    const tx = db.transaction(STORE_NAME, 'readwrite');
    tx.objectStore(STORE_NAME).put(b64, key);
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error || new Error('BCH IDB write failed'));
  });
}

async function idbDelete(key) {
  const db = await openBchDb();
  return new Promise((resolve, reject) => {
    const tx = db.transaction(STORE_NAME, 'readwrite');
    tx.objectStore(STORE_NAME).delete(key);
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error || new Error('BCH IDB delete failed'));
  });
}

async function idbDeletePrefix(basePrefix) {
  const db = await openBchDb();
  const keys = await new Promise((resolve, reject) => {
    const tx = db.transaction(STORE_NAME, 'readonly');
    const req = tx.objectStore(STORE_NAME).getAllKeys();
    req.onsuccess = () => resolve(Array.isArray(req.result) ? req.result : []);
    req.onerror = () => reject(req.error || new Error('BCH IDB getAllKeys failed'));
  });
  const scoped = `${basePrefix}_`;
  const matching = keys.filter((k) => typeof k === 'string' && (k === basePrefix || k.startsWith(scoped)));
  if (matching.length === 0) return;
  await new Promise((resolve, reject) => {
    const tx = db.transaction(STORE_NAME, 'readwrite');
    const store = tx.objectStore(STORE_NAME);
    for (const k of matching) {
      store.delete(k);
    }
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error || new Error('BCH IDB purge failed'));
  });
}

function emitEvent(eventJson) {
  self.postMessage({ type: 'event', eventJson });
}

async function resolveVersionSuffix() {
  try {
    const resp = await fetch('/bch-sdk/version.json', { cache: 'no-store' });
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

async function ensureBchWasmLoaded() {
  if (!wasmModulePromise) {
    wasmModulePromise = (async () => {
      const verSuffix = await resolveVersionSuffix();
      let mod;
      try {
        mod = await import(`/bch-sdk/nostrblue_bch_wasm.js${verSuffix}`);
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        throw new Error(
          `BCH WASM sidecar could not be loaded (run npm run bch-wasm:build): ${msg}`
        );
      }
      await mod.default(`/bch-sdk/nostrblue_bch_wasm_bg.wasm${verSuffix}`);
      mod.bch_wasm_init(emitEvent, idbLoad, idbSave, idbDelete, idbDeletePrefix);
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
        error: 'Missing or invalid payloadJson for BCH worker call',
      });
      return;
    }
    const mod = await ensureBchWasmLoaded();
    const result = await mod.bch_wasm_call(payloadJson);
    self.postMessage({ type: 'response', id, ok: true, result });
  } catch (err) {
    const msg =
      err instanceof Error ? err.message : typeof err === 'string' ? err : String(err);
    self.postMessage({ type: 'response', id, ok: false, error: msg });
  }
};
