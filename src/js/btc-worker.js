// Lazy Web Worker for Dual Bitcoin L1 (`nostrblue-btc-wasm`: BIP-84 Native SegWit v0 +
// NIP-BC BIP-341 Taproot + BIP-352 Silent Payments + Esplora REST).
// Loaded on demand ONLY when a user opens `/btcwallet`, sends on-chain BTC / Silent Payments,
// or verifies NIP-BC `kind:8333` on-chain zaps, keeping `nostrblue-btc` out of `main.wasm`
// and off the UI thread.

const DB_NAME = 'nostrblue_btc_v1';
const DB_VERSION = 1;
const STORE_NAME = 'vault';
const FETCH_TIMEOUT_MS = 20000;

let dbPromise = null;
let wasmModulePromise = null;

function openBtcDb() {
  if (!dbPromise) {
    dbPromise = new Promise((resolve, reject) => {
      const req = self.indexedDB.open(DB_NAME, DB_VERSION);
      req.onupgradeneeded = () => {
        const db = req.result;
        if (!db.objectStoreNames.contains(STORE_NAME)) {
          db.createObjectStore(STORE_NAME);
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
        reject(req.error || new Error('Failed to open BTC IndexedDB'));
      };
      req.onblocked = () => {
        dbPromise = null;
        reject(new Error('BTC IndexedDB open blocked by another connection'));
      };
    });
  }
  return dbPromise;
}

async function idbLoad(key) {
  const db = await openBtcDb();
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
    req.onerror = () => reject(req.error || new Error('BTC IDB read failed'));
    tx.oncomplete = () => resolve(result);
    tx.onerror = () => reject(tx.error || new Error('BTC IDB read failed'));
    tx.onabort = () => reject(tx.error || new Error('BTC IDB read aborted'));
  });
}

async function idbSave(key, b64) {
  const db = await openBtcDb();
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
    tx.onerror = () => reject(tx.error || new Error('BTC IDB write failed'));
    tx.onabort = () => reject(tx.error || new Error('BTC IDB write aborted'));
  });
}

async function idbDelete(key) {
  const db = await openBtcDb();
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
    tx.onerror = () => reject(tx.error || new Error('BTC IDB delete failed'));
    tx.onabort = () => reject(tx.error || new Error('BTC IDB delete aborted'));
  });
}

async function idbDeletePrefix(basePrefix) {
  const db = await openBtcDb();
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
    req.onerror = () => reject(req.error || new Error('BTC IDB getAllKeys failed'));
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error || new Error('BTC IDB purge failed'));
    tx.onabort = () => reject(tx.error || new Error('BTC IDB purge aborted'));
  });
}

async function esploraFetch(method, url, body) {
  try {
    const parsed = new URL(url);
    if (parsed.protocol !== 'https:' && parsed.protocol !== 'http:') {
      return JSON.stringify({
        ok: false,
        status: 0,
        text: '',
        error: `Unsupported Esplora URL scheme: ${parsed.protocol}`,
      });
    }
  } catch (err) {
    return JSON.stringify({
      ok: false,
      status: 0,
      text: '',
      error: `Invalid Esplora URL: ${err instanceof Error ? err.message : String(err)}`,
    });
  }

  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), FETCH_TIMEOUT_MS);
  try {
    const opts = {
      method,
      signal: controller.signal,
      credentials: 'omit',
      cache: 'no-store',
    };
    if (method === 'POST' && typeof body === 'string') {
      opts.headers = { 'Content-Type': 'text/plain' };
      opts.body = body;
    }
    const resp = await fetch(url, opts);
    const text = await resp.text();
    return JSON.stringify({
      ok: resp.ok,
      status: resp.status,
      text,
      error: null,
    });
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    return JSON.stringify({
      ok: false,
      status: 0,
      text: '',
      error: `Esplora ${method} request failed: ${msg}`,
    });
  } finally {
    clearTimeout(timer);
  }
}

function emitEvent(eventJson) {
  self.postMessage({ type: 'event', eventJson });
}

async function resolveVersionSuffix() {
  try {
    const resp = await fetch('/btc-sdk/version.json', { cache: 'no-store' });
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

async function ensureBtcWasmLoaded() {
  if (!wasmModulePromise) {
    wasmModulePromise = (async () => {
      const verSuffix = await resolveVersionSuffix();
      let mod;
      try {
        mod = await import(`/btc-sdk/nostrblue_btc_wasm.js${verSuffix}`);
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        throw new Error(
          `BTC WASM sidecar could not be loaded (run npm run btc-wasm:build): ${msg}`
        );
      }
      await mod.default(`/btc-sdk/nostrblue_btc_wasm_bg.wasm${verSuffix}`);
      mod.btc_wasm_init(
        emitEvent,
        idbLoad,
        idbSave,
        idbDelete,
        idbDeletePrefix,
        esploraFetch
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
  const { id, action, payloadJson } = event.data || {};
  if (!id) return;

  try {
    const mod = await ensureBtcWasmLoaded();
    if (action === 'warmup') {
      self.postMessage({ type: 'response', id, ok: true, result: 'ready' });
      return;
    }
    if (typeof payloadJson !== 'string' || payloadJson.length === 0) {
      self.postMessage({
        type: 'response',
        id,
        ok: false,
        error: 'Missing or invalid payloadJson for BTC worker call',
      });
      return;
    }
    const result = await mod.btc_wasm_call(payloadJson);
    self.postMessage({ type: 'response', id, ok: true, result });
  } catch (err) {
    const msg =
      err instanceof Error ? err.message : typeof err === 'string' ? err : String(err);
    self.postMessage({ type: 'response', id, ok: false, error: msg });
  }
};
