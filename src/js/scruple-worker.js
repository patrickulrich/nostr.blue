// Unified lazy Web Worker for Scruple (`nostrblue-scruple-wasm`):
// SIP-0002 Post-Quantum eCash, Winterfell FRI STARK proving (+simd128),
// Scruple L1 On-Chain HD/Electrum/Multisig, and ML-DSA-65 observer verification.
// Loaded on demand ONLY when a user opens `/scruplewallet`, pays/tips via Scruple,
// or verifies Scruple tips — keeping all Scruple PQ crypto out of the main bundle.

const DB_NAME = 'nostrblue_scruple_v1';
const STORE_NAME = 'vault';
const BROADCAST_CHANNEL_NAME = 'nostrblue_scruple_vault_sync_v1';

let dbPromise = null;
let wasmModulePromise = null;
const tabKnownRevs = new Map();

function bakKey(key) {
  return `${key}__bak`;
}

function revKey(key) {
  return `${key}__rev`;
}

function sanitizeKey(key) {
  return String(key).replace(/[^A-Za-z0-9_-]/g, '_');
}

function openScrupleDb() {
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
        reject(req.error || new Error('Failed to open Scruple IndexedDB'));
      };
    });
  }
  return dbPromise;
}

function idbGetRaw(db, key) {
  return new Promise((resolve, reject) => {
    const tx = db.transaction(STORE_NAME, 'readonly');
    const req = tx.objectStore(STORE_NAME).get(key);
    req.onsuccess = () => resolve(typeof req.result === 'string' ? req.result : null);
    req.onerror = () => reject(req.error || new Error('Scruple IDB read failed'));
  });
}

function idbPutMany(db, entries) {
  return new Promise((resolve, reject) => {
    const tx = db.transaction(STORE_NAME, 'readwrite');
    const store = tx.objectStore(STORE_NAME);
    for (const [k, v] of entries) {
      store.put(v, k);
    }
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error || new Error('Scruple IDB write failed'));
  });
}

function broadcastVaultPing(key, rev) {
  try {
    if (typeof self.BroadcastChannel === 'function') {
      const ch = new self.BroadcastChannel(BROADCAST_CHANNEL_NAME);
      ch.postMessage(`${key}:${rev}`);
      ch.close();
    }
  } catch {
    // Non-fatal in private/restricted worker contexts.
  }
}

async function idbLoad(key) {
  const db = await openScrupleDb();
  const revStr = await idbGetRaw(db, revKey(key)).catch(() => null);
  if (revStr !== null) {
    const parsed = Number.parseInt(revStr, 10);
    if (Number.isFinite(parsed) && parsed >= 0) {
      tabKnownRevs.set(key, parsed);
    }
  }
  return idbGetRaw(db, key);
}

async function idbLoadBackup(key) {
  const db = await openScrupleDb();
  return idbGetRaw(db, bakKey(key));
}

async function idbSave(key, b64) {
  const db = await openScrupleDb();
  const bk = bakKey(key);
  const rk = revKey(key);
  const prevB64 = await idbGetRaw(db, key).catch(() => null);
  const prevRevStr = await idbGetRaw(db, rk).catch(() => null);
  const prevRev = prevRevStr ? Number.parseInt(prevRevStr, 10) || 0 : 0;
  const nextRev = prevRev + 1;
  const entries = prevB64 !== null
    ? [[key, b64], [bk, prevB64], [rk, String(nextRev)]]
    : [[key, b64], [rk, String(nextRev)]];
  await idbPutMany(db, entries);
  tabKnownRevs.set(key, nextRev);
  broadcastVaultPing(key, nextRev);
}

async function idbRepairPrimary(key, b64) {
  const db = await openScrupleDb();
  const rk = revKey(key);
  const prevRevStr = await idbGetRaw(db, rk).catch(() => null);
  const prevRev = prevRevStr ? Number.parseInt(prevRevStr, 10) || 0 : 0;
  const nextRev = prevRev + 1;
  await idbPutMany(db, [[key, b64], [rk, String(nextRev)]]);
  tabKnownRevs.set(key, nextRev);
}

async function idbDelete(key) {
  const db = await openScrupleDb();
  tabKnownRevs.delete(key);
  return new Promise((resolve, reject) => {
    const tx = db.transaction(STORE_NAME, 'readwrite');
    const store = tx.objectStore(STORE_NAME);
    store.delete(bakKey(key));
    store.delete(revKey(key));
    store.delete(key);
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error || new Error('Scruple IDB delete failed'));
  });
}

