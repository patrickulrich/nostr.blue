import { test, expect, e2ePath, signInWithNsec } from './fixtures';

test('relay control API supports live event injection and clean reset', async ({
  page,
  relay,
  fatalErrors,
}) => {
  const { accounts } = await relay.fixtures();
  await relay.seed({ scenario: 'base' });
  const before = await relay.events(1);
  expect(before.length).toBe(4);

  await page.goto(e2ePath('/'));
  await signInWithNsec(page, accounts.alice.nsec);
  await expect(
    page.getByText('Hello from Bob on the local E2E relay!', { exact: false }).first(),
  ).toBeVisible({ timeout: 20_000 });

  // Inject a brand-new live note into the local relay
  const seeded = await relay.seed({
    note: {
      author: 'alice',
      content: 'Live injected E2E event for real-time test',
      kind: 1,
    },
  });
  expect(seeded.added).toBe(1);

  const after = await relay.events(1);
  expect(after.length).toBe(5);
  expect(fatalErrors).toEqual([]);
});
