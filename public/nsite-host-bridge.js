// nostr.blue Host-Side Nsite RPC Bridge (static zero-interpolation Eval script).
// Expects initial config `{ nonce: string, iframeId?: string, expectedOrigin?: string }`
// via `await dioxus.recv()`, performs a single-use source- & origin-verified
// handshake binding the guest iframe's MessagePort, immediately detaches the
// window message listener, forwards RPC requests to Rust via `dioxus.send(...)`,
// and delivers responses back to guest.
(async function () {
  const init = await dioxus.recv();
  if (!init || typeof init.nonce !== 'string' || !init.nonce) {
    return;
  }
  const expectedNonce = init.nonce;
  const expectedIframeId = typeof init.iframeId === 'string' && init.iframeId ? init.iframeId : null;
  const expectedOrigin = typeof init.expectedOrigin === 'string' && init.expectedOrigin ? init.expectedOrigin : null;
  let guestPort = null;
  let closed = false;

  function onWindowMessage(evt) {
    // Enforce strictly single-use handshake.
    if (closed || guestPort) return;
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

    guestPort = evt.ports[0];
    // Detach immediately so no later message can ever re-bind or spoof the port.
    window.removeEventListener('message', onWindowMessage);

    guestPort.onmessage = function (pevt) {
      if (closed) return;
      const req = pevt.data;
      if (!req || typeof req !== 'object' || !req.id || !req.method) return;
      dioxus.send({
        kind: 'rpc',
        id: String(req.id),
        method: String(req.method),
        params: req.params || {}
      });
    };
    guestPort.postMessage({ type: 'nb-nsite-ack' });
    dioxus.send({ kind: 'connected' });
  }

  window.addEventListener('message', onWindowMessage);

  try {
    while (!closed) {
      const msg = await dioxus.recv();
      if (!msg || msg.kind === 'close') {
        closed = true;
        break;
      }
      if (msg.kind === 'rpc_response' && guestPort) {
        guestPort.postMessage({
          id: msg.id,
          result: msg.result,
          error: msg.error || null
        });
      }
    }
  } finally {
    closed = true;
    window.removeEventListener('message', onWindowMessage);
    if (guestPort) {
      try { guestPort.close(); } catch (_) {}
    }
  }
})();
