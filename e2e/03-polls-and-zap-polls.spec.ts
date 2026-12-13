import { test, expect, e2ePath, switchFeedDropdownToGlobal } from './fixtures';

test('polls route renders both NIP-88 and Zap Poll fixtures from local relay', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });

  await page.goto(e2ePath('/polls'));
  await switchFeedDropdownToGlobal(page);

  await expect(
    page.getByText('Best E2E test relay setup?', { exact: false }).first(),
  ).toBeVisible({ timeout: 20_000 });
  await expect(
    page.getByText('Local MockRelay', { exact: false }).first(),
  ).toBeVisible({ timeout: 10_000 });
  await expect(
    page.getByText('Zap poll E2E question?', { exact: false }).first(),
  ).toBeVisible({ timeout: 15_000 });
  expect(fatalErrors).toEqual([]);
});
