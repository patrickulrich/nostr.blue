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
  // Handshake is resilient to either host-first or guest-first load order:
  // retries with a fresh MessageChannel until `nb-nsite-ack` arrives and
  // responds immediately if the host announces `nb-nsite-host-ready`.
  var port = null;
  var pending = new Map();
  var seq = 1;
  var hostReady = false;
  var queued = [];
  var handshakeTimer = null;
  var handshakeAttempts = 0;
  var MAX_HANDSHAKE_ATTEMPTS = 25;

  function stopHandshakeRetries() {
    if (handshakeTimer !== null) {
      clearInterval(handshakeTimer);
      handshakeTimer = null;
    }
  }

  function attemptHandshake() {
    if (hostReady) {
      stopHandshakeRetries();
      return;
    }
    if (port) {
      try { port.close(); } catch (_) {}
    }
    var channel = new MessageChannel();
    var myPort = channel.port1;
    port = myPort;

    myPort.onmessage = function (evt) {
      if (myPort !== port) return;
      var msg = evt.data;
      if (!msg || typeof msg !== 'object') return;
      if (msg.type === 'nb-nsite-ack') {
        hostReady = true;
        stopHandshakeRetries();
        var toFlush = queued.slice();
        queued.length = 0;
        for (var i = 0; i < toFlush.length; i++) {
          myPort.postMessage(toFlush[i]);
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

  window.addEventListener('message', function (evt) {
    if (hostReady) return;
    if (evt.source !== window.parent) return;
    var data = evt.data;
    if (data && data.type === 'nb-nsite-host-ready') {
      attemptHandshake();
    }
  });

  attemptHandshake();
  handshakeTimer = setInterval(function () {
    if (hostReady || handshakeAttempts >= MAX_HANDSHAKE_ATTEMPTS) {
      stopHandshakeRetries();
      return;
    }
    handshakeAttempts += 1;
    attemptHandshake();
  }, 120);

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

  // Keep root-relative in-site links scoped inside the site's path prefix on
  // Android (`https://nsite.localhost/s-<site_key>/...`) and Web Service Worker
  // (`/__nsite__/<site_key>/...`) instead of escaping to the host app's root.
  document.addEventListener('click', function (evt) {
    if (evt.defaultPrevented || evt.button !== 0 || evt.metaKey || evt.ctrlKey || evt.shiftKey || evt.altKey) {
      return;
    }
    var el = evt.target;
    while (el && el.tagName !== 'A') el = el.parentElement;
    if (!el) return;
    var target = el.getAttribute('target');
    if (target && target !== '_self') return;
    var href = el.getAttribute('href');
    if (!href || href.startsWith('#') || href.startsWith('javascript:') || href.startsWith('//')) return;
    if (!href.startsWith('/')) return;

    if (window.location.hostname === 'nsite.localhost') {
      var androidMatch = window.location.pathname.match(/^\/(s-[a-f0-9]{32})(\/|$)/);
      if (androidMatch) {
        var androidPrefix = '/' + androidMatch[1];
        if (href !== androidPrefix && !href.startsWith(androidPrefix + '/')) {
          evt.preventDefault();
          window.location.assign(androidPrefix + href);
        }
      }
      return;
    }

    var webMatch = window.location.pathname.match(/^(\/__nsite__\/[^\/]+)(\/|$)/);
    if (webMatch) {
      var webPrefix = webMatch[1];
      if (href !== webPrefix && !href.startsWith(webPrefix + '/')) {
        evt.preventDefault();
        window.location.assign(webPrefix + href);
      }
    }
  }, true);
})();
