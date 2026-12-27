// nostr.blue Service Worker
const CACHE_NAME = 'nostr-blue-v5';
const NSITE_CACHE_NAME = 'nostr-blue-nsite-v2';
const DEFAULT_NOTIFICATION_PATH = '/notifications';
const MAX_CACHED_NAV_ENTRIES = 20;
const ROOT_NETWORK_FIRST = new Set([
  '/disable-create-task.js',
  '/git-worker.js',
  '/scruple-worker.js',
  '/spark-worker.js',
  '/qr-worker.js',
  '/marmot-worker.js',
  '/bch-worker.js',
  '/cashu-worker.js',
  '/moq-nest.js',
  '/hls-manager.js',
  '/google-drive.js',
  '/voice-recorder.js',
  '/spa-redirect.js',
  '/sw-register.js',
  '/nsite-shim.js',
  '/nsite-host-bridge.js',
  '/tailwind.css',
]);

// True only when `url` parses and has exactly this origin. Comparing origins
// (not string prefixes or substrings) is what keeps look-alike hosts such as
// `https://<origin>.evil.tld` or `https://evil.tld/?<origin>` from passing.
function isSameOriginUrl(url) {
  try {
    return new URL(url).origin === self.location.origin;
  } catch (_) {
    return false;
  }
}

// Resolve a notification's target to a same-origin path. The push payload's
// `data.url` is not trusted to choose where a click navigates: only a path
// on this origin (an absolute path, or an absolute URL on this origin) is
// honored. Anything else — another origin, a protocol-relative `//host`, a
// `javascript:`/`data:` scheme, a non-string — falls back to the default.
function resolveNotificationUrl(raw) {
  if (typeof raw !== 'string' || raw.length === 0) return DEFAULT_NOTIFICATION_PATH;
  let parsed;
  try {
    // Parsed against the service worker's own URL: a protocol-relative or
    // foreign absolute URL resolves to its own (foreign) origin, which the
    // comparison below rejects.
    parsed = new URL(raw, self.location.href);
  } catch (_) {
    return DEFAULT_NOTIFICATION_PATH;
  }
  if (parsed.origin !== self.location.origin) return DEFAULT_NOTIFICATION_PATH;
  if (parsed.pathname.toLowerCase().startsWith('/__nsite__/')) return DEFAULT_NOTIFICATION_PATH;
  // Return a root-relative path so `openWindow` can only ever target us.
  return parsed.pathname + parsed.search + parsed.hash;
}

const STATIC_ASSETS = [
  '/',
  '/index.html',  // Required for SPA offline fallback routing
  '/disable-create-task.js',
  '/manifest.json'
  // Note: Hashed CSS (/assets/tailwind-[hash].css) is cached on first fetch via
  // stale-while-revalidate strategy in the fetch handler. The hash changes on each
  // build, so we cannot hardcode it here. For true offline-first, consider using
  // a build-time generated precache manifest (e.g., workbox-precaching).
];

