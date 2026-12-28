// Lazy Web Worker for Spark Bitcoin Layer-2 & Lightning (`breez-sdk-spark`).
// Loaded on demand ONLY when a user opens `/sparkwallet` or pays via the Spark rail,
// keeping the main nostr.blue WASM bundle lean and running Spark off the UI thread.

const DB_NAME = 'nostrblue_spark_v1';
const STORE_NAME = 'vault';

let dbPromise = null;
let wasmModulePromise = null;

function openSparkDb() {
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
        reject(req.error || new Error('Failed to open Spark IndexedDB'));
      };
    });
  }
  return dbPromise;
}

async function idbLoad(key) {
  const db = await openSparkDb();
  return new Promise((resolve, reject) => {
    const tx = db.transaction(STORE_NAME, 'readonly');
    const req = tx.objectStore(STORE_NAME).get(key);
    req.onsuccess = () => resolve(typeof req.result === 'string' ? req.result : null);
    req.onerror = () => reject(req.error || new Error('Spark IDB read failed'));
  });
}

async function idbSave(key, b64) {
  const db = await openSparkDb();
  return new Promise((resolve, reject) => {
    const tx = db.transaction(STORE_NAME, 'readwrite');
    tx.objectStore(STORE_NAME).put(b64, key);
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error || new Error('Spark IDB write failed'));
  });
}

async function idbDelete(key) {
  const db = await openSparkDb();
  return new Promise((resolve, reject) => {
    const tx = db.transaction(STORE_NAME, 'readwrite');
    tx.objectStore(STORE_NAME).delete(key);
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error || new Error('Spark IDB delete failed'));
  });
}

function emitEvent(eventJson) {
  self.postMessage({ type: 'event', eventJson });
}

async function resolveVersionSuffix() {
  try {
    const resp = await fetch('/spark-sdk/version.json', { cache: 'no-store' });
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

async function ensureSparkWasmLoaded() {
  if (!wasmModulePromise) {
    wasmModulePromise = (async () => {
      const verSuffix = await resolveVersionSuffix();
      let mod;
      try {
        mod = await import(`/spark-sdk/nostrblue_spark_wasm.js${verSuffix}`);
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        throw new Error(
          `Spark SDK WASM sidecar could not be loaded (run npm run spark-wasm:build): ${msg}`
        );
      }
      await mod.default(`/spark-sdk/nostrblue_spark_wasm_bg.wasm${verSuffix}`);
      mod.spark_wasm_init(emitEvent, idbLoad, idbSave, idbDelete);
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
        error: 'Missing or invalid payloadJson for Spark worker call',
      });
      return;
    }
    const mod = await ensureSparkWasmLoaded();
    const result = await mod.spark_wasm_call(payloadJson);
    self.postMessage({ type: 'response', id, ok: true, result });
  } catch (err) {
    const msg =
      err instanceof Error ? err.message : typeof err === 'string' ? err : String(err);
    self.postMessage({ type: 'response', id, ok: false, error: msg });
  }
};
