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

function isFatalWasmError(err, msg) {
  if (
    err instanceof WebAssembly.RuntimeError ||
    err instanceof WebAssembly.LinkError ||
    err instanceof WebAssembly.CompileError
  ) {
    return true;
  }
  return /already mutably borrowed|unreachable|memory access out of bounds|session poisoned/i.test(
    msg
  );
}

self.onmessage = async (event) => {
  const { id, action, args, payloadJson } = event.data || {};
  if (!id) return;

  try {
    const mod = await ensureMarmotWasmLoaded();
    let result;
    switch (action) {
      case 'push_v2_derive_server_key_id':
        result = mod.marmot_push_v2_derive_server_key_id(String(args?.serverKemPkHex ?? ''));
        break;
      case 'push_v2_encrypt_token':
        result = mod.marmot_push_v2_encrypt_token(
          String(args?.platform ?? ''),
          String(args?.tokenUtf8 ?? ''),
          String(args?.serverConfigJson ?? '')
        );
        break;
      case 'push_v2_build_trigger_gift_wraps':
        result = mod.marmot_push_v2_build_trigger_gift_wraps(
          String(args?.serverPubkeyHex ?? ''),
          String(args?.chunksB64Json ?? '[]'),
          BigInt(args?.nowSecs ?? 0)
        );
        break;
      case 'push_v2_check_group_policy':
        result = mod.marmot_push_v2_check_group_policy(
          Number(args?.ciphersuiteId ?? 0),
          Boolean(args?.requires0x8011),
          Boolean(args?.pendingConfirmation),
          Boolean(args?.isDisbanded),
          Boolean(args?.isRemoved)
        );
        break;
      default:
        if (typeof payloadJson !== 'string' || payloadJson.length === 0) {
          self.postMessage({
            type: 'response',
            id,
            ok: false,
            fatal: false,
            error: 'Missing or invalid payloadJson for Marmot worker call',
          });
          return;
        }
        result = mod.marmot_wasm_call(payloadJson);
        break;
    }
    self.postMessage({ type: 'response', id, ok: true, result });
  } catch (err) {
    const msg =
      err instanceof Error ? err.message : typeof err === 'string' ? err : String(err);
    const fatal = isFatalWasmError(err, msg);
    if (fatal) {
      wasmModulePromise = null;
    }
    self.postMessage({ type: 'response', id, ok: false, fatal, error: msg });
    if (fatal) {
      // Terminate this tainted worker after flushing the fatal response so a
      // poisoned RefCell or corrupt linear memory can never serve another call.
      queueMicrotask(() => self.close());
    }
  }
};
