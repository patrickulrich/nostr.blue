import { test, expect, e2ePath, gotoAndUnlock, signInWithNsec } from './fixtures';

async function assertNotAddressViewerFallback(page: import('@playwright/test').Page, routePath: string) {
  const main = page.locator('main#main-content');
  await expect(main).toBeVisible({ timeout: 20_000 });
  await expect(main).not.toBeEmpty();
  await expect(
    main.getByRole('heading', { name: 'Not Found', exact: true }),
    `Route ${routePath} unexpectedly fell through to AddressViewer Not Found`,
  ).toHaveCount(0);
}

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

  for (const [routePath, expectedUrl, expectedHeading] of [
    ['/wallet', /\/wallet/, /Wallet/i],
    ['/sparkwallet', /\/wallet\?asset=btc&wallet=spark/, /Wallet/i],
    ['/bchwallet', /\/wallet\?asset=bch/, /Wallet/i],
    ['/zapgoals', /\/zapgoals/, /Zap Goals/i],
  ] as const) {
    await gotoAndUnlock(page, routePath);
    await expect(page).toHaveURL(expectedUrl, { timeout: 15_000 });
    await assertNotAddressViewerFallback(page, routePath);
    await expect(
      page.locator('main#main-content h1').filter({ hasText: expectedHeading }).first(),
    ).toBeVisible({ timeout: 20_000 });
  }

  expect(fatalErrors).toEqual([]);
});

test('media and audio verticals (/photos, /videos, /videos/live, /music, /podcast, /radio) render cleanly', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });
  const { accounts } = await relay.fixtures();

  await page.setViewportSize({ width: 1280, height: 900 });
  await page.goto(e2ePath('/welcome'));
  await signInWithNsec(page, accounts.alice.nsec);

  await gotoAndUnlock(page, '/photos');
  await assertNotAddressViewerFallback(page, '/photos');
  await expect(
    page.locator('main#main-content header button[aria-haspopup="menu"]').first(),
  ).toBeVisible({ timeout: 20_000 });

  await gotoAndUnlock(page, '/videos');
  await assertNotAddressViewerFallback(page, '/videos');
  await expect(
    page.locator('main#main-content').getByRole('button', { name: 'Shorts', exact: true }).first(),
  ).toBeVisible({ timeout: 20_000 });

  for (const [routePath, expectedHeading] of [
    ['/videos/live', /Live Streams/i],
    ['/music', /Music/i],
    ['/podcast', /Podcasts/i],
    ['/radio', /Live Radio/i],
  ] as const) {
    await gotoAndUnlock(page, routePath);
    await assertNotAddressViewerFallback(page, routePath);
    await expect(
      page.locator('main#main-content h1').filter({ hasText: expectedHeading }).first(),
    ).toBeVisible({ timeout: 20_000 });
  }

  expect(fatalErrors).toEqual([]);
});

test('publishing, utilities, AI, and chess verticals (/recipes, /calendar, /ai-chat, /games/chess) boot and expose interactive surfaces', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });
  const { accounts } = await relay.fixtures();

  await page.setViewportSize({ width: 1280, height: 900 });
  await page.goto(e2ePath('/welcome'));
  await signInWithNsec(page, accounts.alice.nsec);

  // /recipes
  await gotoAndUnlock(page, '/recipes');
  await assertNotAddressViewerFallback(page, '/recipes');
  await expect(
    page.locator('main#main-content h1').filter({ hasText: /^Recipes$/ }).first(),
  ).toBeVisible({ timeout: 20_000 });
  await expect(
    page.locator('main#main-content').getByRole('button', { name: 'Discover', exact: true }).first(),
  ).toBeVisible({ timeout: 10_000 });

  // /calendar
  await gotoAndUnlock(page, '/calendar');
  await assertNotAddressViewerFallback(page, '/calendar');
  await expect(
    page.locator('main#main-content').getByRole('button', { name: 'Today', exact: true }).first(),
  ).toBeVisible({ timeout: 20_000 });
  await expect(
    page.locator('main#main-content').getByRole('button', { name: 'Import .ics', exact: true }).first(),
  ).toBeVisible({ timeout: 10_000 });

  // /ai-chat (NOT /ai, which would fall through to AddressViewer)
  await gotoAndUnlock(page, '/ai-chat');
  await expect(page).toHaveURL(/\/ai-chat/, { timeout: 15_000 });
  await assertNotAddressViewerFallback(page, '/ai-chat');
  await expect(
    page.locator('main#main-content').getByRole('button', { name: 'New Chat', exact: true }).first(),
  ).toBeVisible({ timeout: 20_000 });
  await expect(
    page.locator('main#main-content').getByRole('button', { name: 'AI settings', exact: true }).first(),
  ).toBeVisible({ timeout: 10_000 });

  // /games/chess (NOT /chess, which would fall through to AddressViewer)
  await gotoAndUnlock(page, '/games/chess');
  await expect(page).toHaveURL(/\/games\/chess/, { timeout: 15_000 });
  await assertNotAddressViewerFallback(page, '/games/chess');
  await expect(
    page.locator('main#main-content h1').filter({ hasText: /Nostr Chess/i }).first(),
  ).toBeVisible({ timeout: 20_000 });
  await expect(
    page
      .locator('main#main-content')
      .getByRole('button', { name: 'Refresh chess lobby', exact: true })
      .first(),
  ).toBeVisible({ timeout: 10_000 });

  expect(fatalErrors).toEqual([]);
});
