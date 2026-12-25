// nostr.blue Sandboxed Nsite / Napplet Guest Shim (NIP-5A + NIP-5D + NIP-07)
// Injected into HTML documents served inside the sandboxed nsite iframe.
// Exposes `window.napplet` (NIP-5D) and `window.nostr` (NIP-07, NO nip04).
(function () {
  if (window.__nbNsiteShimInstalled) return;
  window.__nbNsiteShimInstalled = true;

  // Read handshake nonce from ephemeral <meta name="nb-nsite-nonce"> (or inline
  // script data-nonce attribute) and immediately scrub it from the DOM before
  // any guest page script executes. Never rely on URL query strings, which stay
  // readable in opaque-origin iframes where history.replaceState throws.
  var nonce = '';
  try {
    var meta = document.querySelector('meta[name="nb-nsite-nonce"]');
    if (meta) {
      nonce = meta.getAttribute('content') || '';
      meta.remove();
    }
  } catch (_) {}
  if (!nonce && document.currentScript) {
    try {
      nonce = document.currentScript.getAttribute('data-nonce') || '';
      document.currentScript.removeAttribute('data-nonce');
    } catch (_) {}
  }

  // Opaque-origin localStorage / sessionStorage polyfill (prevents SecurityError
  // when sandboxed without `allow-same-origin`).
  function installMemoryStorage(name) {
    try {
      var test = window[name];
      test.setItem('__nb_test__', '1');
      test.removeItem('__nb_test__');
      return;
    } catch (_) {}
    var backing = Object.create(null);
    var polyfill = {
      get length() { return Object.keys(backing).length; },
      key: function (i) { return Object.keys(backing)[i] || null; },
      getItem: function (k) { return Object.prototype.hasOwnProperty.call(backing, k) ? backing[k] : null; },
      setItem: function (k, v) { backing[String(k)] = String(v); },
      removeItem: function (k) { delete backing[String(k)]; },
      clear: function () { backing = Object.create(null); }
    };
    try {
      Object.defineProperty(window, name, { value: polyfill, configurable: true });
    } catch (_) {}
  }
  installMemoryStorage('localStorage');
  installMemoryStorage('sessionStorage');

  // Establish private MessageChannel with parent nostr.blue host.
  var channel = new MessageChannel();
  var port = channel.port1;
  var pending = new Map();
  var seq = 1;
  var hostReady = false;
  var queued = [];

  port.onmessage = function (evt) {
    var msg = evt.data;
    if (!msg || typeof msg !== 'object') return;
    if (msg.type === 'nb-nsite-ack') {
      hostReady = true;
      var toFlush = queued.slice();
      queued.length = 0;
      for (var i = 0; i < toFlush.length; i++) {
        port.postMessage(toFlush[i]);
      }
      return;
    }
    if (msg.id && pending.has(msg.id)) {
      var entry = pending.get(msg.id);
      pending.delete(msg.id);
      if (msg.error) {
        entry.reject(new Error(String(msg.error)));
      } else {
        entry.resolve(msg.result);
      }
    }
  };

  function sendHandshake() {
    try {
      window.parent.postMessage(
        { type: 'nb-nsite-handshake', nonce: nonce },
        '*',
        [channel.port2]
      );
    } catch (e) {
      // If MessageChannel transfer fails, fail gracefully.
    }
  }
  sendHandshake();

  function rpcCall(method, params) {
    return new Promise(function (resolve, reject) {
      var id = 'req-' + (seq++);
      pending.set(id, { resolve: resolve, reject: reject });
      var payload = { id: id, method: method, params: params || {} };
      if (hostReady) {
        port.postMessage(payload);
      } else {
        queued.push(payload);
      }
    });
  }

  var nip44Api = Object.freeze({
    encrypt: function (pubkey, plaintext) {
      return rpcCall('nip44.encrypt', { pubkey: String(pubkey || ''), plaintext: String(plaintext || '') });
    },
    decrypt: function (pubkey, ciphertext) {
      return rpcCall('nip44.decrypt', { pubkey: String(pubkey || ''), ciphertext: String(ciphertext || '') });
    }
  });

  // NIP-07 `window.nostr` surface (explicitly NO deprecated `nip04`).
  var nostrApi = Object.freeze({
    getPublicKey: function () { return rpcCall('getPublicKey', {}); },
    signEvent: function (event) { return rpcCall('signEvent', { event: event }); },
    getRelays: function () { return rpcCall('getRelays', {}); },
    nip44: nip44Api
  });

  // NIP-5D `window.napplet` surface.
  var nappletApi = Object.freeze({
    version: '1',
    host: 'nostr.blue',
    getPublicKey: function () { return rpcCall('getPublicKey', {}); },
    signEvent: function (event) { return rpcCall('signEvent', { event: event }); },
    getRelays: function () { return rpcCall('getRelays', {}); },
    nip44: nip44Api,
    pay: function (req) {
      if (typeof req === 'string') {
        return rpcCall('pay', { invoice: req });
      }
      return rpcCall('pay', req || {});
    }
  });

  try {
    Object.defineProperty(window, 'nostr', { value: nostrApi, configurable: false, writable: false });
  } catch (_) {
    window.nostr = nostrApi;
  }
  try {
    Object.defineProperty(window, 'napplet', { value: nappletApi, configurable: false, writable: false });
  } catch (_) {
    window.napplet = nappletApi;
  }

  // On Android (`https://nsite.localhost/s-<site_key>/...`), keep in-site links inside the frame.
  document.addEventListener('click', function (evt) {
    var el = evt.target;
    while (el && el.tagName !== 'A') el = el.parentElement;
    if (!el) return;
    var href = el.getAttribute('href');
    if (!href || href.startsWith('#') || href.startsWith('javascript:')) return;
    if (window.location.hostname === 'nsite.localhost') {
      var prefixMatch = window.location.pathname.match(/^\/(s-[a-f0-9]{32})(\/|$)/);
      if (prefixMatch && href.startsWith('/') && !href.startsWith('/' + prefixMatch[1] + '/')) {
        evt.preventDefault();
        window.location.assign('/' + prefixMatch[1] + href);
      }
    }
  }, true);
})();
