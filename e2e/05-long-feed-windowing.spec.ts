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

  // Verify the sliding window caps live mounted .nb-virtual-item wrappers <= 120
  const mountedCount = await page.locator('.nb-virtual-item').count();
  expect(mountedCount).toBeGreaterThan(0);
  expect(mountedCount).toBeLessThanOrEqual(120);

  // Scroll downward and verify zero panics/errors
  await page.evaluate(() => window.scrollTo(0, 3000));
  await page.waitForTimeout(300);
  expect(fatalErrors).toEqual([]);
});
