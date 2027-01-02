// Git Web Worker using isomorphic-git
// Handles git operations off the main thread for nostr.blue

import git from 'isomorphic-git';
import http from 'isomorphic-git/http/web';
import LightningFS from '@isomorphic-git/lightning-fs';
import { Buffer } from 'buffer';

// Required for isomorphic-git
globalThis.Buffer = Buffer;

function sanitizeFilepath(fp) {
    if (typeof fp !== 'string') fp = String(fp);
    const cleaned = fp.split('').filter(c => {
        const code = c.charCodeAt(0);
        return code > 0x1F && code !== 0x7F;
    }).join('');
    const segments = cleaned.split('/');
    if (segments.some(s => s === '..' || s === '.')) {
        throw new Error('Path traversal detected: ' + fp);
    }
    return cleaned;
}

// Initialize virtual filesystem backed by IndexedDB
const fs = new LightningFS('nostr-blue-git-cache');

// CORS proxy for GitHub/GitLab/etc
const CORS_PROXY = 'https://cors.isomorphic-git.org';

// Safety ceilings mirrored with native `git_native.rs` to prevent OOM on
// giant blobs or shared-subtree Git tree bombs.
const MAX_BLOB_BYTES = 10 * 1024 * 1024;
const MAX_TREE_ENTRIES = 50_000;
const MAX_TREE_DEPTH = 64;

/**
 * Resolve a commit OID to its root tree OID.
 */
async function resolveCommitTreeOid(dir, commitOid) {
  const { commit } = await git.readCommit({ fs, dir, oid: commitOid });
  return commit.tree;
}

/**
 * Read the immediate entries of a subtree at `cleanPath` (or root when empty),
 * enforcing depth and entry count caps.
 */
async function readSubtreeAtPath(dir, rootTreeOid, cleanPath) {
  let currentOid = rootTreeOid;
  if (cleanPath) {
    const segments = cleanPath.split('/').filter(Boolean);
    if (segments.length > MAX_TREE_DEPTH) {
      throw new Error(`Directory path exceeds maximum depth (${MAX_TREE_DEPTH})`);
    }
    for (const seg of segments) {
      const { tree } = await git.readTree({ fs, dir, oid: currentOid });
      if (tree.length > MAX_TREE_ENTRIES) {
        throw new Error(`Directory exceeds maximum entry limit (${MAX_TREE_ENTRIES})`);
      }
      const next = tree.find((entry) => entry.path === seg);
      if (!next) {
        throw new Error(`Path not found: '${cleanPath}'`);
      }
      if (next.type !== 'tree') {
        throw new Error(`Path '${cleanPath}' is not a directory`);
      }
      currentOid = next.oid;
    }
  }
  const { tree } = await git.readTree({ fs, dir, oid: currentOid });
  if (tree.length > MAX_TREE_ENTRIES) {
    throw new Error(`Directory exceeds maximum entry limit (${MAX_TREE_ENTRIES})`);
  }
  return tree;
}

/**
 * Recursively collect all blob entries `{ path, oid }` under `rootTreeOid`
 * with strict entry count and depth ceilings (defeats shared-subtree tree bombs).
 */
async function walkTreeBlobsBounded(
  dir,
  rootTreeOid,
  { maxEntries = MAX_TREE_ENTRIES, maxDepth = MAX_TREE_DEPTH } = {}
) {
  const blobs = [];
  let visited = 0;

  async function visit(treeOid, prefix, depth) {
    if (depth > maxDepth) {
      throw new Error(`Repository tree exceeds maximum directory depth (${maxDepth})`);
    }
    const { tree } = await git.readTree({ fs, dir, oid: treeOid });
    for (const entry of tree) {
      visited++;
      if (visited > maxEntries) {
        throw new Error(`Repository tree exceeds maximum entry limit (${maxEntries})`);
      }
      const fullPath = prefix ? `${prefix}/${entry.path}` : entry.path;
      if (entry.type === 'tree') {
        if (depth >= maxDepth) {
          throw new Error(`Repository tree exceeds maximum directory depth (${maxDepth})`);
        }
        await visit(entry.oid, fullPath, depth + 1);
      } else if (entry.type === 'blob') {
        blobs.push({ path: fullPath, oid: entry.oid });
      }
    }
  }

  await visit(rootTreeOid, '', 0);
  return blobs;
}

/**
 * Recursively diff two tree OIDs, short-circuiting unchanged subtrees and
 * unchanged blobs by OID equality BEFORE reading any blob content.
 * Returns `Array<{ path, baseOid, headOid }>`.
 */
async function diffTreesBounded(
  dir,
  baseTreeOid,
  headTreeOid,
  { maxEntries = MAX_TREE_ENTRIES, maxDepth = MAX_TREE_DEPTH } = {}
) {
  const changed = [];
  let visited = 0;

  async function compare(baseOid, headOid, prefix, depth) {
    if (baseOid && headOid && baseOid === headOid) {
      return;
    }
    if (depth > maxDepth) {
      throw new Error(`Repository tree exceeds maximum directory depth (${maxDepth})`);
    }
    const baseEntries = baseOid
      ? (await git.readTree({ fs, dir, oid: baseOid })).tree
      : [];
    const headEntries = headOid
      ? (await git.readTree({ fs, dir, oid: headOid })).tree
      : [];

    const baseMap = new Map();
    for (const e of baseEntries) baseMap.set(e.path, e);
    const headMap = new Map();
    for (const e of headEntries) headMap.set(e.path, e);

    const names = new Set([...baseMap.keys(), ...headMap.keys()]);
    for (const name of names) {
      visited++;
      if (visited > maxEntries) {
        throw new Error(`Repository diff exceeds maximum tree entry limit (${maxEntries})`);
      }
      const b = baseMap.get(name) || null;
      const h = headMap.get(name) || null;
      const fullPath = prefix ? `${prefix}/${name}` : name;

      if (b && h && b.type === h.type && b.oid === h.oid) {
        continue;
      }

      if (b?.type === 'tree' && h?.type === 'tree') {
        if (depth >= maxDepth) {
          throw new Error(`Repository tree exceeds maximum directory depth (${maxDepth})`);
        }
        await compare(b.oid, h.oid, fullPath, depth + 1);
      } else {
        if (b?.type === 'tree') {
          if (depth >= maxDepth) {
            throw new Error(`Repository tree exceeds maximum directory depth (${maxDepth})`);
          }
          await compare(b.oid, null, fullPath, depth + 1);
        }
        if (h?.type === 'tree') {
          if (depth >= maxDepth) {
            throw new Error(`Repository tree exceeds maximum directory depth (${maxDepth})`);
          }
          await compare(null, h.oid, fullPath, depth + 1);
        }
        const bBlobOid = b?.type === 'blob' ? b.oid : null;
        const hBlobOid = h?.type === 'blob' ? h.oid : null;
        if (bBlobOid || hBlobOid) {
          changed.push({ path: fullPath, baseOid: bBlobOid, headOid: hBlobOid });
        }
      }
    }
  }

  await compare(baseTreeOid, headTreeOid, '', 0);
  return changed;
}

