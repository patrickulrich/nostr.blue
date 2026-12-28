import { test, expect, e2ePath, gotoAndUnlock, signInWithNsec } from './fixtures';

test('wallets vertical hub (/wallet) and legacy redirects (/sparkwallet, /bchwallet, /zapgoals) boot cleanly without fatal errors', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });
  const { accounts } = await relay.fixtures();

  await page.setViewportSize({ width: 1280, height: 900 });
  await page.goto(e2ePath('/welcome'));
  await signInWithNsec(page, accounts.alice.nsec);

  for (const [routePath, expectedUrl] of [
    ['/wallet', /\/wallet/],
    ['/sparkwallet', /\/wallet\?asset=btc&wallet=spark/],
    ['/bchwallet', /\/wallet\?asset=bch/],
    ['/zapgoals', /\/zapgoals/],
  ] as const) {
    await gotoAndUnlock(page, routePath);
    await expect(page).toHaveURL(expectedUrl, { timeout: 15_000 });
    await expect(page.locator('main#main-content')).toBeVisible({ timeout: 20_000 });
    await expect(page.locator('main#main-content')).not.toBeEmpty();
  }

  expect(fatalErrors).toEqual([]);
});

test('media and audio verticals (/photos, /videos, /live, /music, /podcast, /radio) render cleanly', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });
  const { accounts } = await relay.fixtures();

  await page.setViewportSize({ width: 1280, height: 900 });
  await page.goto(e2ePath('/welcome'));
  await signInWithNsec(page, accounts.alice.nsec);

  for (const routePath of ['/photos', '/videos', '/live', '/music', '/podcast', '/radio']) {
    await gotoAndUnlock(page, routePath);
    await expect(page.locator('main#main-content')).toBeVisible({ timeout: 20_000 });
    await expect(page.locator('main#main-content')).not.toBeEmpty();
  }

  expect(fatalErrors).toEqual([]);
});

test('publishing, utilities, and AI verticals (/recipes, /calendar, /ai, /chess) boot and expose interactive surfaces', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });
  const { accounts } = await relay.fixtures();

  await page.setViewportSize({ width: 1280, height: 900 });
  await page.goto(e2ePath('/welcome'));
  await signInWithNsec(page, accounts.alice.nsec);

  for (const routePath of ['/recipes', '/calendar', '/ai', '/chess']) {
    await gotoAndUnlock(page, routePath);
    await expect(page.locator('main#main-content')).toBeVisible({ timeout: 20_000 });
    await expect(page.locator('main#main-content')).not.toBeEmpty();
  }

  expect(fatalErrors).toEqual([]);
});
