import { test, expect, e2ePath, signInWithNsec } from './fixtures';

test('cold boot signs in as Alice and renders Bob note with zero panics and zero eager feature scripts', async ({
  page,
  relay,
  fatalErrors,
}) => {
  const { accounts } = await relay.fixtures();
  await relay.seed({ scenario: 'base' });
  await relay.seed({
    note: {
      author: 'alice',
      content: JSON.stringify({
        name: 'Alice E2E',
        about: 'Alice test account',
      }),
      kind: 0,
    },
  });
  await relay.seed({
    note: {
      author: 'bob',
      content: JSON.stringify({
        name: 'Bob E2E',
        about: 'Bob test account',
        picture: 'https://cdn.nostrblue.example/avatar.svg',
      }),
      kind: 0,
    },
  });
  await relay.seed({
    note: {
      author: 'bob',
      content: 'Embedded image test https://cdn.nostrblue.example/pixel.png',
      kind: 1,
    },
  });

  // 1x1 transparent PNG so ResilientImage's `onload` handler fires end-to-end
  const pixelPng = Buffer.from(
    'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=',
    'base64',
  );
  await page.route('https://cdn.nostrblue.example/pixel.png', (route) =>
    route.fulfill({ status: 200, contentType: 'image/png', body: pixelPng }),
  );
  // Large intrinsic 512x512 avatar SVG to verify UserAvatar constrains size (never renders 512x512)
  const avatarSvg = '<svg xmlns="http://www.w3.org/2000/svg" width="512" height="512"><rect width="512" height="512" fill="#3b82f6"/></svg>';
  await page.route('https://cdn.nostrblue.example/avatar.svg', (route) =>
    route.fulfill({ status: 200, contentType: 'image/svg+xml', body: avatarSvg }),
  );

  // Simulate an upstream Nostrarchives network/SSL failure so the right sidebar
  // exercises its graceful error/auto-fallback path without leaking raw JsValue errors.
  await page.route('https://api.nostrarchives.com/**', (route) => route.abort('failed'));

  const requestedScripts: string[] = [];
  page.on('request', (req) => {
    if (req.resourceType() === 'script') {
      requestedScripts.push(new URL(req.url()).pathname);
    }
  });

  await page.goto(e2ePath('/'));
  await expect(page.locator('#main')).toBeVisible();

  await signInWithNsec(page, accounts.alice.nsec);

  // Alice follows Bob; Bob's seeded notes (including image note) must render cleanly
  await expect(
    page.getByText('Hello from Bob on the local E2E relay!', { exact: false }).first(),
  ).toBeVisible({ timeout: 20_000 });

  // Signed-in account pill in sidebar must resolve Alice's Kind-0 name immediately
  // without requiring the user to visit their profile first.
  const desktopNav = page.locator('aside[aria-label="Primary navigation"]');
  await expect(desktopNav.getByText('Alice E2E', { exact: false }).first()).toBeVisible({
    timeout: 15_000,
  });

  // Row-2 Home Quick-Switch Rail shows Following + Replies while Global lives in the
  // Row-1 switcher popover; switching to Global reveals the 1-tap WoT toggle.
  await expect(page.getByRole('button', { name: 'Replies', exact: true }).first()).toBeVisible();
  const switcherBtn = page.getByRole('button', { name: /following/i }).first();
  await switcherBtn.click();
  const globalItem = page.getByRole('menuitem', { name: /global/i }).first();
  await expect(globalItem).toBeVisible({ timeout: 5_000 });
  await globalItem.click();
  const wotBtn = page.getByRole('button', { name: /^WoT( only)?$/i }).first();
  await expect(wotBtn).toBeVisible({ timeout: 10_000 });
  // Switch back to Following via the Row-2 quick-switch pill for the rest of the assertions.
  await page.getByRole('button', { name: 'Following', exact: true }).first().click();
  await expect(
    page.getByText('Hello from Bob on the local E2E relay!', { exact: false }).first(),
  ).toBeVisible({ timeout: 15_000 });
  const loadedImg = page.locator('img[src="https://cdn.nostrblue.example/pixel.png"]').first();
  await expect(loadedImg).toBeVisible({ timeout: 20_000 });
  await expect
    .poll(async () => loadedImg.evaluate((el) => (el as HTMLImageElement).naturalWidth))
    .toBe(1);

  // Verify UserAvatar constrains a 512x512 intrinsic picture to its avatar box (<= 48px)
  // and causes zero horizontal viewport overflow.
  const avatarImg = page.locator('img[src="https://cdn.nostrblue.example/avatar.svg"]').first();
  await expect(avatarImg).toBeVisible({ timeout: 20_000 });
  const avatarBox = await avatarImg.boundingBox();
  expect(avatarBox).not.toBeNull();
  expect(avatarBox!.width).toBeLessThanOrEqual(48);
  expect(avatarBox!.height).toBeLessThanOrEqual(48);
  const overflowPx = await page.evaluate(
    () => document.documentElement.scrollWidth - window.innerWidth,
  );
  expect(overflowPx).toBeLessThanOrEqual(2);

  // Verify Schedule, ZapRaiser & Zap Splits panel is hidden until the toolbar icon is clicked
  await expect(page.getByText('Zapraiser goal (sats)')).toBeHidden();
  await expect(page.getByText('Zap Splits (NIP-57)')).toBeHidden();
  const postOptsBtn = page.getByRole('button', { name: 'Schedule and zap options' }).first();
  await postOptsBtn.click();
  await expect(page.getByText('Zapraiser goal (sats)')).toBeVisible();
  await expect(page.getByText('Zap Splits (NIP-57)')).toBeVisible();

  // Exercise adding and removing a multi-recipient zap split chip
  const splitInput = page
    .locator('input[placeholder="Search cached name or paste npub1… / hex"]')
    .first();
  await splitInput.fill(accounts.bob.npub);
  await page.getByRole('button', { name: '+ Add', exact: true }).first().click();
  const splitChip = page.getByText('100%', { exact: false }).first();
  await expect(splitChip).toBeVisible();
  await splitChip.locator('button[aria-label="Remove split"]').click();
  await expect(splitChip).toBeHidden();

  await postOptsBtn.click();
  await expect(page.getByText('Zapraiser goal (sats)')).toBeHidden();
  await expect(page.getByText('Zap Splits (NIP-57)')).toBeHidden();

  // Right-clicking a post's reaction button must open the reaction selector panel
  // visibly near the button (not clipped or offset by feed-item containment).
  const reactBtn = page.locator('button[aria-label="Add reaction"]').first();
  await expect(reactBtn).toBeVisible({ timeout: 10_000 });
  await reactBtn.click({ button: 'right' });
  const customizeBtn = page.locator('button[title="Customize reactions"]').first();
  await expect(customizeBtn).toBeVisible({ timeout: 5_000 });
  const btnBox = await reactBtn.boundingBox();
  const pickerBox = await customizeBtn.boundingBox();
  expect(btnBox).not.toBeNull();
  expect(pickerBox).not.toBeNull();
  // Picker must sit near the button (within 100px vertically) and actually be hit-testable (not clipped by contain: paint)
  expect(Math.abs(pickerBox!.y - btnBox!.y)).toBeLessThan(100);
  const hitVisible = await customizeBtn.evaluate((el) => {
    const r = el.getBoundingClientRect();
    const hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
    return hit !== null && (hit === el || el.contains(hit));
  });
  expect(hitVisible).toBe(true);
  // Clicking the gear icon opens the fixed ReactionDefaultsModal cleanly across the viewport
  await customizeBtn.click();
  const defaultsHeading = page.getByRole('heading', { name: 'Customize Reactions' }).first();
  await expect(defaultsHeading).toBeVisible({ timeout: 5_000 });
  await page.keyboard.press('Escape');
  await expect(defaultsHeading).toBeHidden({ timeout: 5_000 });
  // Right-click again and dismiss via viewport backdrop click at top-left corner
  await reactBtn.click({ button: 'right' });
  await expect(customizeBtn).toBeVisible({ timeout: 5_000 });
  await page.mouse.click(10, 10);
  await expect(customizeBtn).toBeHidden({ timeout: 5_000 });

  // Verify no raw WASM/JS error details leak into the rendered DOM (e.g. from failed Trends API)
  const bodyText = await page.locator('body').innerText();
  expect(bodyText).not.toContain('JsValue(');
  expect(bodyText).not.toContain('TypeError:');

  // Verify Plan 2 Phase 4: feature-only scripts were NOT eagerly loaded on cold start
  for (const lazyScript of [
    '/moq-nest.js',
    '/hls-manager.js',
    '/google-drive.js',
    '/voice-recorder.js',
  ]) {
    expect(requestedScripts, `${lazyScript} should be lazy-loaded`).not.toContain(lazyScript);
  }
  expect(fatalErrors).toEqual([]);
});
