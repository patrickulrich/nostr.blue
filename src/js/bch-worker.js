// Lazy Web Worker for Bitcoin Cash (`nostrblue-bch-wasm`) & Fulcrum WSS.
// Loaded on demand ONLY when a user opens `/bchwallet`, pays via BCH, or verifies BCH tips,
// keeping `nostrblue-bch` out of the main nostr.blue WASM bundle and off the UI thread.

const DB_NAME = 'nostrblue_bch_v1';
const DB_VERSION = 2;
const STORE_NAME = 'vault';
const HEADERS_STORE_NAME = 'headers';

let dbPromise = null;
let wasmModulePromise = null;

function openBchDb() {
  if (!dbPromise) {
    dbPromise = new Promise((resolve, reject) => {
      const req = self.indexedDB.open(DB_NAME, DB_VERSION);
      req.onupgradeneeded = () => {
        const db = req.result;
        if (!db.objectStoreNames.contains(STORE_NAME)) {
          db.createObjectStore(STORE_NAME);
        }
        if (!db.objectStoreNames.contains(HEADERS_STORE_NAME)) {
          db.createObjectStore(HEADERS_STORE_NAME);
        }
      };
      req.onsuccess = () => {
        const db = req.result;
        db.onversionchange = () => {
          try { db.close(); } catch {}
          dbPromise = null;
        };
        db.onclose = () => {
          dbPromise = null;
        };
        resolve(db);
      };
      req.onerror = () => {
        dbPromise = null;
        reject(req.error || new Error('Failed to open BCH IndexedDB'));
      };
      req.onblocked = () => {
        dbPromise = null;
        reject(new Error('BCH IndexedDB open blocked by another connection'));
      };
    });
  }
  return dbPromise;
}

async function idbLoad(key) {
  const db = await openBchDb();
  return new Promise((resolve, reject) => {
    let tx;
    try {
      tx = db.transaction(STORE_NAME, 'readonly');
    } catch (err) {
      dbPromise = null;
      reject(err);
      return;
    }
    const req = tx.objectStore(STORE_NAME).get(key);
    let result = null;
    req.onsuccess = () => {
      result = typeof req.result === 'string' ? req.result : null;
    };
    req.onerror = () => reject(req.error || new Error('BCH IDB read failed'));
    tx.oncomplete = () => resolve(result);
    tx.onerror = () => reject(tx.error || new Error('BCH IDB read failed'));
    tx.onabort = () => reject(tx.error || new Error('BCH IDB read aborted'));
  });
}

async function idbSave(key, b64) {
  const db = await openBchDb();
  return new Promise((resolve, reject) => {
    let tx;
    try {
      tx = db.transaction(STORE_NAME, 'readwrite');
    } catch (err) {
      dbPromise = null;
      reject(err);
      return;
    }
    tx.objectStore(STORE_NAME).put(b64, key);
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error || new Error('BCH IDB write failed'));
    tx.onabort = () => reject(tx.error || new Error('BCH IDB write aborted'));
  });
}

async function idbDelete(key) {
  const db = await openBchDb();
  return new Promise((resolve, reject) => {
    let tx;
    try {
      tx = db.transaction(STORE_NAME, 'readwrite');
    } catch (err) {
      dbPromise = null;
      reject(err);
      return;
    }
    tx.objectStore(STORE_NAME).delete(key);
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error || new Error('BCH IDB delete failed'));
    tx.onabort = () => reject(tx.error || new Error('BCH IDB delete aborted'));
  });
}

async function idbDeletePrefix(basePrefix) {
  const db = await openBchDb();
  const scoped = `${basePrefix}_`;
  await new Promise((resolve, reject) => {
    let tx;
    try {
      tx = db.transaction(STORE_NAME, 'readwrite');
    } catch (err) {
      dbPromise = null;
      reject(err);
      return;
    }
    const store = tx.objectStore(STORE_NAME);
    const req = store.getAllKeys();
    req.onsuccess = () => {
      const keys = Array.isArray(req.result) ? req.result : [];
      for (const k of keys) {
        if (typeof k === 'string' && (k === basePrefix || k.startsWith(scoped))) {
          store.delete(k);
        }
      }
    };
    req.onerror = () => reject(req.error || new Error('BCH IDB getAllKeys failed'));
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error || new Error('BCH IDB purge failed'));
    tx.onabort = () => reject(tx.error || new Error('BCH IDB purge aborted'));
  });
}