async function idbHasExternalRevBump(ownerPk) {
  try {
    const db = await openScrupleDb();
    for (const suffix of ['ecash', 'onchain']) {
      const key = sanitizeKey(`scruple_${suffix}_${ownerPk}`);
      const storedStr = await idbGetRaw(db, revKey(key)).catch(() => null);
      const storedRev = storedStr ? Number.parseInt(storedStr, 10) || 0 : 0;
      const localRev = tabKnownRevs.get(key) || 0;
      if (storedRev > localRev) {
        return true;
      }
    }
    return false;
  } catch {
    return false;
  }
}

function workerSleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

async function workerFetch(method, url, bodyJson, timeoutMs, maxBytes) {
  const controller = typeof AbortController === 'function' ? new AbortController() : null;
  let timer = null;
  if (controller && timeoutMs > 0) {
    timer = setTimeout(() => controller.abort(), timeoutMs);
  }
  try {
    const headers = {};
    if (bodyJson !== null && bodyJson !== undefined) {
      headers['Content-Type'] = 'application/json';
    }
    const resp = await fetch(url, {
      method,
      headers,
      body: bodyJson !== null && bodyJson !== undefined ? bodyJson : undefined,
      mode: 'cors',
      credentials: 'omit',
      redirect: 'error',
      signal: controller ? controller.signal : undefined,
    });
    const retryAfter = resp.headers.get('retry-after');
    let bodyBytes;
    if (resp.body && typeof resp.body.getReader === 'function') {
      const reader = resp.body.getReader();
      const chunks = [];
      let total = 0;
      while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        if (value) {
          total += value.byteLength;
          if (total > maxBytes) {
            try { await reader.cancel(); } catch {}
            throw new Error(`HTTP response exceeded ${maxBytes} byte cap`);
          }
          chunks.push(value);
        }
      }
      bodyBytes = new Uint8Array(total);
      let offset = 0;
      for (const c of chunks) {
        bodyBytes.set(c, offset);
        offset += c.byteLength;
      }
    } else {
      const buf = await resp.arrayBuffer();
      if (buf.byteLength > maxBytes) {
        throw new Error(`HTTP response exceeded ${maxBytes} byte cap`);
      }
      bodyBytes = new Uint8Array(buf);
    }
    return {
      status: resp.status,
      retryAfter: retryAfter || null,
      bodyBytes,
    };
  } catch (err) {
    if (err && err.name === 'AbortError') {
      throw new Error('Request timeout');
    }
    throw err;
  } finally {
    if (timer !== null) {
      clearTimeout(timer);
    }
  }
}

function emitEvent(eventJson) {
  self.postMessage({ type: 'event', eventJson });
}

async function resolveVersionSuffix() {
  try {
    const resp = await fetch('/scruple-sdk/version.json', { cache: 'no-store' });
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

async function ensureScrupleWasmLoaded() {
  if (!wasmModulePromise) {
    wasmModulePromise = (async () => {
      const verSuffix = await resolveVersionSuffix();
      let mod;
      try {
        mod = await import(`/scruple-sdk/nostrblue_scruple_wasm.js${verSuffix}`);
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        throw new Error(
          `Scruple WASM sidecar could not be loaded (run npm run scruple-wasm:build): ${msg}`
        );
      }
      await mod.default(`/scruple-sdk/nostrblue_scruple_wasm_bg.wasm${verSuffix}`);
      mod.scruple_wasm_init(
        emitEvent,
        workerFetch,
        workerSleep,
        idbLoad,
        idbLoadBackup,
        idbSave,
        idbRepairPrimary,
        idbDelete,
        idbHasExternalRevBump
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
    const mod = await ensureScrupleWasmLoaded();
    if (action === 'warmup') {
      self.postMessage({ type: 'response', id, ok: true, result: 'ready' });
      return;
    }
    if (typeof payloadJson !== 'string' || payloadJson.length === 0) {
      self.postMessage({
        type: 'response',
        id,
        ok: false,
        error: 'Missing or invalid payloadJson for Scruple worker call',
      });
      return;
    }
    const result = await mod.scruple_wasm_call(payloadJson);
    self.postMessage({ type: 'response', id, ok: true, result });
  } catch (err) {
    const msg =
      err instanceof Error ? err.message : typeof err === 'string' ? err : String(err);
    self.postMessage({ type: 'response', id, ok: false, error: msg });
  }
};
