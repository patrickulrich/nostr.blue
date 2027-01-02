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
const activeVaultKeys = { ecash: null, onchain: null };

function isLiveVaultKeyForOwner(key, suffix, ownerPk) {
  if (typeof key !== 'string' || !ownerPk) return false;
  const stagePrefix = sanitizeKey(`scruple_${suffix}_restore_stage_`);
  if (key.startsWith(stagePrefix)) return false;
  const base = sanitizeKey(`scruple_${suffix}_${ownerPk}`);
  return key === base || key.startsWith(`${base}_`);
}

function recordActiveVaultKey(key) {
  if (typeof key !== 'string') return;
  if (
    key.startsWith('scruple_ecash_') &&
    !key.startsWith('scruple_ecash_restore_stage_')
  ) {
    activeVaultKeys.ecash = key;
  } else if (
    key.startsWith('scruple_onchain_') &&
    !key.startsWith('scruple_onchain_restore_stage_')
  ) {
    activeVaultKeys.onchain = key;
  }
}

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
        reject(req.error || new Error('Failed to open Scruple IndexedDB'));
      };
      req.onblocked = () => {
        dbPromise = null;
        reject(new Error('Scruple IndexedDB open blocked by another connection'));
      };
    });
  }
  return dbPromise;
}

function idbGetRaw(db, key) {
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
    req.onerror = () => reject(req.error || new Error('Scruple IDB read failed'));
    tx.oncomplete = () => resolve(result);
    tx.onerror = () => reject(tx.error || new Error('Scruple IDB read failed'));
    tx.onabort = () => reject(tx.error || new Error('Scruple IDB read aborted'));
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
  const rk = revKey(key);
  const { payload, revStr } = await new Promise((resolve, reject) => {
    let tx;
    try {
      tx = db.transaction(STORE_NAME, 'readonly');
    } catch (err) {
      dbPromise = null;
      reject(err);
      return;
    }
    const store = tx.objectStore(STORE_NAME);
    let payloadVal = null;
    let revVal = null;
    const reqPayload = store.get(key);
    reqPayload.onsuccess = () => {
      payloadVal = typeof reqPayload.result === 'string' ? reqPayload.result : null;
    };
    reqPayload.onerror = () => reject(reqPayload.error || new Error('Scruple IDB load failed'));
    const reqRev = store.get(rk);
    reqRev.onsuccess = () => {
      revVal = typeof reqRev.result === 'string' ? reqRev.result : null;
    };
    reqRev.onerror = () => reject(reqRev.error || new Error('Scruple IDB rev read failed'));
    tx.oncomplete = () => resolve({ payload: payloadVal, revStr: revVal });
    tx.onerror = () => reject(tx.error || new Error('Scruple IDB load failed'));
    tx.onabort = () => reject(tx.error || new Error('Scruple IDB load aborted'));
  });
  if (revStr !== null) {
    const parsed = Number.parseInt(revStr, 10);
    if (Number.isFinite(parsed) && parsed >= 0) {
      tabKnownRevs.set(key, parsed);
    }
  } else if (!tabKnownRevs.has(key)) {
    tabKnownRevs.set(key, 0);
  }
  recordActiveVaultKey(key);
  return payload;
}

async function idbLoadBackup(key) {
  const db = await openScrupleDb();
  return idbGetRaw(db, bakKey(key));
}

async function idbSave(key, b64) {
  const db = await openScrupleDb();
  const bk = bakKey(key);
  const rk = revKey(key);
  const nextRev = await new Promise((resolve, reject) => {
    let tx;
    try {
      tx = db.transaction(STORE_NAME, 'readwrite');
    } catch (err) {
      dbPromise = null;
      reject(err);
      return;
    }
    const store = tx.objectStore(STORE_NAME);
    let prevB64 = null;
    let prevRevStr = null;
    let gotPrimary = false;
    let gotRev = false;
    let computedRev = 1;
    let aborted = false;

    const maybeWrite = () => {
      if (!gotPrimary || !gotRev || aborted) return;
      const prevRev = prevRevStr ? Number.parseInt(prevRevStr, 10) || 0 : 0;
      const expectedRev = tabKnownRevs.has(key) ? tabKnownRevs.get(key) : 0;
      if (prevRev > expectedRev) {
        aborted = true;
        try {
          tx.abort();
        } catch {}
        reject(
          new Error(
            `STALE_REVISION: IndexedDB vault "${key}" advanced from rev ${expectedRev} to ${prevRev} in another tab`
          )
        );
        return;
      }
      computedRev = prevRev + 1;
      if (prevB64 !== null) {
        store.put(prevB64, bk);
      }
      store.put(b64, key);
      store.put(String(computedRev), rk);
    };

    const reqPrimary = store.get(key);
    reqPrimary.onsuccess = () => {
      prevB64 = typeof reqPrimary.result === 'string' ? reqPrimary.result : null;
      gotPrimary = true;
      maybeWrite();
    };
    reqPrimary.onerror = () => {
      if (!aborted) reject(reqPrimary.error || new Error('Scruple IDB read primary failed'));
    };

    const reqRev = store.get(rk);
    reqRev.onsuccess = () => {
      prevRevStr = typeof reqRev.result === 'string' ? reqRev.result : null;
      gotRev = true;
      maybeWrite();
    };
    reqRev.onerror = () => {
      if (!aborted) reject(reqRev.error || new Error('Scruple IDB read rev failed'));
    };

    tx.oncomplete = () => resolve(computedRev);
    tx.onerror = () => {
      if (!aborted) reject(tx.error || new Error('Scruple IDB write failed'));
    };
    tx.onabort = () => {
      if (!aborted) reject(tx.error || new Error('Scruple IDB write aborted'));
    };
  });
  tabKnownRevs.set(key, nextRev);
  broadcastVaultPing(key, nextRev);
}

