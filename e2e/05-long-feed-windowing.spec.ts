import { test, expect, e2ePath, signInWithNsec, switchFeedDropdownToGlobal } from './fixtures';

test('long feed scroll keeps mounted virtual items bounded with zero errors', async ({
  page,
  relay,
  fatalErrors,
}) => {
  const { accounts } = await relay.fixtures();
  await relay.seed({ scenario: 'long_feed', count: 220 });

  await page.goto(e2ePath('/'));
  await signInWithNsec(page, accounts.alice.nsec);
  await switchFeedDropdownToGlobal(page);

  await expect(
    page.getByText('Long feed item #000', { exact: false }).first(),
  ).toBeVisible({ timeout: 20_000 });

  // Wait briefly after initial paint to verify no cold-boot cascade auto-loads
  // the entire 220-item feed while sitting at scrollY == 0.
  await page.waitForTimeout(500);
  const initialMountedCount = await page.locator('.nb-virtual-item').count();
  expect(initialMountedCount).toBeGreaterThan(0);
  expect(initialMountedCount).toBeLessThanOrEqual(42);

  // Scroll downward in increments to trigger buffered/infinite-scroll reveals
  // and verify mounted DOM items remain strictly bounded by HOME_FEED windowing.
  for (const y of [3000, 7000, 12000]) {
    await page.evaluate((pos) => window.scrollTo(0, pos), y);
    await page.waitForTimeout(450);
    const mounted = await page.locator('.nb-virtual-item').count();
    expect(mounted).toBeGreaterThan(0);
    expect(mounted).toBeLessThanOrEqual(42);
  }

  // Scroll back to top and verify top item restores cleanly with zero errors.
  await page.evaluate(() => window.scrollTo(0, 0));
  await expect(
    page.getByText('Long feed item #000', { exact: false }).first(),
  ).toBeVisible({ timeout: 10_000 });

  expect(fatalErrors).toEqual([]);
});
