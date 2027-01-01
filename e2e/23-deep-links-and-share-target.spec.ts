import {
  test,
  expect,
  e2ePath,
  signInWithNsec,
  gotoAndUnlock,
} from './fixtures';
import fs from 'node:fs';
import path from 'node:path';

// Valid 1x1 transparent PNG (67 bytes) for CacheStorage PWA share_target tests.
const TINY_PNG_BASE64 =
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=';

async function seedShareCacheBatch(
  page: import('@playwright/test').Page,
  batch: {
    id: string;
    title?: string | null;
    text?: string | null;
    url?: string | null;
    files?: Array<{ name: string; mimeType: string; base64: string }>;
  },
) {
  await page.evaluate(async (spec) => {
    const cache = await caches.open('nostr-blue-share-v1');
    const fileMetas = [];
    const files = spec.files || [];
    for (let i = 0; i < files.length; i++) {
      const f = files[i];
      const bin = atob(f.base64);
      const bytes = new Uint8Array(bin.length);
      for (let j = 0; j < bin.length; j++) bytes[j] = bin.charCodeAt(j);
      const cacheKey = `/__share__/${spec.id}/file/${i}`;
      await cache.put(
        new Request(cacheKey),
        new Response(bytes, {
          headers: {
            'Content-Type': f.mimeType,
            'Content-Length': String(bytes.byteLength),
          },
        }),
      );
      fileMetas.push({
        id: `f_${i}`,
        name: f.name,
        mimeType: f.mimeType,
        sizeBytes: bytes.byteLength,
        cacheKey,
        error: null,
      });
    }
    const meta = {
      id: spec.id,
      createdAt: Date.now(),
      title: spec.title ?? null,
      text: spec.text ?? null,
      url: spec.url ?? null,
      files: fileMetas,
    };
    await cache.put(
      new Request(`/__share__/${spec.id}/meta.json`),
      new Response(JSON.stringify(meta), {
        headers: { 'Content-Type': 'application/json' },
      }),
    );
  }, batch);
}

test('manifest.json, .well-known/assetlinks.json, and sw.js expose valid deep-link & share metadata', async ({
  request,
}) => {
  // 1. PWA manifest.json
  const manifestRes = await request.get('/manifest.json');
  expect(manifestRes.status()).toBe(200);
  const manifest = await manifestRes.json();

  expect(manifest.share_target).toBeTruthy();
  expect(manifest.share_target.action).toBe('/share-target');
  expect(manifest.share_target.method).toBe('POST');
  expect(manifest.share_target.enctype).toBe('multipart/form-data');
  expect(manifest.share_target.params.title).toBe('title');
  expect(manifest.share_target.params.text).toBe('text');
  expect(manifest.share_target.params.url).toBe('url');
  expect(Array.isArray(manifest.share_target.params.files)).toBe(true);
  expect(manifest.share_target.params.files[0].name).toBe('media');

  expect(Array.isArray(manifest.shortcuts)).toBe(true);
  expect(manifest.shortcuts.length).toBeGreaterThanOrEqual(5);
  const shortcutUrls = manifest.shortcuts.map((s: { url: string }) => s.url);
  expect(shortcutUrls).toEqual(
    expect.arrayContaining(['/notes/new', '/dms', '/photos/new', '/blossom', '/webbookmarks']),
  );
  for (const s of manifest.shortcuts) {
    expect(s.icons?.[0]?.src).toBe('/icons/icon-192.png');
  }

  expect(Array.isArray(manifest.protocol_handlers)).toBe(true);
  expect(manifest.protocol_handlers).toEqual(
    expect.arrayContaining([{ protocol: 'web+nostr', url: '/open?uri=%s' }]),
  );

  // 2. Android App Links assetlinks.json (FOSS package required; Play Store optional)
  const assetLinksRes = await request.get('/.well-known/assetlinks.json');
  expect(assetLinksRes.status()).toBe(200);
  expect(assetLinksRes.headers()['content-type'] || '').toContain('application/json');
  const assetLinks = await assetLinksRes.json();
  expect(Array.isArray(assetLinks)).toBe(true);
  expect(assetLinks.length).toBeGreaterThanOrEqual(1);
  const pkgs = assetLinks.map(
    (entry: { target?: { package_name?: string } }) => entry.target?.package_name,
  );
  expect(pkgs).toContain('com.nostr.blue.foss');
  const sha256Re = /^([0-9A-F]{2}:){31}[0-9A-F]{2}$/;
  for (const entry of assetLinks as Array<{
    target?: { package_name?: string; sha256_cert_fingerprints?: string[] };
  }>) {
    const fps = entry.target?.sha256_cert_fingerprints ?? [];
    expect(fps.length).toBeGreaterThanOrEqual(1);
    for (const fp of fps) {
      expect(fp).not.toContain('REPLACE_WITH_');
      expect(fp).toMatch(sha256Re);
    }
  }

  // 3. SW share_target + /.well-known bypass + /__share__ isolation guards
  const swSource = fs.readFileSync(path.resolve(process.cwd(), 'public/sw.js'), 'utf8');
  expect(swSource).toContain("SHARE_CACHE_NAME = 'nostr-blue-share-v1'");
  expect(swSource).toContain("postPath === '/share-target'");
  expect(swSource).toContain("pathname.startsWith('/.well-known/')");
  expect(swSource).toContain("pathname.startsWith('/__share__/')");
});