async function idbHeadersLoad(key) {
  const db = await openBchDb();
  return new Promise((resolve, reject) => {
    let tx;
    try {
      tx = db.transaction(HEADERS_STORE_NAME, 'readonly');
    } catch (err) {
      dbPromise = null;
      reject(err);
      return;
    }
    const req = tx.objectStore(HEADERS_STORE_NAME).get(key);
    let result = null;
    req.onsuccess = () => {
      const val = req.result;
      if (val instanceof Uint8Array) {
        result = val;
      } else if (val instanceof ArrayBuffer) {
        result = new Uint8Array(val);
      } else {
        result = null;
      }
    };
    req.onerror = () => reject(req.error || new Error('BCH IDB headers read failed'));
    tx.oncomplete = () => resolve(result);
    tx.onerror = () => reject(tx.error || new Error('BCH IDB headers read failed'));
    tx.onabort = () => reject(tx.error || new Error('BCH IDB headers read aborted'));
  });
}

async function idbHeadersSave(key, bytes) {
  const db = await openBchDb();
  // Clone out of WASM linear memory view before committing to IndexedDB.
  const copy = bytes instanceof Uint8Array ? new Uint8Array(bytes) : new Uint8Array(bytes || 0);
  return new Promise((resolve, reject) => {
    let tx;
    try {
      tx = db.transaction(HEADERS_STORE_NAME, 'readwrite');
    } catch (err) {
      dbPromise = null;
      reject(err);
      return;
    }
    tx.objectStore(HEADERS_STORE_NAME).put(copy, key);
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error || new Error('BCH IDB headers write failed'));
    tx.onabort = () => reject(tx.error || new Error('BCH IDB headers write aborted'));
  });
}

async function idbHeadersDelete(key) {
  const db = await openBchDb();
  return new Promise((resolve, reject) => {
    let tx;
    try {
      tx = db.transaction(HEADERS_STORE_NAME, 'readwrite');
    } catch (err) {
      dbPromise = null;
      reject(err);
      return;
    }
    tx.objectStore(HEADERS_STORE_NAME).delete(key);
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error || new Error('BCH IDB headers delete failed'));
    tx.onabort = () => reject(tx.error || new Error('BCH IDB headers delete aborted'));
  });
}

async function idbHeadersClearPrefix(prefix) {
  const db = await openBchDb();
  const pfx = typeof prefix === 'string' ? prefix : '';
  await new Promise((resolve, reject) => {
    let tx;
    try {
      tx = db.transaction(HEADERS_STORE_NAME, 'readwrite');
    } catch (err) {
      dbPromise = null;
      reject(err);
      return;
    }
    const store = tx.objectStore(HEADERS_STORE_NAME);
    const req = store.getAllKeys();
    req.onsuccess = () => {
      const keys = Array.isArray(req.result) ? req.result : [];
      for (const k of keys) {
        if (typeof k === 'string' && (pfx.length === 0 || k.startsWith(pfx))) {
          store.delete(k);
        }
      }
    };
    req.onerror = () => reject(req.error || new Error('BCH IDB headers getAllKeys failed'));
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error || new Error('BCH IDB headers purge failed'));
    tx.onabort = () => reject(tx.error || new Error('BCH IDB headers purge aborted'));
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
      mod.bch_wasm_init(
        emitEvent,
        idbLoad,
        idbSave,
        idbDelete,
        idbDeletePrefix,
        idbHeadersLoad,
        idbHeadersSave,
        idbHeadersDelete,
        idbHeadersClearPrefix
      );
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
