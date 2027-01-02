import { test, expect, e2ePath, signInWithNsec } from './fixtures';

test('relay control API supports live event injection and renders live notes in browser UI', async ({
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

  // Inject a brand-new live note from Bob (followed by Alice) into the local relay.
  const liveNoteText = 'Live injected E2E event for real-time test';
  const seeded = await relay.seed({
    note: {
      author: 'bob',
      content: liveNoteText,
      kind: 1,
    },
  });
  expect(seeded.added).toBe(1);

  const after = await relay.events(1);
  expect(after.length).toBe(5);

  // Verify the live note arrives over the active relay subscription and renders in the UI
  // (buffered behind the "Show N new post(s)" notice or displayed directly in the feed).
  const showNewBtn = page.getByRole('button', { name: /show \d+ new post/i }).first();
  const liveNote = page.getByText(liveNoteText, { exact: false }).first();
  await expect(showNewBtn.or(liveNote)).toBeVisible({ timeout: 20_000 });
  if (await showNewBtn.isVisible()) {
    await showNewBtn.click();
  }
  await expect(liveNote).toBeVisible({ timeout: 15_000 });

  expect(fatalErrors).toEqual([]);
});