test('/open handles web+nostr: links and blocks private key URIs without echoing them', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });
  const { accounts } = await relay.fixtures();

  // Valid npub URI redirects cleanly to /:npub
  const npubUri = encodeURIComponent(`web+nostr:${accounts.alice.npub}`);
  await page.goto(e2ePath(`/open?uri=${npubUri}`));
  await expect(page).toHaveURL(new RegExp(`/${accounts.alice.npub}`), { timeout: 20_000 });
  await expect(page.locator('main, nav, aside').first()).toBeVisible({ timeout: 20_000 });

  // Private key URI is blocked and NEVER echoed back in page text
  const nsecUri = encodeURIComponent(`web+nostr:${accounts.alice.nsec}`);
  await page.goto(e2ePath(`/open?uri=${nsecUri}`));
  await expect(page.getByText('Private Key Blocked', { exact: true })).toBeVisible({
    timeout: 20_000,
  });
  const bodyText = await page.evaluate(() => document.body.innerText);
  expect(bodyText).not.toContain(accounts.alice.nsec);

  // Unsupported nrelay URI renders friendly notice
  const nrelayUri = encodeURIComponent('nostr:nrelay1qqqqqqqqqq');
  await page.goto(e2ePath(`/open?uri=${nrelayUri}`));
  await expect(page.getByText('Unsupported Relay Link', { exact: true })).toBeVisible({
    timeout: 20_000,
  });

  expect(fatalErrors).toEqual([]);
});

test('/share preserves link payload across sign-in and routes to Note Composer and Web Bookmarks', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });
  const { accounts } = await relay.fixtures();

  const shareUrl =
    '/share?title=' +
    encodeURIComponent('Rust Edition Guide') +
    '&text=' +
    encodeURIComponent('Worth reading') +
    '&url=' +
    encodeURIComponent('https://doc.rust-lang.org/edition-guide/');

  await page.goto(e2ePath(shareUrl));
  await expect(page.getByText('Share to nostr.blue', { exact: true })).toBeVisible({
    timeout: 20_000,
  });
  await expect(page.getByText('Rust Edition Guide')).toBeVisible();
  await expect(page.getByText('https://doc.rust-lang.org/edition-guide/')).toBeVisible();

  // Signed-out gate disables publish destinations while preserving the payload
  const noteBtn = page.getByRole('button', { name: /New Note/i }).first();
  await expect(noteBtn).toBeDisabled();

  // Sign in inline without losing the staged share
  await page.getByRole('button', { name: 'Sign In', exact: true }).first().click();
  await signInWithNsec(page, accounts.alice.nsec);

  // Still on /share with destination unlocked
  await expect(page.getByText('Rust Edition Guide')).toBeVisible({ timeout: 15_000 });
  await expect(noteBtn).toBeEnabled({ timeout: 15_000 });

  // 1. Route to Note Composer
  await noteBtn.click();
  await expect(page).toHaveURL(/\/notes\/new/, { timeout: 15_000 });
  const textarea = page.locator('textarea').first();
  await expect(textarea).toBeVisible({ timeout: 15_000 });
  const val = await textarea.inputValue();
  expect(val).toContain('Rust Edition Guide');
  expect(val).toContain('https://doc.rust-lang.org/edition-guide/');

  // 2. Route to Web Bookmarks prefilled modal
  await gotoAndUnlock(
    page,
    '/share?title=' +
      encodeURIComponent('Nostr Protocol') +
      '&url=' +
      encodeURIComponent('https://nostr.com'),
  );
  const webBookmarkBtn = page.getByRole('button', { name: /Save Web Bookmark/i }).first();
  await expect(webBookmarkBtn).toBeEnabled({ timeout: 15_000 });
  await webBookmarkBtn.click();
  await expect(page).toHaveURL(/\/webbookmarks/, { timeout: 15_000 });
  await expect(page.getByText('Save Web Link', { exact: true })).toBeVisible({
    timeout: 15_000,
  });
  const urlField = page.locator('input[type="url"][value="https://nostr.com"], input[placeholder*="example.com"]').first();
  await expect(urlField).toHaveValue('https://nostr.com', { timeout: 10_000 });

  expect(fatalErrors).toEqual([]);
});

