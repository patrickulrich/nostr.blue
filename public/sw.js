// nostr.blue Service Worker
const CACHE_NAME = 'nostr-blue-v6';
const NSITE_CACHE_NAME = 'nostr-blue-nsite-v2';
const SHARE_CACHE_NAME = 'nostr-blue-share-v1';
const VERTS_PREFETCH_CACHE_NAME = 'nostr-blue-verts-prefetch-v1';
const SHARE_TTL_MS = 15 * 60 * 1000;
const MAX_SHARE_BATCHES = 10;
const MAX_SHARE_FILES = 20;
const MAX_SHARE_FILE_BYTES = 100 * 1024 * 1024;
const MAX_SHARE_BATCH_BYTES = 150 * 1024 * 1024;
const MAX_SHARE_TEXT_CHARS = 32 * 1024;
const DEFAULT_NOTIFICATION_PATH = '/notifications';
const MAX_CACHED_NAV_ENTRIES = 20;
const ROOT_NETWORK_FIRST = new Set([
  '/manifest.json',
  '/sw-manifest.json',
  '/disable-create-task.js',
  '/git-worker.js',
  '/scruple-worker.js',
  '/spark-worker.js',
  '/qr-worker.js',
  '/marmot-worker.js',
  '/bch-worker.js',
  '/btc-worker.js',
  '/cashu-worker.js',
  '/webrtc-call.js',
  '/moq-nest.js',
  '/hls-manager.js',
  '/verts-stage.js',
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

// Fetch the build-generated `/sw-manifest.json` (network-first with cache fallback).
async function fetchSwManifest(cache) {
  try {
    const resp = await fetch('/sw-manifest.json', { cache: 'no-store' });
    if (resp && resp.ok) {
      if (cache) {
        cache.put('/sw-manifest.json', resp.clone()).catch(() => {});
      }
      return await resp.json();
    }
  } catch (_) {}
  if (cache) {
    try {
      const cached = await cache.match('/sw-manifest.json');
      if (cached && cached.ok) return await cached.json();
    } catch (_) {}
  }
  return null;
}

// Install - cache static assets + active build precache list
self.addEventListener('install', (event) => {
  event.waitUntil(
    caches.open(CACHE_NAME).then(async (cache) => {
      console.log('[SW] Caching static assets');
      await cache.addAll(STATIC_ASSETS);

      // Prefer the authoritative build-generated `/sw-manifest.json` (from `dx` `.manifest.json`),
      // which separates core `precache` assets from deferred `retain` chunks/catalogs.
      const manifest = await fetchSwManifest(cache);
      if (manifest && Array.isArray(manifest.precache) && manifest.precache.length > 0) {
        console.log('[SW] Precaching manifest assets:', manifest.precache.length);
        await cache.addAll(manifest.precache);
        return;
      }

      // Fallback when running under `dx serve` without a generated sw-manifest.json
      try {
        const response = await fetch('/index.html');
        const html = await response.text();
        const assetRegex = /\/assets\/[^"'\s]+\.(css|js|wasm)/g;
        const matches = html.match(assetRegex) || [];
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
    // Wait for explicit `SKIP_WAITING` / `skipWaiting` message from PwaUpdateBanner
    // instead of force-reloading active tabs mid-session.
  );
});

// Discover currently active hashed `/assets/*` paths, retained directory prefixes,
// and sidecar version stamps so `activate` safely prunes orphaned WASM/sidecar
// revisions without dropping active `tailwind-*.css`, `emoji-catalog-*.json`, or `nips-*/*.md`.
async function discoverActiveAssets(cache) {
  const active = new Set();
  const retainPrefixes = [];
  let sidecarVersions = {};

  const manifest = await fetchSwManifest(cache);
  if (manifest && typeof manifest === 'object') {
    if (Array.isArray(manifest.precache)) {
      for (const p of manifest.precache) active.add(p);
    }
    if (Array.isArray(manifest.retain)) {
      for (const p of manifest.retain) active.add(p);
    }
    if (Array.isArray(manifest.retainPrefixes)) {
      for (const pref of manifest.retainPrefixes) {
        if (typeof pref === 'string' && pref.startsWith('/assets/')) {
          retainPrefixes.push(pref);
        }
      }
    }
    if (manifest.sidecarVersions && typeof manifest.sidecarVersions === 'object') {
      sidecarVersions = manifest.sidecarVersions;
    }
    if (active.size > 0) {
      return { active, retainPrefixes, sidecarVersions };
    }
  }

  // Fallback for dev mode without sw-manifest.json
  const assetRegex = /(?:\/\.)?\/assets\/[^"'\s)]+\.(css|js|mjs|wasm)/g;
  const relWasmRegex = /["'`]\.?\/?([^"'`\s/)]+\.wasm)["'`]/g;
  const normalizeAssetPath = (p) => (p.startsWith('/./') ? p.slice(2) : p);
  try {
    let htmlResp = await fetch('/index.html', { cache: 'no-cache' }).catch(() => null);
    if (!htmlResp || !htmlResp.ok) {
      htmlResp = await cache.match('/index.html');
    }
    if (!htmlResp) return { active, retainPrefixes, sidecarVersions };
    const html = await htmlResp.text();
    for (const m of html.match(assetRegex) || []) {
      active.add(normalizeAssetPath(m));
    }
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
          active.add(normalizeAssetPath(m));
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
  return { active, retainPrefixes, sidecarVersions };
}

function generateShareId() {
  if (self.crypto && typeof self.crypto.randomUUID === 'function') {
    return self.crypto.randomUUID().replace(/-/g, '');
  }
  const bytes = new Uint8Array(16);
  if (self.crypto && typeof self.crypto.getRandomValues === 'function') {
    self.crypto.getRandomValues(bytes);
  } else {
    for (let i = 0; i < bytes.length; i++) bytes[i] = Math.floor(Math.random() * 256);
  }
  return Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
}

function clampShareString(val) {
  if (typeof val !== 'string') return null;
  const trimmed = val.trim();
  if (!trimmed) return null;
  return trimmed.length > MAX_SHARE_TEXT_CHARS ? trimmed.slice(0, MAX_SHARE_TEXT_CHARS) : trimmed;
}

async function pruneExpiredShareEntries() {
  try {
    const shareCache = await caches.open(SHARE_CACHE_NAME);
    const keys = await shareCache.keys();
    const cutoff = Date.now() - SHARE_TTL_MS;
    const expiredPrefixes = new Set();
    const validBatches = [];
    const knownMetaPrefixes = new Set();

    for (const req of keys) {
      const p = new URL(req.url).pathname;
      if (!p.startsWith('/__share__/') || !p.endsWith('/meta.json')) continue;
      const prefix = p.slice(0, -'meta.json'.length);
      knownMetaPrefixes.add(prefix);
      try {
        const resp = await shareCache.match(req);
        const meta = resp ? await resp.json() : null;
        if (!meta || typeof meta.createdAt !== 'number' || meta.createdAt < cutoff) {
          expiredPrefixes.add(prefix);
        } else {
          validBatches.push({ prefix, createdAt: meta.createdAt });
        }
      } catch (_) {
        expiredPrefixes.add(prefix);
      }
    }

    // Evict oldest share batches beyond MAX_SHARE_BATCHES so repeated POSTs
    // cannot grow CacheStorage without bound inside the TTL window.
    if (validBatches.length > MAX_SHARE_BATCHES) {
      validBatches.sort((a, b) => a.createdAt - b.createdAt);
      const excess = validBatches.length - MAX_SHARE_BATCHES;
      for (let i = 0; i < excess; i++) {
        expiredPrefixes.add(validBatches[i].prefix);
      }
    }

    const toDelete = keys.filter((req) => {
      const p = new URL(req.url).pathname;
      if (!p.startsWith('/__share__/')) return false;
      const match = p.match(/^(\/__share__\/[^/]+\/)/);
      if (!match) return true;
      const prefix = match[1];
      // Delete expired/evicted batches and any orphaned file entries lacking meta.json.
      return expiredPrefixes.has(prefix) || !knownMetaPrefixes.has(prefix);
    });

    if (toDelete.length > 0) {
      await Promise.all(toDelete.map((req) => shareCache.delete(req)));
    }
  } catch (err) {
    console.warn('[SW] Share cache prune skipped:', err);
  }
}

function isAllowedShareTargetPostOrigin(request) {
  const fetchSite = (request.headers.get('Sec-Fetch-Site') || '').trim().toLowerCase();
  const origin = (request.headers.get('Origin') || '').trim();

  // Reject cross-site and cross-origin same-site POSTs.
  if (fetchSite && fetchSite !== 'same-origin' && fetchSite !== 'none') {
    return false;
  }

  // If Origin is present, it must match our exact origin (only allowing `Origin: null`
  // when Sec-Fetch-Site is explicitly `none`, which some browsers send on OS share launches).
  if (origin && origin !== self.location.origin) {
    if (!(origin === 'null' && fetchSite === 'none')) {
      return false;
    }
  }

  return true;
}

function isValidShareTargetContentType(request) {
  const rawContentType = (request.headers.get('Content-Type') || '').trim();
  if (!rawContentType) return false;
  const mediaType = rawContentType.split(';')[0].trim().toLowerCase();
  if (mediaType === 'application/x-www-form-urlencoded') {
    return true;
  }
  if (mediaType === 'multipart/form-data') {
    return /;\s*boundary\s*=\s*(?:"[^"\r\n]+"|[^\s;\r\n]+)/i.test(rawContentType);
  }
  return false;
}

async function handleShareTargetPost(request) {
  if (!isAllowedShareTargetPostOrigin(request)) {
    return new Response('Forbidden cross-site share-target request', {
      status: 403,
      headers: {
        'Content-Type': 'text/plain; charset=utf-8',
        'X-Content-Type-Options': 'nosniff',
      },
    });
  }

  if (!isValidShareTargetContentType(request)) {
    return new Response('Invalid or missing Content-Type for share-target request', {
      status: 400,
      headers: {
        'Content-Type': 'text/plain; charset=utf-8',
        'X-Content-Type-Options': 'nosniff',
      },
    });
  }

  let formData;
  try {
    formData = await request.formData();
  } catch (err) {
    console.warn('[SW] Malformed share_target form payload:', err);
    return new Response('Malformed share-target form payload', {
      status: 400,
      headers: {
        'Content-Type': 'text/plain; charset=utf-8',
        'X-Content-Type-Options': 'nosniff',
      },
    });
  }

  let shareCache = null;
  const writtenKeys = [];
  try {
    // Prune expired/excess share entries on every POST so cache stays bounded
    // even across long-lived service worker sessions without `activate`.
    await pruneExpiredShareEntries();

    const title = clampShareString(formData.get('title'));
    const text = clampShareString(formData.get('text'));
    const url = clampShareString(formData.get('url'));
    const rawFiles = formData
      .getAll('media')
      .filter((entry) => entry && typeof entry === 'object' && typeof entry.arrayBuffer === 'function' && entry.size > 0);

    const shareId = generateShareId();
    shareCache = await caches.open(SHARE_CACHE_NAME);
    const filesMeta = [];
    let totalBytes = 0;

    const capped = rawFiles.slice(0, MAX_SHARE_FILES);
    for (let i = 0; i < capped.length; i++) {
      const file = capped[i];
      const name = typeof file.name === 'string' && file.name.trim() ? file.name.trim().slice(0, 128) : `shared_${i + 1}`;
      const mimeType = typeof file.type === 'string' && file.type.trim() ? file.type.trim() : 'application/octet-stream';
      const size = typeof file.size === 'number' ? file.size : 0;
      const fileId = `f_${i}`;
      const cacheKey = `/__share__/${shareId}/file/${i}`;

      if (size > MAX_SHARE_FILE_BYTES) {
        filesMeta.push({
          id: fileId,
          cacheKey: '',
          name,
          mimeType,
          sizeBytes: size,
          error: 'File exceeds 100 MB limit',
        });
        continue;
      }
      if (totalBytes + size > MAX_SHARE_BATCH_BYTES) {
        filesMeta.push({
          id: fileId,
          cacheKey: '',
          name,
          mimeType,
          sizeBytes: size,
          error: 'Shared batch exceeds 150 MB total limit',
        });
        continue;
      }

      const buf = await file.arrayBuffer();
      if (buf.byteLength > MAX_SHARE_FILE_BYTES || totalBytes + buf.byteLength > MAX_SHARE_BATCH_BYTES) {
        filesMeta.push({
          id: fileId,
          cacheKey: '',
          name,
          mimeType,
          sizeBytes: buf.byteLength,
          error: buf.byteLength > MAX_SHARE_FILE_BYTES
            ? 'File exceeds 100 MB limit'
            : 'Shared batch exceeds 150 MB total limit',
        });
        continue;
      }
      totalBytes += buf.byteLength;
      writtenKeys.push(cacheKey);
      await shareCache.put(
        cacheKey,
        new Response(buf, {
          status: 200,
          headers: {
            'Content-Type': mimeType,
            'X-Content-Type-Options': 'nosniff',
          },
        })
      );
      filesMeta.push({
        id: fileId,
        cacheKey,
        name,
        mimeType,
        sizeBytes: buf.byteLength,
        error: null,
      });
    }

    if (rawFiles.length > MAX_SHARE_FILES) {
      filesMeta.push({
        id: 'overflow',
        cacheKey: '',
        name: `${rawFiles.length - MAX_SHARE_FILES} additional file(s)`,
        mimeType: 'application/octet-stream',
        sizeBytes: 0,
        error: `Only the first ${MAX_SHARE_FILES} shared files can be attached at once`,
      });
    }

    const metaKey = `/__share__/${shareId}/meta.json`;
    const meta = {
      id: shareId,
      createdAt: Date.now(),
      title,
      text,
      url,
      files: filesMeta,
    };
    writtenKeys.push(metaKey);
    await shareCache.put(
      metaKey,
      new Response(JSON.stringify(meta), {
        status: 200,
        headers: {
          'Content-Type': 'application/json; charset=utf-8',
          'X-Content-Type-Options': 'nosniff',
        },
      })
    );

    return Response.redirect(`/share?id=${encodeURIComponent(shareId)}`, 303);
  } catch (err) {
    console.warn('[SW] Failed to process share_target POST:', err);
    if (shareCache && writtenKeys.length > 0) {
      await Promise.allSettled(writtenKeys.map((key) => shareCache.delete(key)));
    }
    return Response.redirect('/share', 303);
  }
}

// Activate - clean old caches and prune stale hashed assets
self.addEventListener('activate', (event) => {
  event.waitUntil(
    caches.keys().then((keys) =>
      Promise.all(
        keys
          .filter(
            (k) =>
              k !== CACHE_NAME &&
              k !== NSITE_CACHE_NAME &&
              k !== SHARE_CACHE_NAME &&
              k !== VERTS_PREFETCH_CACHE_NAME
          )
          .map((k) => {
            console.log('[SW] Removing old cache:', k);
            return caches.delete(k);
          })
      )
    ).then(async () => {
      await pruneExpiredShareEntries();
      try {
        const cache = await caches.open(CACHE_NAME);
        const cachedKeys = await cache.keys();
        const { active: activeAssets, retainPrefixes, sidecarVersions } =
          await discoverActiveAssets(cache);
        // Keep navigation cache bounded and prune orphaned /assets/ & stale sidecar revisions.
        const navKeys = [];
        const orphanDeletes = [];
        for (const req of cachedKeys) {
          const parsedUrl = new URL(req.url);
          const p = parsedUrl.pathname;
          if (p.startsWith('/assets/')) {
            const retainedByPrefix = retainPrefixes.some((pref) => p.startsWith(pref));
            // Only prune `/assets/` when active manifest discovery succeeded,
            // so offline activation never drops the currently needed WASM bundle.
            if (activeAssets.size > 0 && !activeAssets.has(p) && !retainedByPrefix) {
              console.log('[SW] Pruning orphaned asset:', p);
              orphanDeletes.push(cache.delete(req));
            }
          } else {
            const sidecarPrefix = Object.keys(sidecarVersions).find((pref) => p.startsWith(pref));
            if (sidecarPrefix && (p.endsWith('.wasm') || p.endsWith('.js'))) {
              const expectedHash = sidecarVersions[sidecarPrefix];
              const cachedVer = parsedUrl.searchParams.get('v');
              if (expectedHash && cachedVer !== expectedHash) {
                console.log('[SW] Pruning stale sidecar asset:', p + parsedUrl.search);
                orphanDeletes.push(cache.delete(req));
              }
            } else if (!p.startsWith('/icons/') && !p.includes('.')) {
              navKeys.push(req);
            }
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
  // Intercept PWA Web Share Target POST before skipping non-GET requests.
  if (event.request.method === 'POST' && isSameOriginUrl(event.request.url)) {
    const postPath = new URL(event.request.url).pathname;
    if (postPath === '/share-target') {
      event.respondWith(handleShareTargetPost(event.request));
      return;
    }
    return;
  }

  // Skip other non-GET requests
  if (event.request.method !== 'GET') return;

  // Skip cross-origin requests (relay connections, APIs, etc.)
  if (!isSameOriginUrl(event.request.url)) return;

  // Serve verified NIP-5A / NIP-5D nsite files from dedicated CacheStorage.
  const pathname = new URL(event.request.url).pathname;

  // Never intercept or SPA-fallback /.well-known/* (e.g. Digital Asset Links).
  if (pathname.startsWith('/.well-known/')) return;

  // Block direct browser navigation/fetches to internal share cache keys
  // so untrusted shared files can never execute in the main browsing context.
  if (pathname.startsWith('/__share__/')) {
    event.respondWith(
      new Response('Direct access to staged share payloads is forbidden', {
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
                'X-Content-Type-Options': 'nosniff',
                'Access-Control-Allow-Origin': '*',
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

  // Bypass CacheStorage for HTTP Range requests so partial-content media seeks
  // go straight to the network (avoiding cached 200 responses and 206 cache.put TypeError).
  if (event.request.headers.has('range')) return;

  // For build artifacts (CSS/JS/WASM in /assets/, /wasm/, /vendor/, /*-sdk/,
  // or root JS workers and compiled stylesheets), use network-first with cache fallback so
  // deploys never pair fresh WASM with stale workers/bundles (and local dev is
  // never poisoned across rebuilds).
  const isSidecarVersionJson =
    (pathname.startsWith('/scruple-sdk/') ||
      pathname.startsWith('/spark-sdk/') ||
      pathname.startsWith('/qr-sdk/') ||
      pathname.startsWith('/marmot-sdk/') ||
      pathname.startsWith('/bch-sdk/') ||
      pathname.startsWith('/btc-sdk/') ||
      pathname.startsWith('/cashu-sdk/')) &&
    pathname.endsWith('/version.json');

  const isBuildArtifact =
    ROOT_NETWORK_FIRST.has(pathname) ||
    isSidecarVersionJson ||
    ((pathname.startsWith('/assets/') ||
      pathname.startsWith('/wasm/') ||
      pathname.startsWith('/vendor/') ||
      pathname.startsWith('/scruple-sdk/') ||
      pathname.startsWith('/spark-sdk/') ||
      pathname.startsWith('/qr-sdk/') ||
      pathname.startsWith('/marmot-sdk/') ||
      pathname.startsWith('/bch-sdk/') ||
      pathname.startsWith('/btc-sdk/') ||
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
            if (response.status === 200 && response.type !== 'opaque') {
              const clone = response.clone();
              caches
                .open(CACHE_NAME)
                .then((cache) => cache.put(event.request, clone))
                .catch(() => {});
            }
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
          // Cache only successful, non-redirected HTML SPA shell responses under
          // canonical '/index.html' so direct navigations to static files (e.g.
          // /favicon.svg, /docs/*.md) or redirected routes never corrupt offline boot.
          const contentType = (response.headers.get('content-type') || '').toLowerCase();
          const isNonHtmlStaticPath =
            /\.(?:md|txt|svg|png|jpe?g|gif|webp|avif|ico|json|webmanifest|xml|pdf|css|m?js|wasm|map|woff2?|ttf|otf|mp3|mp4|webm|ogg|wav|pmtiles|zip|gz)$/i.test(
              pathname
            );
          if (
            response.status === 200 &&
            !response.redirected &&
            response.type !== 'opaque' &&
            response.type !== 'opaqueredirect' &&
            contentType.includes('text/html') &&
            !isNonHtmlStaticPath
          ) {
            const clone = response.clone();
            caches
              .open(CACHE_NAME)
              .then((cache) => cache.put('/index.html', clone))
              .catch(() => {});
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
            if (response.status === 200 && response.type !== 'opaque') {
              const clone = response.clone();
              caches
                .open(CACHE_NAME)
                .then((cache) => cache.put(event.request, clone))
                .catch(() => {});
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
          if (response.status === 200 && response.type !== 'opaque') {
            const clone = response.clone();
            caches
              .open(CACHE_NAME)
              .then((cache) => cache.put(event.request, clone))
              .catch(() => {});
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
  if (
    event.data === 'skipWaiting' ||
    (event.data && event.data.type === 'SKIP_WAITING')
  ) {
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

// Normalize a same-origin URL or path to a canonical `pathname + search + hash`
// string (collapsing non-root trailing slashes) for client comparison.
function normalizeNotificationPath(rawUrl) {
  try {
    const parsed = new URL(rawUrl, self.location.href);
    if (parsed.origin !== self.location.origin) return null;
    const pathname =
      parsed.pathname.length > 1
        ? parsed.pathname.replace(/\/+$/, '') || '/'
        : parsed.pathname;
    return pathname + parsed.search + parsed.hash;
  } catch (_) {
    return null;
  }
}

// Push event handler — fires when the push server delivers a notification.
// The Mostro push server sends an empty payload (silent wake); the app is
// expected to fetch new events itself. We show a generic notification so
// the user knows to open the app, and postMessage any controlled clients
// to trigger a background backfill.
self.addEventListener('push', (event) => {
  const payload = {
    title: 'nostr.blue',
    body: 'New notification',
    tag: 'nostr-general',
    data: { url: DEFAULT_NOTIFICATION_PATH },
  };
  try {
    if (event.data) {
      const json = event.data.json();
      if (json && typeof json === 'object') {
        if (typeof json.title === 'string' && json.title.trim()) {
          payload.title = json.title;
        }
        if (typeof json.body === 'string' && json.body.trim()) {
          payload.body = json.body;
        }
        if (typeof json.tag === 'string' && json.tag.trim()) {
          payload.tag = json.tag;
        }
        if (json.data && typeof json.data === 'object') {
          payload.data = json.data;
        }
      }
    }
  } catch (e) {
    try {
      const text = event.data.text();
      if (typeof text === 'string' && text.trim()) {
        payload.body = text;
      }
    } catch {}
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

  const showNotice = self.registration.showNotification(
    payload.title || 'nostr.blue',
    {
      body: payload.body || 'New notification',
      icon: '/icons/icon-192.png',
      badge: '/icons/icon-192.png',
      tag: payload.tag || 'nostr-general',
      data: payload.data || { url: DEFAULT_NOTIFICATION_PATH },
      requireInteraction: false,
    }
  );

  event.waitUntil(Promise.all([wakeClients, showNotice]));
});

// Notification click — focus or open the app and route to `targetUrl`.
self.addEventListener('notificationclick', (event) => {
  event.notification.close();
  // Same-origin paths only: see `resolveNotificationUrl`.
  const targetUrl = resolveNotificationUrl(
    event.notification.data && event.notification.data.url
  );
  const normalizedTarget = normalizeNotificationPath(targetUrl);
  event.waitUntil(
    clients.matchAll({ type: 'window', includeUncontrolled: true }).then(async (clientList) => {
      let fallbackClient = null;
      for (const client of clientList) {
        // Origin comparison, not a substring match on the full client URL.
        if (!isSameOriginUrl(client.url) || !('focus' in client)) continue;
        const clientPath = normalizeNotificationPath(client.url);
        if (normalizedTarget && clientPath === normalizedTarget) {
          return client.focus();
        }
        if (!fallbackClient) fallbackClient = client;
      }
      if (fallbackClient) {
        await fallbackClient.focus();
        const fallbackPath = normalizeNotificationPath(fallbackClient.url);
        if (targetUrl && normalizedTarget && fallbackPath !== normalizedTarget) {
          try {
            fallbackClient.postMessage({ type: 'notification-navigate', url: targetUrl });
          } catch (_) {}
          if (typeof fallbackClient.navigate === 'function') {
            try {
              await fallbackClient.navigate(targetUrl);
            } catch (_) {}
          }
        }
        return fallbackClient;
      }
      if (clients.openWindow) return clients.openWindow(targetUrl);
    })
  );
});