/**
 * Resolve a git ref with fallback to default branches
 * First tries the requested ref, then falls back to main/master local branches,
 * then tries remote branches if no local branches exist.
 */
/**
 * Check if a blob appears to be binary by scanning for null bytes
 * in the first 8 KB of data.
 * @param {Uint8Array} uint8Array - The blob content to check
 * @returns {boolean} true if the content appears to be binary
 */
function isBinary(uint8Array) {
  // Detect UTF-32 BOM before UTF-16 (UTF-32 LE starts with 0xFF 0xFE like UTF-16 LE)
  if (uint8Array.length >= 4) {
    if ((uint8Array[0] === 0xFF && uint8Array[1] === 0xFE && uint8Array[2] === 0x00 && uint8Array[3] === 0x00) ||
        (uint8Array[0] === 0x00 && uint8Array[1] === 0x00 && uint8Array[2] === 0xFE && uint8Array[3] === 0xFF)) {
      return false; // UTF-32 text, not binary
    }
  }

  // Detect UTF-16 BOM — these files are text, not binary,
  // but their encoding contains null bytes that would trip the scan below.
  if (uint8Array.length >= 2) {
    if ((uint8Array[0] === 0xFF && uint8Array[1] === 0xFE) ||
        (uint8Array[0] === 0xFE && uint8Array[1] === 0xFF)) {
      return false; // UTF-16 text, not binary
    }
  }

  const scanLen = Math.min(uint8Array.length, 8192);
  for (let i = 0; i < scanLen; i++) {
    if (uint8Array[i] === 0) return true;
  }
  return false;
}

async function resolveRefWithFallback(dir, ref) {
  // Try strict resolution first (including refs/heads/*, refs/remotes/origin/*, refs/tags/*, OIDs)
  try {
    return await resolveStrictRef(dir, ref, /* allowHeadFallback */ false);
  } catch (e) {
    // If HEAD resolution fails, try to find any available branch
    const branches = await git.listBranches({ fs, dir });
    if (branches.length > 0) {
      // Try common default branch names first
      const defaultBranch = branches.find(b => b === 'main')
        || branches.find(b => b === 'master')
        || branches[0];
      return await git.resolveRef({ fs, dir, ref: defaultBranch });
    }

    // No local branches, try remote branches
    const remoteBranches = await git.listBranches({ fs, dir, remote: 'origin' });
    if (remoteBranches.length > 0) {
      const defaultBranch = remoteBranches.find(b => b === 'main')
        || remoteBranches.find(b => b === 'master')
        || remoteBranches[0];
      return await git.resolveRef({ fs, dir, ref: `refs/remotes/origin/${defaultBranch}` });
    }

    throw new Error('No branches found in repository');
  }
}

/**
 * Resolve a specific git ref cleanly across local branches, fetched remote-tracking
 * branches (`refs/remotes/origin/<ref>`), tags (`refs/tags/<ref>`), and commit OIDs
 * (full 40-char or abbreviated hex), without silently substituting an unrelated branch.
 */
async function resolveStrictRef(dir, ref, allowHeadFallback = true) {
  if (!ref || typeof ref !== 'string') {
    throw new Error('Invalid git ref');
  }
  const trimmed = ref.trim();
  if (!trimmed) {
    throw new Error('Empty git ref');
  }

  const candidates = [trimmed];
  if (!trimmed.startsWith('refs/') && trimmed !== 'HEAD') {
    candidates.push(
      `refs/heads/${trimmed}`,
      `refs/remotes/origin/${trimmed}`,
      `refs/tags/${trimmed}`
    );
  }

  let lastErr = null;
  for (const candidate of candidates) {
    try {
      const oid = await git.resolveRef({ fs, dir, ref: candidate });
      if (oid) return oid;
    } catch (e) {
      lastErr = e;
    }
  }

  // Direct full or abbreviated commit OID lookup
  if (/^[0-9a-f]{7,40}$/i.test(trimmed)) {
    const lower = trimmed.toLowerCase();
    if (lower.length === 40) {
      try {
        await git.readCommit({ fs, dir, oid: lower });
        return lower;
      } catch (e) {
        lastErr = e;
      }
    } else {
      try {
        return await git.expandOid({ fs, dir, oid: lower });
      } catch (e) {
        lastErr = e;
      }
    }
  }

  if (allowHeadFallback && trimmed === 'HEAD') {
    return await resolveRefWithFallback(dir, 'HEAD');
  }

  throw new Error(`Could not resolve ref '${ref}': ${lastErr ? lastErr.message : 'not found'}`);
}

// Domains that need CORS proxy (explicit allowlist — never send arbitrary/private
// self-hosted URLs through a third-party proxy).
const NEEDS_PROXY = ['github.com', 'gitlab.com', 'codeberg.org', 'gitea.com'];

// Built-in GRASP servers (have CORS enabled per spec)
const DEFAULT_GRASP_SERVERS = [
  'relay.ngit.dev',
  'gitnostr.com',
  'ngit.danconwaydev.com',
  'git.shakespeare.diy',
  'git-01.uid.ovh',
  'git-02.uid.ovh',
  'git.jb55.com',
];