test('PWA CacheStorage media batch routes cleanly into Photos, Blossom UploadSheet, and DMs staging', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });
  const { accounts } = await relay.fixtures();

  // Sign in first on /welcome
  await page.goto(e2ePath('/welcome'));
  await signInWithNsec(page, accounts.alice.nsec);

  // 1. Image share -> PhotoNew
  await seedShareCacheBatch(page, {
    id: 'e2e-photo-1',
    title: 'Sunset Shot',
    text: 'Shared from gallery',
    files: [{ name: 'sunset.png', mimeType: 'image/png', base64: TINY_PNG_BASE64 }],
  });
  await gotoAndUnlock(page, '/share?id=e2e-photo-1');
  await expect(page.getByText('sunset.png')).toBeVisible({ timeout: 20_000 });
  const photoBtn = page.getByRole('button', { name: /Share Photo/i }).first();
  await expect(photoBtn).toBeEnabled({ timeout: 15_000 });
  await photoBtn.click();
  await expect(page).toHaveURL(/\/photos\/new/, { timeout: 15_000 });
  await expect(page.getByRole('button', { name: /Post Photo/i }).first()).toBeEnabled({
    timeout: 15_000,
  });

  // 2. File share -> Blossom UploadSheet
  await seedShareCacheBatch(page, {
    id: 'e2e-blossom-1',
    files: [{ name: 'blossom-share.png', mimeType: 'image/png', base64: TINY_PNG_BASE64 }],
  });
  await gotoAndUnlock(page, '/share?id=e2e-blossom-1');
  await expect(page.getByText('blossom-share.png')).toBeVisible({ timeout: 20_000 });
  const blossomBtn = page.getByRole('button', { name: /Upload to Blossom/i }).first();
  await expect(blossomBtn).toBeEnabled({ timeout: 15_000 });
  await blossomBtn.click();
  await expect(page).toHaveURL(/\/blossom/, { timeout: 15_000 });
  await expect(page.getByText('blossom-share.png')).toBeVisible({ timeout: 15_000 });

  // 3. Text + image share -> DMs staging banner + New Recipient (no auto-send)
  await seedShareCacheBatch(page, {
    id: 'e2e-dm-1',
    text: 'Check this private photo',
    files: [{ name: 'secret.png', mimeType: 'image/png', base64: TINY_PNG_BASE64 }],
  });
  await gotoAndUnlock(page, '/share?id=e2e-dm-1');
  const dmBtn = page.getByRole('button', { name: /Send via Direct Message/i }).first();
  await expect(dmBtn).toBeEnabled({ timeout: 15_000 });
  await dmBtn.click();
  await expect(page).toHaveURL(/\/dms/, { timeout: 15_000 });
  await expect(page.getByText('Sharing to Direct Message', { exact: false })).toBeVisible({
    timeout: 15_000,
  });
  await page.getByRole('button', { name: 'New Recipient', exact: true }).click();
  await expect(page.getByRole('heading', { name: 'New Message', exact: true })).toBeVisible({
    timeout: 15_000,
  });
  await expect(page.getByText('secret.png')).toBeVisible({ timeout: 10_000 });
  const dmTextarea = page.locator('textarea').first();
  await expect(dmTextarea).toHaveValue('Check this private photo', { timeout: 10_000 });

  expect(fatalErrors).toEqual([]);
});