// Install - cache static assets + discover hashed assets
self.addEventListener('install', (event) => {
  event.waitUntil(
    caches.open(CACHE_NAME).then(async (cache) => {
      console.log('[SW] Caching static assets');
      await cache.addAll(STATIC_ASSETS);

      // Discover and cache hashed assets from index.html
      // Dioxus uses asset!() macro which hashes CSS/JS at build time
      try {
        const response = await fetch('/index.html');
        const html = await response.text();

        // Find all /assets/ CSS, JS, and WASM references
        const assetRegex = /\/assets\/[^"'\s]+\.(css|js|wasm)/g;
        const matches = html.match(assetRegex) || [];

        // Also check root document (Dioxus may inject assets differently)
        const docResponse = await fetch('/');
        const docHtml = await docResponse.text();
        const docMatches = docHtml.match(assetRegex) || [];

        const allAssets = [...new Set([...matches, ...docMatches])];

        if (allAssets.length > 0) {
          console.log('[SW] Discovered hashed assets:', allAssets);
          await cache.addAll(allAssets);
        }
      } catch (err) {
        console.warn('[SW] Failed to discover hashed assets:', err);
      }
    })
    // Wait for explicit `skipWaiting` message from PwaUpdateBanner instead of
    // force-reloading active tabs mid-session.
  );
});

// Discover currently active hashed `/assets/*` paths referenced by index.html
// (plus WASM/JS assets imported by those entry JS bundles) so `activate` can
// safely prune orphaned ~50 MB WASM revisions from prior deploys.
async function discoverActiveAssets(cache) {
  const active = new Set();
  const assetRegex = /\/assets\/[^"'\s)]+\.(css|js|mjs|wasm)/g;
  const relWasmRegex = /["'`]\.?\/?([^"'`\s/)]+\.wasm)["'`]/g;
  try {
    let htmlResp = await fetch('/index.html', { cache: 'no-cache' }).catch(() => null);
    if (!htmlResp || !htmlResp.ok) {
      htmlResp = await cache.match('/index.html');
    }
    if (!htmlResp) return active;
    const html = await htmlResp.text();
    for (const m of html.match(assetRegex) || []) {
      active.add(m);
    }
    // Scan discovered `/assets/*.js` bundles for sibling `.wasm` / `.js` imports
    // (Dioxus HTML imports `/assets/<app>-<hash>.js`, which loads `/assets/<app>_bg-<hash>.wasm`).
    const entryJs = [...active].filter((p) => p.endsWith('.js') || p.endsWith('.mjs'));
    for (const jsPath of entryJs) {
      try {
        let jsResp = await cache.match(jsPath);
        if (!jsResp) {
          jsResp = await fetch(jsPath).catch(() => null);
        }
        if (!jsResp || !jsResp.ok) continue;
        const jsText = await jsResp.text();
        for (const m of jsText.match(assetRegex) || []) {
          active.add(m);
        }
        let relMatch;
        relWasmRegex.lastIndex = 0;
        while ((relMatch = relWasmRegex.exec(jsText)) !== null) {
          active.add('/assets/' + relMatch[1]);
        }
      } catch (_) {}
    }
  } catch (err) {
    console.warn('[SW] Active asset discovery skipped:', err);
  }
  return active;
}

// Activate - clean old caches and prune stale hashed assets
self.addEventListener('activate', (event) => {
  event.waitUntil(
    caches.keys().then((keys) =>
      Promise.all(
        keys
          .filter((k) => k !== CACHE_NAME && k !== NSITE_CACHE_NAME)
          .map((k) => {
            console.log('[SW] Removing old cache:', k);
            return caches.delete(k);
          })
      )
    ).then(async () => {
      try {
        const cache = await caches.open(CACHE_NAME);
        const cachedKeys = await cache.keys();
        const activeAssets = await discoverActiveAssets(cache);
        // Keep navigation cache bounded and prune orphaned /assets/ revisions.
        const navKeys = [];
        const orphanDeletes = [];
        for (const req of cachedKeys) {
          const p = new URL(req.url).pathname;
          if (p.startsWith('/assets/')) {
            // Only prune `/assets/` when active manifest discovery succeeded,
            // so offline activation never drops the currently needed WASM bundle.
            if (activeAssets.size > 0 && !activeAssets.has(p)) {
              console.log('[SW] Pruning orphaned asset:', p);
              orphanDeletes.push(cache.delete(req));
            }
          } else if (!p.startsWith('/icons/') && !p.includes('.')) {
            navKeys.push(req);
          }
        }
        if (orphanDeletes.length > 0) {
          await Promise.all(orphanDeletes);
        }
        if (navKeys.length > MAX_CACHED_NAV_ENTRIES) {
          await Promise.all(
            navKeys.slice(0, navKeys.length - MAX_CACHED_NAV_ENTRIES).map((req) => cache.delete(req))
          );
        }
      } catch (err) {
        console.warn('[SW] Cache prune skipped:', err);
      }
      return self.clients.claim();
    })
  );
});

// Fetch - network first for navigation, cache first for assets
self.addEventListener('fetch', (event) => {
  // Skip non-GET requests
  if (event.request.method !== 'GET') return;

  // Skip cross-origin requests (relay connections, APIs, etc.)
  if (!isSameOriginUrl(event.request.url)) return;

  // Serve verified NIP-5A / NIP-5D nsite files from dedicated CacheStorage.
  const pathname = new URL(event.request.url).pathname;
  if (pathname.startsWith('/__nsite__/')) {
    // Reject top-level document navigations to `/__nsite__/` so untrusted
    // nsite HTML can never execute in the main nostr.blue browsing context.
    if (event.request.destination === 'document') {
      event.respondWith(
        new Response('Direct top-level navigation to sandboxed nsite assets is forbidden', {
          status: 403,
          headers: {
            'Content-Type': 'text/plain; charset=utf-8',
            'X-Content-Type-Options': 'nosniff',
            'Content-Security-Policy': "default-src 'none'; sandbox;",
          },
        })
      );
      return;
    }
    event.respondWith(
      (async () => {
        if (pathname.endsWith('/__nb_shim__.js')) {
          const shimResp = await fetch('/nsite-shim.js').catch(() => caches.match('/nsite-shim.js'));
          if (shimResp && shimResp.ok) {
            return new Response(await shimResp.text(), {
              status: 200,
              headers: {
                'Content-Type': 'application/javascript; charset=utf-8',
                'Cache-Control': 'no-store',
              },
            });
          }
        }
        const nsiteCache = await caches.open(NSITE_CACHE_NAME);
        const exact = await nsiteCache.match(pathname);
        if (exact) return exact;
        // SPA / directory index fallback within the same site_key prefix
        const match = pathname.match(/^\/__nsite__\/(s-[a-f0-9]{32})(\/.*)?$/);
        if (match) {
          const sitePrefix = '/__nsite__/' + match[1];
          const subPath = match[2] || '/';
          const trimmed = subPath.replace(/\/+$/, '');
          if (trimmed) {
            const dirIndex = await nsiteCache.match(sitePrefix + trimmed + '/index.html');
            if (dirIndex) return dirIndex;
          }
          const lastSeg = trimmed.split('/').pop() || '';
          if (!lastSeg.includes('.')) {
            const rootIndex = await nsiteCache.match(sitePrefix + '/index.html');
            if (rootIndex) return rootIndex;
          }
          const notFound = await nsiteCache.match(sitePrefix + '/404.html');
          if (notFound) {
            return new Response(await notFound.arrayBuffer(), {
              status: 404,
              headers: notFound.headers,
            });
          }
        }
        return new Response('Nsite asset not cached yet', {
          status: 404,
          headers: { 'Content-Type': 'text/plain; charset=utf-8' },
        });
      })()
    );
    return;
  }

  // For build artifacts (CSS/JS/WASM in /assets/, /wasm/, /vendor/, /*-sdk/,
  // or root JS workers and compiled stylesheets), use network-first with cache fallback so
  // deploys never pair fresh WASM with stale workers/bundles (and local dev is
  // never poisoned across rebuilds).
  const isBuildArtifact =
    ROOT_NETWORK_FIRST.has(pathname) ||
    ((pathname.startsWith('/assets/') ||
      pathname.startsWith('/wasm/') ||
      pathname.startsWith('/vendor/') ||
      pathname.startsWith('/scruple-sdk/') ||
      pathname.startsWith('/spark-sdk/') ||
      pathname.startsWith('/qr-sdk/') ||
      pathname.startsWith('/marmot-sdk/') ||
      pathname.startsWith('/bch-sdk/') ||
      pathname.startsWith('/cashu-sdk/')) &&
      (pathname.endsWith('.css') ||
        pathname.endsWith('.js') ||
        pathname.endsWith('.mjs') ||
        pathname.endsWith('.wasm')));
  if (isBuildArtifact) {
    event.respondWith(
      fetch(event.request)
        .then((response) => {
          if (response.ok) {
            const clone = response.clone();
            caches.open(CACHE_NAME).then((cache) => cache.put(event.request, clone));
            return response;
          }
          // Non-OK response: try cache first
          return caches.match(event.request).then((cached) =>
            cached || response  // Return cached if available, otherwise the error response
          );
        })
        .catch(() =>
          caches.match(event.request).then((cached) =>
            cached || new Response('Asset unavailable offline', {
              status: 503,
              headers: { 'Content-Type': 'text/plain' }
            })
          )
        )
    );
    return;
  }

  // For navigation requests, use network-first with offline fallback
  if (event.request.mode === 'navigate') {
    event.respondWith(
      fetch(event.request)
        .then((response) => {
          // Cache navigation responses under canonical '/index.html' (SPA shell)
          // instead of duplicating every visited route URL in CacheStorage.
          if (response.ok) {
            const clone = response.clone();
            caches.open(CACHE_NAME).then((cache) => {
              cache.put('/index.html', clone);
            });
          }
          return response;
        })
        .catch(() => {
          // Offline - return cached index.html for SPA routing
          // Defensive fallback in case index.html isn't cached
          return caches.match('/index.html').then(response => {
            return response || new Response('Offline - please check your connection', {
              status: 503,
              headers: { 'Content-Type': 'text/plain' }
            });
          });
        })
    );
    return;
  }

  // For static assets, use cache-first with network fallback
  event.respondWith(
    caches.match(event.request).then((cached) => {
      if (cached) {
        // Return cached version and update cache in background (stale-while-revalidate)
        fetch(event.request)
          .then((response) => {
            if (response.ok) {
              const clone = response.clone();
              caches.open(CACHE_NAME).then((cache) => {
                cache.put(event.request, clone);
              });
            }
          })
          .catch((err) => {
            console.warn('[SW] Background cache update failed:', err);
          });
        return cached;
      }

      // Not cached - fetch from network
      return fetch(event.request)
        .then((response) => {
          if (response.ok) {
            const clone = response.clone();
            caches.open(CACHE_NAME).then((cache) => {
              cache.put(event.request, clone);
            });
          }
          return response;
        })
        .catch((err) => {
          console.warn('[SW] Network fetch failed for uncached asset:', event.request.url, err);
          // Return a basic error response instead of letting promise reject
          return new Response('Resource unavailable offline', {
            status: 503,
            headers: { 'Content-Type': 'text/plain' }
          });
        });
    })
  );
});

// Handle messages from the app
self.addEventListener('message', (event) => {
  if (event.data === 'skipWaiting') {
    self.skipWaiting();
  }
  // Phase 3: wake signal from the Mostro push server or from another tab.
  // When received, trigger a backfill of active trades so the toast drainer
  // picks up any events that arrived while the tab was backgrounded.
  if (event.data && event.data.type === 'mostro-wake') {
    console.log('[SW] Received mostro-wake, broadcasting to all open clients');
    event.waitUntil(
      self.clients
        .matchAll({ type: 'window', includeUncontrolled: true })
        .then((clients) => {
          for (const client of clients) {
            client.postMessage({ type: 'mostro-wake' });
          }
        })
    );
  }
});

// Push event handler — fires when the push server delivers a notification.
// The Mostro push server sends an empty payload (silent wake); the app is
// expected to fetch new events itself. We show a generic notification so
// the user knows to open the app, and postMessage any controlled clients
// to trigger a background backfill.
self.addEventListener('push', (event) => {
  let payload = {
    title: 'nostr.blue',
    body: 'New notification',
    tag: 'nostr-general',
    data: { url: '/notifications' },
  };
  try {
    if (event.data) {
      const json = event.data.json();
      if (json && (json.title || json.body)) payload = json;
    }
  } catch (e) {
    try { payload.body = event.data.text(); } catch {}
  }

  // Wake any open tabs to trigger backfill and show the notification inside
  // the same waitUntil lifecycle so the worker is not terminated mid-wake.
  const wakeClients = clients
    .matchAll({ type: 'window', includeUncontrolled: true })
    .then((clientList) => {
      for (const client of clientList) {
        client.postMessage({ type: 'mostro-wake' });
      }
    });

  const showNotice = self.registration.showNotification(payload.title, {
    body: payload.body,
    icon: '/icons/icon-192.png',
    badge: '/icons/icon-192.png',
    tag: payload.tag || 'nostr-general',
    data: payload.data || { url: DEFAULT_NOTIFICATION_PATH },
    requireInteraction: false,
  });

  event.waitUntil(Promise.all([wakeClients, showNotice]));
});

// Notification click — focus or open the app and route to `targetUrl`.
self.addEventListener('notificationclick', (event) => {
  event.notification.close();
  // Same-origin paths only: see `resolveNotificationUrl`.
  const targetUrl = resolveNotificationUrl(
    event.notification.data && event.notification.data.url
  );
  event.waitUntil(
    clients.matchAll({ type: 'window', includeUncontrolled: true }).then(async (clientList) => {
      let fallbackClient = null;
      for (const client of clientList) {
        // Origin comparison, not a substring match on the full client URL.
        if (!isSameOriginUrl(client.url) || !('focus' in client)) continue;
        try {
          const parsed = new URL(client.url);
          if (parsed.pathname + parsed.search + parsed.hash === targetUrl) {
            return client.focus();
          }
        } catch (_) {}
        if (!fallbackClient) fallbackClient = client;
      }
      if (fallbackClient) {
        await fallbackClient.focus();
        try {
          fallbackClient.postMessage({ type: 'notification-navigate', url: targetUrl });
        } catch (_) {}
        if (typeof fallbackClient.navigate === 'function') {
          await fallbackClient.navigate(targetUrl).catch(() => {});
        }
        return fallbackClient;
      }
      if (clients.openWindow) return clients.openWindow(targetUrl);
    })
  );
});
