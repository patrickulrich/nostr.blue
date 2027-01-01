#!/usr/bin/env node
// Generate `public/sw-manifest.json` from Dioxus CLI's `.manifest.json`
// (never by globbing `public/assets/*`, because `dx` retains stale hashed files
// across builds).
//
// Output schema:
//   {
//     "generatedAt": "...",
//     "precache": ["/assets/...", ...],
//     "retain": ["/assets/...", ...],
//     "retainPrefixes": ["/assets/nips-dxh.../", ...],
//     "sidecarVersions": { "/cashu-sdk/": "<hash>", ... }
//   }

import fs from 'node:fs';
import path from 'node:path';

const buildDir = path.resolve(
  process.argv[2] || 'target/dx/nostrblue/release/web',
);
const manifestPath = path.join(buildDir, '.manifest.json');
const publicDir = path.join(buildDir, 'public');
const outPath = path.join(publicDir, 'sw-manifest.json');

if (!fs.existsSync(publicDir)) {
  console.error(`[gen-sw-manifest] public directory not found: ${publicDir}`);
  process.exit(1);
}

const precache = new Set();
const retain = new Set();
const retainPrefixes = new Set();
const sidecarVersions = {};

// 1. Parse Dioxus `.manifest.json` for active hashed assets and directories.
if (fs.existsSync(manifestPath)) {
  const raw = JSON.parse(fs.readFileSync(manifestPath, 'utf8'));
  const assetsMap = raw && typeof raw === 'object' ? raw.assets || {} : {};
  for (const entries of Object.values(assetsMap)) {
    if (!Array.isArray(entries)) continue;
    for (const item of entries) {
      const bp = typeof item?.bundled_path === 'string' ? item.bundled_path : '';
      if (!bp || bp.startsWith('../')) continue;
      const diskPath = path.join(publicDir, 'assets', bp);
      const urlPath = `/assets/${bp.replace(/^\/+/, '')}`;
      let stat = null;
      try {
        stat = fs.statSync(diskPath);
      } catch {
        continue;
      }
      if (stat.isDirectory()) {
        const prefix = urlPath.endsWith('/') ? urlPath : `${urlPath}/`;
        retainPrefixes.add(prefix);
      } else {
        retain.add(urlPath);
        if (urlPath.endsWith('.css')) {
          precache.add(urlPath);
        }
      }
    }
  }
} else {
  console.warn(`[gen-sw-manifest] .manifest.json missing at ${manifestPath}; falling back to index.html scan`);
}

// 2. Scan `public/index.html` and entry JS bundles for active entry JS/WASM
//    and deferred wasm-split `module_*.wasm` / `chunk_*.wasm` chunks.
const indexPath = path.join(publicDir, 'index.html');
const assetRegex = /(?:\/\.)?\/assets\/[^"'\s)]+\.(css|js|mjs|wasm)/g;
const relWasmRegex = /["'`]\.?\/?([^"'`\s/)]+\.wasm)["'`]/g;
const normalizeAssetPath = (p) => (p.startsWith('/./') ? p.slice(2) : p);
const publicAssetExists = (urlPath) => {
  const rel = urlPath.replace(/^\/+/, '');
  if (!rel || rel.includes('..')) return false;
  try {
    return fs.statSync(path.join(publicDir, rel)).isFile();
  } catch {
    return false;
  }
};

if (fs.existsSync(indexPath)) {
  const html = fs.readFileSync(indexPath, 'utf8');
  const entryJs = [];
  for (const m of html.match(assetRegex) || []) {
    const norm = normalizeAssetPath(m);
    if (!publicAssetExists(norm)) {
      console.warn(`[gen-sw-manifest] Skipping missing asset referenced by index.html: ${norm}`);
      continue;
    }
    retain.add(norm);
    precache.add(norm);
    if (norm.endsWith('.js') || norm.endsWith('.mjs')) {
      entryJs.push(norm);
    }
  }
  for (const jsUrl of entryJs) {
    const jsDisk = path.join(publicDir, jsUrl.replace(/^\/+/, ''));
    if (!fs.existsSync(jsDisk)) continue;
    const jsText = fs.readFileSync(jsDisk, 'utf8');
    for (const m of jsText.match(assetRegex) || []) {
      const norm = normalizeAssetPath(m);
      if (!publicAssetExists(norm)) {
        continue;
      }
      retain.add(norm);
      const base = path.basename(norm);
      // Never eagerly precache deferred wasm-split chunks; keep only in retain.
      if (!base.startsWith('module_') && !base.startsWith('chunk_')) {
        precache.add(norm);
      }
    }
    let relMatch;
    relWasmRegex.lastIndex = 0;
    while ((relMatch = relWasmRegex.exec(jsText)) !== null) {
      const norm = `/assets/${relMatch[1]}`;
      // Skip non-existent wasm-bindgen default filenames (e.g. `nostrblue_bg.wasm`)
      // when Dioxus bundles a hashed filename like `nostrblue_bg-dxh*.wasm`.
      if (!publicAssetExists(norm)) {
        continue;
      }
      retain.add(norm);
      const base = relMatch[1];
      if (!base.startsWith('module_') && !base.startsWith('chunk_')) {
        precache.add(norm);
      }
    }
  }
}

// 2b. Verify every emitted precache and retain path actually exists on disk
//     so `cache.addAll(manifest.precache)` can never abort SW installation.
const missingEmitted = [];
for (const urlPath of new Set([...precache, ...retain])) {
  if (!publicAssetExists(urlPath)) {
    missingEmitted.push(urlPath);
  }
}
if (missingEmitted.length > 0) {
  console.error(
    `[gen-sw-manifest] Refusing to write manifest with missing files on disk: ${missingEmitted.join(', ')}`,
  );
  process.exit(1);
}

// 3. Record active sidecar version hashes from `public/*-sdk/version.json`.
for (const sidecar of [
  'scruple-sdk',
  'spark-sdk',
  'qr-sdk',
  'marmot-sdk',
  'bch-sdk',
  'btc-sdk',
  'cashu-sdk',
]) {
  const verFile = path.join(publicDir, sidecar, 'version.json');
  if (!fs.existsSync(verFile)) continue;
  try {
    const meta = JSON.parse(fs.readFileSync(verFile, 'utf8'));
    if (meta && typeof meta.hash === 'string' && /^[a-f0-9]{8,64}$/i.test(meta.hash)) {
      sidecarVersions[`/${sidecar}/`] = meta.hash;
    }
  } catch {
    // ignore malformed version.json
  }
}

const manifest = {
  generatedAt: new Date().toISOString(),
  precache: [...precache].sort(),
  retain: [...retain].sort(),
  retainPrefixes: [...retainPrefixes].sort(),
  sidecarVersions,
};

fs.writeFileSync(outPath, `${JSON.stringify(manifest, null, 2)}\n`, 'utf8');
console.log(
  `[gen-sw-manifest] Wrote ${outPath} (precache=${manifest.precache.length}, retain=${manifest.retain.length}, prefixes=${manifest.retainPrefixes.length}, sidecars=${Object.keys(sidecarVersions).length})`,
);
