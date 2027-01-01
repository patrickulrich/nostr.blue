import {
  test,
  expect,
  e2ePath,
  gotoAndUnlock,
  signInWithNsec,
  switchFeedDropdownToGlobal,
} from './fixtures';

test('polls route renders NIP-88 and Zap Poll fixtures and supports interactive NIP-88 voting', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });
  const { accounts } = await relay.fixtures();

  const initialVotes = await relay.events(1018);
  expect(initialVotes.length).toBe(1);

  await page.setViewportSize({ width: 1280, height: 900 });
  await page.goto(e2ePath('/welcome'));
  await signInWithNsec(page, accounts.alice.nsec);

  await gotoAndUnlock(page, '/polls');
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

  // Interactive vote flow on the seeded NIP-88 single-choice poll:
  // Submit Vote is initially disabled until an option is selected.
  const submitBtn = page.getByRole('button', { name: 'Submit Vote', exact: true }).first();
  await expect(submitBtn).toBeVisible({ timeout: 10_000 });
  await expect(submitBtn).toBeDisabled();

  const publicRelayOpt = page.getByRole('button', { name: 'Public relay', exact: true }).first();
  await expect(publicRelayOpt).toBeVisible({ timeout: 10_000 });
  await publicRelayOpt.click();
  await expect(submitBtn).toBeEnabled();

  await submitBtn.click();

  // Verify the local relay received Alice's kind-1018 vote event for `opt2`.
  await expect
    .poll(
      async () => {
        const events = await relay.events(1018);
        return events.some((ev) => {
          const pubkey = ev.pubkey;
          const tags = Array.isArray(ev.tags) ? (ev.tags as string[][]) : [];
          return (
            pubkey === accounts.alice.pubkey &&
            tags.some((t) => t[0] === 'response' && t[1] === 'opt2')
          );
        });
      },
      { timeout: 15_000 },
    )
    .toBe(true);

  // Verify the poll UI transitions into results mode showing Alice's pick and Change vote control.
  await expect(page.getByText('Your pick', { exact: true }).first()).toBeVisible({
    timeout: 15_000,
  });
  await expect(page.getByRole('button', { name: 'Change vote', exact: true }).first()).toBeVisible({
    timeout: 10_000,
  });

  expect(fatalErrors).toEqual([]);
});
