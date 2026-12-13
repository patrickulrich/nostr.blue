import { test, expect, e2ePath, switchFeedDropdownToGlobal } from './fixtures';

test('profile viewer and articles route render seeded local relay events cleanly', async ({
  page,
  relay,
  fatalErrors,
}) => {
  const { accounts } = await relay.fixtures();
  await relay.seed({ scenario: 'base' });

  // Deep-link directly into Bob's profile viewer
  await page.goto(e2ePath(`/profile/${accounts.bob.npub}`));
  await expect(page.getByText('Bob E2E', { exact: false }).first()).toBeVisible({
    timeout: 20_000,
  });

  // Navigate to articles feed and verify seeded NIP-23 long-form article
  await page.goto(e2ePath('/articles'));
  await switchFeedDropdownToGlobal(page);
  await expect(
    page.getByText('E2E Test Article', { exact: false }).first(),
  ).toBeVisible({ timeout: 20_000 });

  expect(fatalErrors).toEqual([]);
});
