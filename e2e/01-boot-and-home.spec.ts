import { test, expect, e2ePath, signInWithNsec } from './fixtures';

test('cold boot signs in as Alice and renders Bob note with zero panics and zero eager feature scripts', async ({
  page,
  relay,
  fatalErrors,
}) => {
  const { accounts } = await relay.fixtures();
  await relay.seed({ scenario: 'base' });

  const requestedScripts: string[] = [];
  page.on('request', (req) => {
    if (req.resourceType() === 'script') {
      requestedScripts.push(new URL(req.url()).pathname);
    }
  });

  await page.goto(e2ePath('/'));
  await expect(page.locator('#main')).toBeVisible();

  await signInWithNsec(page, accounts.alice.nsec);

  // Alice follows Bob; Bob's seeded note must render in Home feed
  await expect(
    page.getByText('Hello from Bob on the local E2E relay!', { exact: false }).first(),
  ).toBeVisible({ timeout: 20_000 });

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