async function idbRepairPrimary(key, b64) {
  const db = await openScrupleDb();
  const rk = revKey(key);
  const nextRev = await new Promise((resolve, reject) => {
    let tx;
    try {
      tx = db.transaction(STORE_NAME, 'readwrite');
    } catch (err) {
      dbPromise = null;
      reject(err);
      return;
    }
    const store = tx.objectStore(STORE_NAME);
    let computedRev = 1;
    const reqRev = store.get(rk);
    reqRev.onsuccess = () => {
      const prevRevStr = typeof reqRev.result === 'string' ? reqRev.result : null;
      const prevRev = prevRevStr ? Number.parseInt(prevRevStr, 10) || 0 : 0;
      computedRev = prevRev + 1;
      store.put(b64, key);
      store.put(String(computedRev), rk);
    };
    reqRev.onerror = () => reject(reqRev.error || new Error('Scruple IDB repair read failed'));
    tx.oncomplete = () => resolve(computedRev);
    tx.onerror = () => reject(tx.error || new Error('Scruple IDB repair failed'));
    tx.onabort = () => reject(tx.error || new Error('Scruple IDB repair aborted'));
  });
  tabKnownRevs.set(key, nextRev);
  broadcastVaultPing(key, nextRev);
}

async function idbPromoteStaged(ecashLiveKey, ecashStageKey, onchainLiveKey, onchainStageKey) {
  const db = await openScrupleDb();
  const { nextEcashRev, nextOnchainRev } = await new Promise((resolve, reject) => {
    let tx;
    try {
      tx = db.transaction(STORE_NAME, 'readwrite');
    } catch (err) {
      dbPromise = null;
      reject(err);
      return;
    }
    const store = tx.objectStore(STORE_NAME);
    const ecashBak = bakKey(ecashLiveKey);
    const ecashRevK = revKey(ecashLiveKey);
    const onchainBak = bakKey(onchainLiveKey);
    const onchainRevK = revKey(onchainLiveKey);

    let ecashStageB64 = null;
    let onchainStageB64 = null;
    let prevEcashLive = null;
    let prevOnchainLive = null;
    let prevEcashRevStr = null;
    let prevOnchainRevStr = null;
    let remaining = 6;
    let computedEcashRev = 1;
    let computedOnchainRev = 1;
    let aborted = false;

    const failTx = (err) => {
      if (aborted) return;
      aborted = true;
      try { tx.abort(); } catch {}
      reject(err);
    };

    const onReadDone = () => {
      remaining -= 1;
      if (remaining > 0 || aborted) return;
      if (ecashStageB64 === null) {
        failTx(new Error('Staged eCash restore blob missing'));
        return;
      }
      if (onchainStageB64 === null) {
        failTx(new Error('Staged L1 restore blob missing'));
        return;
      }
      const prevEcashRev = prevEcashRevStr ? Number.parseInt(prevEcashRevStr, 10) || 0 : 0;
      const prevOnchainRev = prevOnchainRevStr ? Number.parseInt(prevOnchainRevStr, 10) || 0 : 0;
      computedEcashRev = prevEcashRev + 1;
      computedOnchainRev = prevOnchainRev + 1;

      if (prevEcashLive !== null) {
        store.put(prevEcashLive, ecashBak);
      }
      if (prevOnchainLive !== null) {
        store.put(prevOnchainLive, onchainBak);
      }
      store.put(ecashStageB64, ecashLiveKey);
      store.put(String(computedEcashRev), ecashRevK);
      store.put(onchainStageB64, onchainLiveKey);
      store.put(String(computedOnchainRev), onchainRevK);

      store.delete(ecashStageKey);
      store.delete(bakKey(ecashStageKey));
      store.delete(revKey(ecashStageKey));
      store.delete(onchainStageKey);
      store.delete(bakKey(onchainStageKey));
      store.delete(revKey(onchainStageKey));
    };

    const readOne = (k, assign) => {
      const r = store.get(k);
      r.onsuccess = () => {
        assign(typeof r.result === 'string' ? r.result : null);
        onReadDone();
      };
      r.onerror = () => failTx(r.error || new Error(`Scruple IDB promote read failed (${k})`));
    };

    readOne(ecashStageKey, (v) => { ecashStageB64 = v; });
    readOne(onchainStageKey, (v) => { onchainStageB64 = v; });
    readOne(ecashLiveKey, (v) => { prevEcashLive = v; });
    readOne(onchainLiveKey, (v) => { prevOnchainLive = v; });
    readOne(ecashRevK, (v) => { prevEcashRevStr = v; });
    readOne(onchainRevK, (v) => { prevOnchainRevStr = v; });

    tx.oncomplete = () => resolve({
      nextEcashRev: computedEcashRev,
      nextOnchainRev: computedOnchainRev,
    });
    tx.onerror = () => {
      if (!aborted) reject(tx.error || new Error('Scruple IDB atomic promote failed'));
    };
    tx.onabort = () => {
      if (!aborted) reject(tx.error || new Error('Scruple IDB atomic promote aborted'));
    };
  });

  tabKnownRevs.delete(ecashStageKey);
  tabKnownRevs.delete(onchainStageKey);
  tabKnownRevs.set(ecashLiveKey, nextEcashRev);
  tabKnownRevs.set(onchainLiveKey, nextOnchainRev);
  broadcastVaultPing(ecashLiveKey, nextEcashRev);
  broadcastVaultPing(onchainLiveKey, nextOnchainRev);
}