// Known GRASP servers (initialized from defaults, replaced on update/reset)
let graspServers = new Set(DEFAULT_GRASP_SERVERS);

/**
 * Reject non-HTTPS, credentialed, loopback, RFC1918/link-local/ULA, and local-domain URLs
 * before making outbound git requests or routing through a proxy.
 */
function isPrivateOrLocalHostname(hostname) {
  const h = (hostname || '').toLowerCase().replace(/^\[|\]$/g, '');
  if (!h || h === 'localhost' || h.endsWith('.localhost') || h.endsWith('.local') || h.endsWith('.internal')) {
    return true;
  }
  // IPv6 literals (loopback ::1, ULA fc00::/7, link-local fe80::/10, mapped IPv4, etc.)
  if (h.includes(':')) {
    return true;
  }
  // IPv4 dotted-quad check
  const ipv4 = h.match(/^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/);
  if (ipv4) {
    const [a, b] = [Number(ipv4[1]), Number(ipv4[2])];
    if (
      a === 0 ||
      a === 10 ||
      a === 127 ||
      (a === 100 && b >= 64 && b <= 127) ||
      (a === 169 && b === 254) ||
      (a === 172 && b >= 16 && b <= 31) ||
      (a === 192 && b === 168) ||
      a >= 224
    ) {
      return true;
    }
  }
  return false;
}

function validateGitRemoteUrl(url) {
  if (typeof url !== 'string' || !url.trim()) {
    throw new Error('Invalid git remote URL');
  }
  let parsed;
  try {
    parsed = new URL(url);
  } catch {
    throw new Error('Malformed git remote URL');
  }
  if (parsed.protocol !== 'https:') {
    throw new Error(`Blocked non-HTTPS git remote URL (${parsed.protocol})`);
  }
  if (parsed.username || parsed.password) {
    throw new Error('Blocked git remote URL containing embedded credentials');
  }
  if (isPrivateOrLocalHostname(parsed.hostname)) {
    throw new Error(`Blocked private/local git remote host: ${parsed.hostname}`);
  }
  return parsed;
}

function isAllowlistedProxyHost(hostname) {
  const lower = (hostname || '').toLowerCase();
  return NEEDS_PROXY.some(domain => lower === domain || lower.endsWith('.' + domain));
}

/**
 * Check if a validated public HTTPS URL needs the third-party CORS proxy.
 * Never returns true on invalid URLs or arbitrary/self-hosted domains.
 */
function needsProxy(url) {
  try {
    const parsed = validateGitRemoteUrl(url);
    if (graspServers.has(parsed.hostname.toLowerCase())) return false;
    return isAllowlistedProxyHost(parsed.hostname);
  } catch {
    return false;
  }
}

/**
 * Get CORS proxy URL if needed (strictly for allowlisted public forges).
 */
function getCorsProxy(url) {
  return needsProxy(url) ? CORS_PROXY : undefined;
}

/**
 * Validate directory path to prevent path traversal attacks.
 * Checks for null bytes, '..' sequences, and absolute paths.
 * @param {string} dir - Directory path to validate
 * @throws {Error} If path is invalid
 */
function validateRepoDir(dir) {
  // Type guard: ensure dir is a string before calling string methods
  if (typeof dir !== 'string') {
    throw new Error('Invalid directory path');
  }
  if (!dir || dir.includes('..') || dir.includes('\0')) {
    throw new Error('Invalid directory path');
  }
  // Normalize but preserve leading / for LightningFS absolute paths
  const parts = dir.split('/').filter(p => p && p !== '.');
  const normalized = (dir.startsWith('/') ? '/' : '') + parts.join('/');
  if (normalized === '' || normalized === '/') {
    throw new Error('Invalid repository directory path');
  }
  return normalized;
}

/**
 * Normalize line endings and split content into lines.
 * Replaces CRLF with LF, splits on LF, removes trailing empty element.
 */
function normalizeAndSplit(content) {
  const lines = content.replace(/\r\n?/g, '\n').split('\n');
  if (lines.length > 0 && lines[lines.length - 1] === '') lines.pop();
  return lines;
}

/**
 * Compute an edit script between two line arrays using an LCS-based algorithm.
 * Returns an array of operations: { type: 'equal'|'delete'|'insert', oldIdx, newIdx }
 */
function computeEdits(oldLines, newLines) {
  const N = oldLines.length;
  const M = newLines.length;

  // Both arrays empty — nothing to diff
  if (N === 0 && M === 0) return [];

  // For very large files, fall back to simple line-by-line to avoid memory issues
  if (N + M > 20000) {
    return computeEditsFallback(oldLines, newLines);
  }

  // Myers diff algorithm (forward only, linear space for trace)
  const max = N + M;
  const vSize = 2 * max + 1;
  const v = new Int32Array(vSize);
  v.fill(-1);
  const offset = max;
  v[offset + 1] = 0;

  // Store trace for backtracking
  const trace = [];

  // OOM guard: track cumulative memory from trace snapshots
  const SAFE_TRACE_BYTES = 64 * 1024 * 1024;
  let cumulativeBytes = 0;

  outer:
  for (let d = 0; d <= max; d++) {
    // Check memory before storing trace snapshot
    cumulativeBytes += vSize * 4;
    if (cumulativeBytes > SAFE_TRACE_BYTES) {
      return computeEditsFallback(oldLines, newLines);
    }
    // Save current v state for backtracking
    trace.push(v.slice());

    for (let k = -d; k <= d; k += 2) {
      let x;
      if (k === -d || (k !== d && v[offset + k - 1] < v[offset + k + 1])) {
        x = v[offset + k + 1]; // move down (insert)
      } else {
        x = v[offset + k - 1] + 1; // move right (delete)
      }
      let y = x - k;

      // Follow diagonal (equal lines)
      while (x < N && y < M && oldLines[x] === newLines[y]) {
        x++;
        y++;
      }

      v[offset + k] = x;

      if (x >= N && y >= M) {
        break outer;
      }
    }
  }

  // Backtrack to build edit script
  const edits = [];
  let x = N;
  let y = M;

  for (let d = trace.length - 1; d > 0; d--) {
    const prev = trace[d];
    const k = x - y;

    let prevK;
    if (k === -d || (k !== d && prev[offset + k - 1] < prev[offset + k + 1])) {
      prevK = k + 1; // came from above (insert)
    } else {
      prevK = k - 1; // came from left (delete)
    }

    const prevX = prev[offset + prevK];
    const prevY = prevX - prevK;

    // Diagonal (equal)
    while (x > prevX && y > prevY) {
      x--;
      y--;
      edits.push({ type: 'equal', oldIdx: x, newIdx: y });
    }

    if (x === prevX) {
      // Insert
      y--;
      edits.push({ type: 'insert', newIdx: y });
    } else {
      // Delete
      x--;
      edits.push({ type: 'delete', oldIdx: x });
    }
  }

  // Handle remaining diagonal at d=0
  while (x > 0 && y > 0) {
    x--;
    y--;
    edits.push({ type: 'equal', oldIdx: x, newIdx: y });
  }

  // Handle remaining deletes/inserts at the beginning
  while (x > 0) { x--; edits.push({ type: 'delete', oldIdx: x }); }
  while (y > 0) { y--; edits.push({ type: 'insert', newIdx: y }); }

  edits.reverse();
  return edits;
}

