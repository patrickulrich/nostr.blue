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
  const loadedImg = page.locator('img[src="https://cdn.nostrblue.example/pixel.png"]').first();
  await expect(loadedImg).toBeVisible({ timeout: 20_000 });
  await expect
    .poll(async () => loadedImg.evaluate((el) => (el as HTMLImageElement).naturalWidth))
    .toBe(1);

  // Verify Schedule & ZapRaiser panel is hidden until the toolbar icon is clicked
  await expect(page.getByText('Goal (sats):')).toBeHidden();
  await page.locator('button[title="Schedule & ZapRaiser"]').first().click();
  await expect(page.getByText('Goal (sats):')).toBeVisible();
  await page.locator('button[title="Schedule & ZapRaiser"]').first().click();
  await expect(page.getByText('Goal (sats):')).toBeHidden();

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
