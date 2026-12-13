import { test, expect, e2ePath } from './fixtures';

test('NIPs registry lazy-loads externalized markdown docs cleanly', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });

  await page.goto(e2ePath('/nips/nip-01'));

  await expect(page.getByText('NIP-01', { exact: false }).first()).toBeVisible({
    timeout: 20_000,
  });
  await expect(page.getByText('Basic protocol', { exact: false }).first()).toBeVisible({
    timeout: 20_000,
  });
  // Verify the externalized markdown body loaded from /assets/docs/nips/
  await expect(page.getByText('Events and Signatures', { exact: false }).first()).toBeVisible({
    timeout: 20_000,
  });
  expect(fatalErrors).toEqual([]);
});