/**
 * Fallback diff for very large files: simple LCS with hash bucketing
 */
function computeEditsFallback(oldLines, newLines) {
  const edits = [];
  let oi = 0, ni = 0;

  // Build a map of new lines for quick lookup
  const newMap = new Map();
  for (let i = 0; i < newLines.length; i++) {
    if (!newMap.has(newLines[i])) newMap.set(newLines[i], []);
    newMap.get(newLines[i]).push(i);
  }

  while (oi < oldLines.length && ni < newLines.length) {
    if (oldLines[oi] === newLines[ni]) {
      edits.push({ type: 'equal', oldIdx: oi, newIdx: ni });
      oi++;
      ni++;
    } else {
      // Look ahead in both to find next match
      let foundOld = -1, foundNew = -1;
      const lookAhead = Math.min(500, Math.max(oldLines.length - oi, newLines.length - ni));

      for (let look = 1; look < lookAhead; look++) {
        if (oi + look < oldLines.length && oldLines[oi + look] === newLines[ni]) {
          foundOld = oi + look;
          break;
        }
      }

      // Use newMap for O(1) lookup of oldLines[oi] in newLines
      const candidates = newMap.get(oldLines[oi]);
      if (candidates) {
        for (const idx of candidates) {
          if (idx > ni) {
            foundNew = idx;
            break;
          }
        }
      }

      if (foundOld >= 0 && (foundNew < 0 || foundOld - oi <= foundNew - ni)) {
        // Delete lines until match
        while (oi < foundOld) {
          edits.push({ type: 'delete', oldIdx: oi });
          oi++;
        }
      } else if (foundNew >= 0) {
        // Insert lines until match
        while (ni < foundNew) {
          edits.push({ type: 'insert', newIdx: ni });
          ni++;
        }
      } else {
        // No nearby match, emit paired delete+insert and advance both indices
        edits.push({ type: 'delete', oldIdx: oi });
        edits.push({ type: 'insert', newIdx: ni });
        oi++;
        ni++;
      }
    }
  }

  // Remaining old lines are deletes
  while (oi < oldLines.length) {
    edits.push({ type: 'delete', oldIdx: oi });
    oi++;
  }
  // Remaining new lines are inserts
  while (ni < newLines.length) {
    edits.push({ type: 'insert', newIdx: ni });
    ni++;
  }

  return edits;
}

/**
 * Generate unified diff hunks from an edit script.
 * @param {Array} edits - Edit operations from computeEdits
 * @param {Array} oldLines - Original file lines
 * @param {Array} newLines - Modified file lines
 * @param {number} contextLines - Number of context lines around changes (default 3)
 * @returns {Array} Array of diff output lines (hunk headers + content)
 */
function generateHunks(edits, oldLines, newLines, contextLines = 3) {
  if (edits.length === 0) return [];

  const output = [];

  // Find change regions (non-equal edits)
  const changes = [];
  for (let i = 0; i < edits.length; i++) {
    if (edits[i].type !== 'equal') {
      changes.push(i);
    }
  }

  if (changes.length === 0) return [];

  // Group changes into hunks (merge when context lines overlap)
  const hunkGroups = [];
  let currentGroup = [changes[0]];

  for (let i = 1; i < changes.length; i++) {
    // Count equal lines between previous change and this one
    let equalCount = 0;
    for (let j = changes[i - 1] + 1; j < changes[i]; j++) {
      if (edits[j].type === 'equal') equalCount++;
    }
    if (equalCount < contextLines * 2) {
      // Merge into current hunk
      currentGroup.push(changes[i]);
    } else {
      hunkGroups.push(currentGroup);
      currentGroup = [changes[i]];
    }
  }
  hunkGroups.push(currentGroup);

  // Generate output for each hunk group
  for (const group of hunkGroups) {
    const firstChange = group[0];
    const lastChange = group[group.length - 1];

    // Find context boundaries
    let startEdit = firstChange;
    let contextBefore = 0;
    for (let i = firstChange - 1; i >= 0 && contextBefore < contextLines; i--) {
      if (edits[i].type === 'equal') {
        startEdit = i;
        contextBefore++;
      }
    }

    let endEdit = lastChange;
    let contextAfter = 0;
    for (let i = lastChange + 1; i < edits.length && contextAfter < contextLines; i++) {
      if (edits[i].type === 'equal') {
        endEdit = i;
        contextAfter++;
      }
    }

    // Compute hunk line numbers
    let oldStart = -1, oldCount = 0;
    let newStart = -1, newCount = 0;
    const hunkLines = [];

    for (let i = startEdit; i <= endEdit; i++) {
      const edit = edits[i];
      if (edit.type === 'equal') {
        if (oldStart === -1) oldStart = edit.oldIdx;
        if (newStart === -1) newStart = edit.newIdx;
        oldCount++;
        newCount++;
        hunkLines.push(` ${oldLines[edit.oldIdx]}`);
      } else if (edit.type === 'delete') {
        if (oldStart === -1) oldStart = edit.oldIdx;
        if (newStart === -1) {
          // Find next equal or insert to determine newStart
          for (let j = i + 1; j <= endEdit; j++) {
            if (edits[j].type === 'equal') { newStart = edits[j].newIdx; break; }
            if (edits[j].type === 'insert') { newStart = edits[j].newIdx; break; }
          }
          if (newStart === -1) newStart = newLines.length;
        }
        oldCount++;
        hunkLines.push(`-${oldLines[edit.oldIdx]}`);
      } else if (edit.type === 'insert') {
        if (newStart === -1) newStart = edit.newIdx;
        if (oldStart === -1) {
          // Find next equal or delete to determine oldStart
          for (let j = i + 1; j <= endEdit; j++) {
            if (edits[j].type === 'equal') { oldStart = edits[j].oldIdx; break; }
            if (edits[j].type === 'delete') { oldStart = edits[j].oldIdx; break; }
          }
          if (oldStart === -1) oldStart = oldLines.length;
        }
        newCount++;
        hunkLines.push(`+${newLines[edit.newIdx]}`);
      }
    }

    // Convert to 1-based line numbers
    // When count is 0, start line is the anchor (line before change point)
    const oldStartLine = oldCount === 0 ? oldStart : oldStart + 1;
    const newStartLine = newCount === 0 ? newStart : newStart + 1;

    output.push(`@@ -${oldStartLine},${oldCount} +${newStartLine},${newCount} @@`);
    output.push(...hunkLines);
  }

  return output;
}