async function idbDelete(key) {
  const db = await openScrupleDb();
  tabKnownRevs.delete(key);
  return new Promise((resolve, reject) => {
    let tx;
    try {
      tx = db.transaction(STORE_NAME, 'readwrite');
    } catch (err) {
      dbPromise = null;
      reject(err);
      return;
    }
    const store = tx.objectStore(STORE_NAME);
    store.delete(bakKey(key));
    store.delete(revKey(key));
    store.delete(key);
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error || new Error('Scruple IDB delete failed'));
    tx.onabort = () => reject(tx.error || new Error('Scruple IDB delete aborted'));
  });
}

async function idbHasExternalRevBump(ownerPk) {
  try {
    const db = await openScrupleDb();
    for (const suffix of ['ecash', 'onchain']) {
      const tracked = activeVaultKeys[suffix];
      const key = isLiveVaultKeyForOwner(tracked, suffix, ownerPk)
        ? tracked
        : sanitizeKey(`scruple_${suffix}_${ownerPk}`);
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
        idbHasExternalRevBump,
        idbPromoteStaged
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
    let reqOp = null;
    try {
      const parsedReq = JSON.parse(payloadJson);
      reqOp = parsedReq && typeof parsedReq.op === 'string' ? parsedReq.op : null;
    } catch {
      reqOp = null;
    }
    const prevActiveKeys = { ...activeVaultKeys };
    let result;
    try {
      result = await mod.scruple_wasm_call(payloadJson);
    } catch (callErr) {
      if (reqOp === 'init') {
        activeVaultKeys.ecash = prevActiveKeys.ecash;
        activeVaultKeys.onchain = prevActiveKeys.onchain;
      }
      throw callErr;
    }
    if (reqOp === 'shutdown') {
      activeVaultKeys.ecash = null;
      activeVaultKeys.onchain = null;
    } else if (reqOp === 'init') {
      try {
        const outcome = JSON.parse(result);
        if (!outcome || outcome.status !== 'ok') {
          activeVaultKeys.ecash = prevActiveKeys.ecash;
          activeVaultKeys.onchain = prevActiveKeys.onchain;
        }
      } catch {
        activeVaultKeys.ecash = prevActiveKeys.ecash;
        activeVaultKeys.onchain = prevActiveKeys.onchain;
      }
    }
    self.postMessage({ type: 'response', id, ok: true, result });
  } catch (err) {
    const msg =
      err instanceof Error ? err.message : typeof err === 'string' ? err : String(err);
    self.postMessage({ type: 'response', id, ok: false, error: msg });
  }
};
