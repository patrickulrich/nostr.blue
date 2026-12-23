// nostr.blue Host-Side Nsite RPC Bridge (static zero-interpolation Eval script).
// Expects initial config `{ nonce: string }` via `await dioxus.recv()`, binds
// the guest iframe's MessagePort upon matching nonce handshake, forwards RPC
// requests to Rust via `dioxus.send(...)`, and delivers responses back to guest.
(async function () {
  const init = await dioxus.recv();
  if (!init || typeof init.nonce !== 'string' || !init.nonce) {
    return;
  }
  const expectedNonce = init.nonce;
  let guestPort = null;
  let closed = false;

  function onWindowMessage(evt) {
    if (closed) return;
    const data = evt.data;
    if (!data || data.type !== 'nb-nsite-handshake') return;
    if (data.nonce !== expectedNonce) return;
    if (!evt.ports || !evt.ports[0]) return;

    guestPort = evt.ports[0];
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