async function deleteDirRecursive(path) {
  const stat = await fs.promises.stat(path).catch(() => null);
  if (!stat) return;
  if (stat.isDirectory()) {
    const files = await fs.promises.readdir(path);
    for (const file of files) {
      await deleteDirRecursive(`${path}/${file}`);
    }
    await fs.promises.rmdir(path).catch(() => {});
  } else {
    await fs.promises.unlink(path).catch(() => {});
  }
}

function isLikelyCorsOrNetworkError(err) {
  const msg = String(err?.message || err || '').toLowerCase();
  return (
    err?.name === 'TypeError' ||
    msg.includes('failed to fetch') ||
    msg.includes('networkerror') ||
    msg.includes('cors') ||
    msg.includes('load failed')
  );
}

/**
 * RPC methods exposed to main thread
 */
const methods = {
  /**
   * Clone a repository (shallow by default for browsing).
   * Automatically retries via CORS proxy if a direct clone of a self-hosted forge fails with CORS,
   * and cleans up any partial directory on failure/timeout.
   */
  async clone({ url, dir, depth = 1, timeout = 60000 }) {
    dir = validateRepoDir(dir);
    const parsedUrl = validateGitRemoteUrl(url);

    console.log(`[GitWorker] Cloning ${parsedUrl.origin}${parsedUrl.pathname} to ${dir} (depth: ${depth}, timeout: ${timeout}ms)`);

    const controller = new AbortController();
    const timeoutId = setTimeout(() => {
      console.warn(`[GitWorker] Clone timed out after ${timeout}ms`);
      controller.abort();
    }, timeout);

    const runClone = async (corsProxy) => {
      await git.clone({
        fs,
        http,
        dir,
        url,
        corsProxy,
        depth,
        singleBranch: true,
        signal: controller.signal,
        onProgress: (progress) => {
          self.postMessage({
            type: 'progress',
            phase: progress.phase,
            loaded: progress.loaded,
            total: progress.total,
          });
        },
      });
    };

    try {
      const initialProxy = getCorsProxy(url);
      try {
        await runClone(initialProxy);
      } catch (firstErr) {
        // Only fall back to the third-party CORS proxy for explicitly allowlisted
        // public forges — never leak arbitrary/self-hosted URLs to a third party.
        if (
          !initialProxy &&
          isAllowlistedProxyHost(parsedUrl.hostname) &&
          isLikelyCorsOrNetworkError(firstErr) &&
          firstErr?.name !== 'AbortError'
        ) {
          console.warn(`[GitWorker] Direct clone failed (${firstErr.message}), retrying via CORS proxy`);
          await deleteDirRecursive(dir).catch(() => {});
          await runClone(CORS_PROXY);
        } else {
          throw firstErr;
        }
      }

      console.log(`[GitWorker] Clone complete: ${dir}`);
      return { success: true };
    } catch (e) {
      await deleteDirRecursive(dir).catch(() => {});
      if (e.name === 'AbortError') {
        throw new Error(`Clone operation timed out after ${timeout / 1000}s`);
      }
      throw e;
    } finally {
      clearTimeout(timeoutId);
    }
  },

  /**
   * On-demand fetch of an additional branch/tag/ref or deeper commit history.
   */
  async fetchRef({ url, dir, ref, depth = 30 }) {
    dir = validateRepoDir(dir);
    const parsedUrl = validateGitRemoteUrl(url);
    const runFetch = async (corsProxy) => {
      await git.fetch({
        fs,
        http,
        dir,
        url,
        ref,
        depth,
        singleBranch: Boolean(ref),
        corsProxy,
      });
    };
    const initialProxy = getCorsProxy(url);
    try {
      await runFetch(initialProxy);
    } catch (firstErr) {
      if (
        !initialProxy &&
        isAllowlistedProxyHost(parsedUrl.hostname) &&
        isLikelyCorsOrNetworkError(firstErr)
      ) {
        await runFetch(CORS_PROXY);
      } else {
        throw firstErr;
      }
    }
    return { success: true };
  },

  /**
   * List remote server refs (branches/tags) without full clone.
   */
  async listRemoteRefs({ url }) {
    const parsedUrl = validateGitRemoteUrl(url);
    const runList = async (corsProxy) =>
      await git.listServerRefs({ http, url, corsProxy });
    const initialProxy = getCorsProxy(url);
    try {
      return await runList(initialProxy);
    } catch (firstErr) {
      if (
        !initialProxy &&
        isAllowlistedProxyHost(parsedUrl.hostname) &&
        isLikelyCorsOrNetworkError(firstErr)
      ) {
        return await runList(CORS_PROXY);
      }
      throw firstErr;
    }
  },

  /**
   * List files in a directory at a given ref
   */
  async listFiles({ dir, ref = 'HEAD', path = '' }) {
    // Validate and normalize directory path to prevent path traversal attacks
    dir = validateRepoDir(dir);

    const cleanPath = path ? sanitizeFilepath(path).replace(/^\/+|\/+$/g, '') : '';
    const commitOid = await resolveStrictRef(dir, ref);
    const rootTreeOid = await resolveCommitTreeOid(dir, commitOid);
    const tree = await readSubtreeAtPath(dir, rootTreeOid, cleanPath);

    const entries = tree.map((entry) => ({
      name: entry.path,
      type: entry.type === 'tree' ? 'tree' : 'blob',
      path: cleanPath ? `${cleanPath}/${entry.path}` : entry.path,
    }));

    // Sort: directories first, then alphabetically
    return entries.sort((a, b) => {
      if (a.type !== b.type) return a.type === 'tree' ? -1 : 1;
      return a.name.localeCompare(b.name);
    });
  },

  /**
   * Read file content at a given ref
   */
  async readFileBytes({ dir, ref = 'HEAD', filepath }) {
    dir = validateRepoDir(dir);

    if (typeof filepath !== 'string') throw new Error('Invalid filepath type: ' + typeof filepath);
    if (filepath.split('').some(c => { const code = c.charCodeAt(0); return code <= 0x1F || code === 0x7F; })) {
      throw new Error(`Filepath contains control characters: ${sanitizeFilepath(filepath)}`);
    }

    const cleanPath = sanitizeFilepath(filepath);
    const commitOid = await resolveStrictRef(dir, ref);

    try {
      const { blob } = await git.readBlob({
        fs,
        dir,
        oid: commitOid,
        filepath: cleanPath,
      });
      if (blob.byteLength > MAX_BLOB_BYTES) {
        throw new Error(
          `File '${cleanPath}' exceeds maximum readable size (${blob.byteLength} > ${MAX_BLOB_BYTES} bytes)`
        );
      }
      // Return an owned Uint8Array so postMessage transfers its underlying
      // ArrayBuffer without 8x JS Number-array allocation overhead.
      const bytes = new Uint8Array(blob.byteLength);
      bytes.set(blob);
      return bytes;
    } catch (e) {
      throw new Error(`Could not read file bytes '${cleanPath}': ${e.message}`);
    }
  },

  async readFile({ dir, ref = 'HEAD', filepath }) {
    // Validate and normalize directory path to prevent path traversal attacks
    dir = validateRepoDir(dir);

    if (typeof filepath !== 'string') throw new Error('Invalid filepath type: ' + typeof filepath);
    // Reject filepaths containing control characters before sanitization
    if (filepath.split('').some(c => { const code = c.charCodeAt(0); return code <= 0x1F || code === 0x7F; })) {
      throw new Error(`Filepath contains control characters: ${sanitizeFilepath(filepath)}`);
    }

    const cleanPath = sanitizeFilepath(filepath);
    const commitOid = await resolveStrictRef(dir, ref);

    try {
      const { blob } = await git.readBlob({
        fs,
        dir,
        oid: commitOid,
        filepath: cleanPath,
      });
      if (blob.byteLength > MAX_BLOB_BYTES) {
        throw new Error(
          `File '${cleanPath}' exceeds maximum readable size (${blob.byteLength} > ${MAX_BLOB_BYTES} bytes)`
        );
      }
      return new TextDecoder().decode(blob);
    } catch (e) {
      throw new Error(`Could not read file '${cleanPath}': ${e.message}`);
    }
  },

  /**
   * Get commit log
   */
  async log({ dir, ref = 'HEAD', depth = 50 }) {
    // Validate and normalize directory path to prevent path traversal attacks
    dir = validateRepoDir(dir);

    let commits;
    try {
      const commitOid = await resolveStrictRef(dir, ref);
      commits = await git.log({ fs, dir, ref: commitOid, depth });
    } catch (e) {
      throw new Error(`Could not get log for ref '${ref}': ${e.message}`);
    }
    return commits.map((c) => ({
      oid: c.oid,
      message: c.commit.message,
      author: c.commit.author.name,
      email: c.commit.author.email,
      timestamp: c.commit.author.timestamp,
      parent: c.commit.parent[0] || null,
      parents: Array.isArray(c.commit.parent) ? c.commit.parent : [],
    }));
  },

  /**
   * List branches (local + remote origin deduplicated)
   */
  async branches({ dir }) {
    dir = validateRepoDir(dir);
    const local = await git.listBranches({ fs, dir }).catch(() => []);
    const remote = await git.listBranches({ fs, dir, remote: 'origin' }).catch(() => []);
    const merged = new Set(local);
    for (const r of remote) {
      if (r && r !== 'HEAD') merged.add(r);
    }
    return Array.from(merged);
  },

  /**
   * List tags
   */
  async tags({ dir }) {
    dir = validateRepoDir(dir);
    const tags = await git.listTags({ fs, dir }).catch(() => []);
    return tags.reverse();
  },

  /**
   * Get current branch
   */
  async currentBranch({ dir }) {
    dir = validateRepoDir(dir);
    return await git.currentBranch({ fs, dir });
  },

  /**
   * Check if a valid cloned repo exists in cache (verifies resolvable HEAD/branch)
   */
  async status({ dir }) {
    dir = validateRepoDir(dir);
    try {
      await resolveRefWithFallback(dir, 'HEAD');
      return { exists: true };
    } catch {
      return { exists: false };
    }
  },

  /**
   * Get detailed commit info + unified diff against first parent (or empty tree)
   */
  async commitDetail({ dir, sha }) {
    dir = validateRepoDir(dir);
    const oid = await resolveStrictRef(dir, sha, /* allowHeadFallback */ false);
    const { commit } = await git.readCommit({ fs, dir, oid });
    const parents = Array.isArray(commit.parent) ? commit.parent : [];
    let diff = '';
    if (parents.length > 0) {
      try {
        diff = await methods.diff({ dir, base: parents[0], head: oid });
      } catch (e) {
        console.warn(`[GitWorker] Could not diff parent ${parents[0]}..${oid}:`, e);
      }
    } else {
      // Root commit: emit added files (bounded to prevent OOM on large initial imports)
      const MAX_ROOT_DIFF_BYTES = 4 * 1024 * 1024;
      const MAX_ROOT_BLOB_BYTES = Math.min(256 * 1024, MAX_BLOB_BYTES);
      const blobs = await walkTreeBlobsBounded(dir, commit.tree, {
        maxEntries: MAX_TREE_ENTRIES,
        maxDepth: MAX_TREE_DEPTH,
      });
      const parts = [];
      let totalRootBytes = 0;
      for (const entry of blobs.slice(0, 60)) {
        if (totalRootBytes >= MAX_ROOT_DIFF_BYTES) {
          parts.push('... root commit diff truncated (size limit reached) ...');
          break;
        }
        const safePath = sanitizeFilepath(entry.path);
        try {
          const { blob } = await git.readBlob({ fs, dir, oid: entry.oid });
          if (blob.byteLength <= MAX_ROOT_BLOB_BYTES && !isBinary(blob)) {
            const lines = normalizeAndSplit(new TextDecoder().decode(blob));
            parts.push(`diff --git a/${safePath} b/${safePath}`);
            parts.push('new file mode 100644');
            parts.push('--- /dev/null');
            parts.push(`+++ b/${safePath}`);
            parts.push(`@@ -0,0 +1,${lines.length} @@`);
            for (const line of lines) {
              parts.push(`+${line}`);
              totalRootBytes += line.length + 2;
            }
          }
        } catch {}
      }
      diff = parts.join('\n');
    }
    return {
      oid,
      message: commit.message,
      author: commit.author.name,
      email: commit.author.email,
      timestamp: commit.author.timestamp,
      parents,
      diff,
    };
  },

  /**
   * List all file paths recursively (flat list for fuzzy finder)
   */
  async listAllPaths({ dir, ref: gitRef = 'HEAD' }) {
    // Validate and normalize directory path to prevent path traversal attacks
    dir = validateRepoDir(dir);

    const commitOid = await resolveStrictRef(dir, gitRef);
    const rootTreeOid = await resolveCommitTreeOid(dir, commitOid);
    const blobs = await walkTreeBlobsBounded(dir, rootTreeOid, {
      maxEntries: MAX_TREE_ENTRIES,
      maxDepth: MAX_TREE_DEPTH,
    });
    return blobs.map((entry) => entry.path);
  },

  /**
   * Compare two refs and generate a unified diff
   * Walks both trees by OID (skipping unchanged subtrees and blobs) and diffs changed files.
   */
  async diff({ dir, base, head }) {
    dir = validateRepoDir(dir);

    if (!base || typeof base !== 'string') {
      throw new Error('Invalid base ref: must be a non-empty string');
    }
    if (!head || typeof head !== 'string') {
      throw new Error('Invalid head ref: must be a non-empty string');
    }

    // Maximum single-blob size (2 MB, capped by MAX_BLOB_BYTES), aggregate output
    // size (8 MB), and file count to prevent worker OOM when diffing huge repositories.
    const MAX_DIFF_BYTES = Math.min(2 * 1024 * 1024, MAX_BLOB_BYTES);
    const MAX_TOTAL_DIFF_BYTES = 8 * 1024 * 1024;
    const MAX_DIFF_FILES = 250;

    let baseOid, headOid;
    try {
      baseOid = await resolveStrictRef(dir, base);
    } catch (e) {
      throw new Error(`Could not resolve base ref '${base}': ${e.message}`);
    }
    try {
      headOid = await resolveStrictRef(dir, head);
    } catch (e) {
      throw new Error(`Could not resolve head ref '${head}': ${e.message}`);
    }

    const baseTreeOid = await resolveCommitTreeOid(dir, baseOid);
    const headTreeOid = await resolveCommitTreeOid(dir, headOid);
    const changedBlobs = await diffTreesBounded(dir, baseTreeOid, headTreeOid, {
      maxEntries: MAX_TREE_ENTRIES,
      maxDepth: MAX_TREE_DEPTH,
    });

    const diffParts = [];
    let totalDiffBytes = 0;
    let diffedFiles = 0;
    const pushPart = (line) => {
      diffParts.push(line);
      totalDiffBytes += line.length + 1;
    };

    for (const change of changedBlobs) {
      const filepath = change.path;
      if (diffedFiles >= MAX_DIFF_FILES || totalDiffBytes >= MAX_TOTAL_DIFF_BYTES) {
        diffParts.push(
          `... diff truncated after ${diffedFiles} changed file(s) (limit: ${MAX_DIFF_FILES} files / ${MAX_TOTAL_DIFF_BYTES / (1024 * 1024)} MiB) ...`
        );
        break;
      }
      const safePath = sanitizeFilepath(filepath);
      let baseContent = null;
      let headContent = null;
      let baseSkipReason = null;
      let headSkipReason = null;
      const inBase = Boolean(change.baseOid);
      const inHead = Boolean(change.headOid);

      if (inBase) {
        try {
          const { blob } = await git.readBlob({ fs, dir, oid: change.baseOid });
          if (blob.byteLength > MAX_DIFF_BYTES) {
            baseSkipReason = 'File too large to diff';
          } else if (isBinary(blob)) {
            baseSkipReason = 'Binary file';
          } else {
            baseContent = new TextDecoder().decode(blob);
          }
        } catch (e) {
          console.warn(`[GitWorker] Could not read base blob for '${filepath}': ${e.message}`, e);
          baseSkipReason = `Could not read base blob: ${e.message}`;
        }
      }

      if (inHead) {
        try {
          const { blob } = await git.readBlob({ fs, dir, oid: change.headOid });
          if (blob.byteLength > MAX_DIFF_BYTES) {
            headSkipReason = 'File too large to diff';
          } else if (isBinary(blob)) {
            headSkipReason = 'Binary file';
          } else {
            headContent = new TextDecoder().decode(blob);
          }
        } catch (e) {
          console.warn(`[GitWorker] Could not read head blob for '${filepath}': ${e.message}`, e);
          headSkipReason = `Could not read head blob: ${e.message}`;
        }
      }

      if (baseSkipReason && headSkipReason) {
        // If file exists in both refs with same skip reason, it's unchanged - skip it
        if (inBase && inHead && baseSkipReason === headSkipReason) continue;
        diffedFiles++;
        pushPart(`diff --git a/${safePath} b/${safePath}`);
        pushPart(`--- a/${safePath}`);
        pushPart(`+++ b/${safePath}`);
        pushPart(`File skipped: ${baseSkipReason}`);
        continue;
      }
      if (baseSkipReason || headSkipReason) {
        diffedFiles++;
        pushPart(`diff --git a/${safePath} b/${safePath}`);
        pushPart(inBase ? `--- a/${safePath}` : `--- /dev/null`);
        pushPart(inHead ? `+++ b/${safePath}` : `+++ /dev/null`);
        if (baseSkipReason) pushPart(`Base file skipped: ${baseSkipReason}`);
        if (headSkipReason) pushPart(`Head file skipped: ${headSkipReason}`);
        continue;
      }

      // Skip unchanged files
      if (baseContent === headContent) continue;

      diffedFiles++;
      // Generate unified diff header
      if (baseContent === null) {
        // New file
        const lines = normalizeAndSplit(headContent);
        pushPart(`diff --git a/${safePath} b/${safePath}`);
        pushPart('new file mode 100644');
        pushPart(`--- /dev/null`);
        pushPart(`+++ b/${safePath}`);
        pushPart(`@@ -0,0 +1,${lines.length} @@`);
        for (const line of lines) {
          pushPart(`+${line}`);
          if (totalDiffBytes >= MAX_TOTAL_DIFF_BYTES) break;
        }
      } else if (headContent === null) {
        // Deleted file
        const lines = normalizeAndSplit(baseContent);
        pushPart(`diff --git a/${safePath} b/${safePath}`);
        pushPart('deleted file mode 100644');
        pushPart(`--- a/${safePath}`);
        pushPart(`+++ /dev/null`);
        pushPart(`@@ -1,${lines.length} +0,0 @@`);
        for (const line of lines) {
          pushPart(`-${line}`);
          if (totalDiffBytes >= MAX_TOTAL_DIFF_BYTES) break;
        }
      } else {
        // Modified file - proper unified diff with LCS algorithm
        const baseLines = normalizeAndSplit(baseContent);
        const headLines = normalizeAndSplit(headContent);

        // Compute edit script using LCS (Myers-like O(ND) diff)
        const edits = computeEdits(baseLines, headLines);
        // Generate unified diff hunks with 3 lines of context
        const hunks = generateHunks(edits, baseLines, headLines, 3);
        if (hunks.length > 0) {
          pushPart(`diff --git a/${safePath} b/${safePath}`);
          pushPart(`--- a/${safePath}`);
          pushPart(`+++ b/${safePath}`);
          for (const hunk of hunks) {
            pushPart(hunk);
            if (totalDiffBytes >= MAX_TOTAL_DIFF_BYTES) break;
          }
        }
      }
    }

    return diffParts.join('\n');
  },

  /**
   * Delete a cached repo
   */
  async deleteRepo({ dir }) {
    try {
      dir = validateRepoDir(dir);
    } catch (e) {
      return { success: false, error: e.message };
    }

    try {
      await deleteDirRecursive(dir);
      return { success: true };
    } catch (error) {
      return { success: false, error: error.message };
    }
  },
};

