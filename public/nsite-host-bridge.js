// nostr.blue Host-Side Nsite RPC Bridge (static zero-interpolation Eval script).
// Expects initial config `{ nonce: string, iframeId?: string, expectedOrigin?: string }`
// via `await dioxus.recv()`, performs source-, origin-, and nonce-verified
// MessagePort handshakes (including clean re-handshakes across in-iframe
// multi-page navigation), notifies Rust when the listener is armed, forwards
// RPC requests to Rust via `dioxus.send(...)`, and delivers responses back to
// the active guest page.
(async function () {
  const init = await dioxus.recv();
  if (!init || typeof init.nonce !== 'string' || !init.nonce) {
    return;
  }
  const expectedNonce = init.nonce;
  const expectedIframeId = typeof init.iframeId === 'string' && init.iframeId ? init.iframeId : null;
  const expectedOrigin = typeof init.expectedOrigin === 'string' && init.expectedOrigin ? init.expectedOrigin : null;
  let guestPort = null;
  let activePortGen = 0;
  const reqGenerations = new Map();
  let closed = false;

  function onWindowMessage(evt) {
    if (closed) return;
    if (expectedIframeId) {
      const iframeEl = document.getElementById(expectedIframeId);
      if (!iframeEl || !iframeEl.contentWindow || evt.source !== iframeEl.contentWindow) {
        return;
      }
    }
    if (expectedOrigin && evt.origin !== expectedOrigin) {
      return;
    }
    const data = evt.data;
    if (!data || data.type !== 'nb-nsite-handshake') return;
    if (data.nonce !== expectedNonce) return;
    if (!evt.ports || !evt.ports[0]) return;

    // Replace any prior page's port cleanly so multi-page navigations inside
    // the sandboxed iframe keep working without losing the host bridge.
    if (guestPort) {
      try { guestPort.close(); } catch (_) {}
    }
    activePortGen += 1;
    const myGen = activePortGen;
    reqGenerations.clear();
    guestPort = evt.ports[0];

    guestPort.onmessage = function (pevt) {
      if (closed || myGen !== activePortGen) return;
      const req = pevt.data;
      if (!req || typeof req !== 'object' || !req.id || !req.method) return;
      const reqId = String(req.id);
      reqGenerations.set(reqId, myGen);
      dioxus.send({
        kind: 'rpc',
        id: reqId,
        method: String(req.method),
        params: req.params || {}
      });
    };
    guestPort.postMessage({ type: 'nb-nsite-ack' });
    dioxus.send({ kind: 'connected' });
  }

  window.addEventListener('message', onWindowMessage);
  dioxus.send({ kind: 'bridge_ready' });

  // If the iframe already mounted before this bridge finished initializing,
  // nudge its guest shim so it re-sends the handshake immediately.
  if (expectedIframeId) {
    try {
      const iframeEl = document.getElementById(expectedIframeId);
      if (iframeEl && iframeEl.contentWindow) {
        const targetOrigin = expectedOrigin && expectedOrigin !== 'null' ? expectedOrigin : '*';
        iframeEl.contentWindow.postMessage({ type: 'nb-nsite-host-ready' }, targetOrigin);
      }
    } catch (_) {}
  }

  try {
    while (!closed) {
      const msg = await dioxus.recv();
      if (!msg || msg.kind === 'close') {
        closed = true;
        break;
      }
      if (msg.kind === 'rpc_response' && guestPort) {
        const reqId = String(msg.id);
        const reqGen = reqGenerations.get(reqId);
        reqGenerations.delete(reqId);
        if (reqGen === activePortGen) {
          guestPort.postMessage({
            id: msg.id,
            result: msg.result,
            error: msg.error || null
          });
        }
      }
    }
  } finally {
    closed = true;
    window.removeEventListener('message', onWindowMessage);
    reqGenerations.clear();
    if (guestPort) {
      try { guestPort.close(); } catch (_) {}
    }
  }
})();
