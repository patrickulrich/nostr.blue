import { test, expect, e2ePath, signInWithNsec } from './fixtures';

test('NIP-78 UserPrefsBlob persists + Create Menu edits locally and publishes kind 30078', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });
  const { accounts } = await relay.fixtures();

  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto(e2ePath('/welcome'));
  await signInWithNsec(page, accounts.alice.nsec);

  // Navigate to Settings → Appearance in-app (preserves unlocked signer) and toggle the context-aware `+` menu switch
  await page.getByRole('link', { name: 'Settings', exact: true }).first().click();
  await page.getByRole('link', { name: /Appearance/i }).first().click();
  const navHeading = page.getByText(/Navigation & \+ Create Launcher/i);
  await expect(navHeading).toBeVisible({ timeout: 15_000 });

  // Open the `+` Create Menu customizer directly from Settings
  await page.getByRole('button', { name: /Customize \+ Create Menu/i }).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByText(/Customize \+ Create Menu/i)).toBeVisible({ timeout: 5_000 });

  await dialog.getByRole('checkbox', { name: /Context-aware center slot/i }).click();
  await dialog.getByRole('button', { name: 'Save Menu', exact: true }).click();
  await expect(dialog).toBeHidden({ timeout: 10_000 });

  // Verify a pubkey-scoped prefs cache entry was written synchronously in localStorage
  const cachedPrefs = await page.evaluate((pubkey) => {
    return window.localStorage.getItem(`nostr.blue/prefs/${pubkey}`);
  }, accounts.alice.pubkey);
  expect(cachedPrefs).not.toBeNull();

  // Wait briefly for debounced NIP-78 kind-30078 publish to hit the local MockRelay
  await expect
    .poll(
      async () => {
        const events = await relay.events(30078, 50);
        return events.some((ev) => {
          const tags = Array.isArray(ev.tags) ? (ev.tags as string[][]) : [];
          return (
            ev.pubkey === accounts.alice.pubkey &&
            tags.some((t) => t[0] === 'd' && t[1] === 'nostr.blue/prefs')
          );
        });
      },
      { timeout: 15_000 },
    )
    .toBe(true);

  expect(fatalErrors).toEqual([]);
});