// RPC message handler
self.onmessage = async (e) => {
  const data = e.data;

  // Handle GRASP server reset on logout / account switch (non-RPC message)
  if (data.type === 'resetGraspServers') {
    graspServers = new Set(DEFAULT_GRASP_SERVERS);
    console.log('[GitWorker] Reset GRASP servers to defaults');
    return;
  }

  // Handle GRASP server updates (non-RPC message): rebuild from defaults so removed/prior-account servers never linger
  if (data.type === 'updateGraspServers' && Array.isArray(data.servers)) {
    const hostnameRegex = /^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)*$/i;
    const nextServers = new Set(DEFAULT_GRASP_SERVERS);
    data.servers.forEach(server => {
      const lower = typeof server === 'string' ? server.trim().toLowerCase() : '';
      const isCentralizedForge = NEEDS_PROXY.some(d => lower === d || lower.endsWith('.' + d));
      if (lower && hostnameRegex.test(lower) && !isCentralizedForge && !isPrivateOrLocalHostname(lower)) {
        nextServers.add(lower);
      } else {
        console.warn('[GitWorker] Invalid or blocked GRASP server ignored:', server);
      }
    });
    graspServers = nextServers;
    console.log('[GitWorker] Updated GRASP servers:', [...graspServers]);
    return;
  }

  // Standard RPC handling
  const { id, method, params } = data;

  try {
    if (!methods[method]) {
      throw new Error(`Unknown method: ${method}`);
    }

    const result = await methods[method](params);
    if (result instanceof Uint8Array && result.buffer instanceof ArrayBuffer) {
      self.postMessage({ id, type: 'result', result }, [result.buffer]);
    } else {
      self.postMessage({ id, type: 'result', result });
    }
  } catch (error) {
    console.error(`[GitWorker] Error in ${method}:`, error);
    self.postMessage({ id, type: 'error', error: error.message });
  }
};

// Signal that worker is ready
self.postMessage({ type: 'ready' });
console.log('[GitWorker] Worker initialized');
