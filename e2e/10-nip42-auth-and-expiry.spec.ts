import { test, expect, e2ePath, signInWithNsec, RELAY_URL } from './fixtures';

async function unlockAccountAfterReload(page: import('@playwright/test').Page): Promise<void> {
  const pwInput = page.locator('input[placeholder="Enter password"]');
  await expect(pwInput).toBeVisible({ timeout: 20_000 });
  await pwInput.fill('e2e-test-pass-1234');
  await page.getByRole('button', { name: 'Unlock', exact: true }).click();
}

test('NIP-40 expired events stay hidden through ExpirationFilterDatabase on Web SQLite', async ({
  page,
  relay,
  fatalErrors,
}) => {
  const { accounts } = await relay.fixtures();
  await relay.seed({ scenario: 'base' });

  const nowSecs = Math.floor(Date.now() / 1000);
  const expiresAt = nowSecs + 8;
  const expiringText = 'Short-lived NIP-40 E2E note that must vanish';
  await relay.seed({
    note: {
      author: 'bob',
      content: expiringText,
      kind: 1,
      tags: [['expiration', String(expiresAt)]],
    },
  });

  await page.goto(e2ePath('/'));
  await signInWithNsec(page, accounts.alice.nsec);

  // Both Bob's durable note and the live NIP-40 note render initially (saving both to Web SQLite).
  await expect(
    page.getByText('Hello from Bob on the local E2E relay!', { exact: false }).first(),
  ).toBeVisible({ timeout: 20_000 });
  await expect(page.getByText(expiringText, { exact: false }).first()).toBeVisible({
    timeout: 15_000,
  });

  // Wait until after the NIP-40 expiration timestamp has passed.
  const remainingMs = Math.max(0, (expiresAt + 2) * 1000 - Date.now());
  if (remainingMs > 0) {
    await page.waitForTimeout(remainingMs);
  }

  // Reload from scratch (reading Web SQLite through ExpirationFilterDatabase + relay):
  // the durable note remains visible, while the expired NIP-40 note is suppressed.
  await page.reload();
  await unlockAccountAfterReload(page);

  await expect(
    page.getByText('Hello from Bob on the local E2E relay!', { exact: false }).first(),
  ).toBeVisible({ timeout: 20_000 });
  await expect(page.getByText(expiringText, { exact: false })).toHaveCount(0);
  expect(fatalErrors).toEqual([]);
});

test('NIP-42 RelayAuthBanner prompts on unapproved relay, handles Allow Once / Always / Never, and resets on logout', async ({
  page,
  relay,
  fatalErrors,
}) => {
  const { accounts } = await relay.fixtures();
  await relay.reset({ nip42: true });
  await relay.seed({ scenario: 'base' });

  await page.goto(e2ePath('/'));
  await signInWithNsec(page, accounts.alice.nsec);

  const authBanner = page.getByText('Relay requests authentication (NIP-42)');
  await expect(authBanner).toBeVisible({ timeout: 20_000 });
  await expect(page.getByText(RELAY_URL, { exact: false }).first()).toBeVisible();

  // 1. Allow Once: authenticates for this session and loads Bob's protected note.
  await page.getByRole('button', { name: 'Allow Once', exact: true }).click();
  await expect(authBanner).toBeHidden({ timeout: 10_000 });
  await expect(
    page.getByText('Hello from Bob on the local E2E relay!', { exact: false }).first(),
  ).toBeVisible({ timeout: 20_000 });

  // 2. Reload: Allow Once is session-only, so the banner prompts again -> click Always.
  await page.reload();
  await unlockAccountAfterReload(page);
  await expect(authBanner).toBeVisible({ timeout: 20_000 });
  await page.getByRole('button', { name: 'Always', exact: true }).click();
  await expect(authBanner).toBeHidden({ timeout: 10_000 });
  await expect(
    page.getByText('Hello from Bob on the local E2E relay!', { exact: false }).first(),
  ).toBeVisible({ timeout: 20_000 });

  // 3. Reload again: persisted Always authenticates automatically without prompting.
  await page.reload();
  await unlockAccountAfterReload(page);
  await expect(
    page.getByText('Hello from Bob on the local E2E relay!', { exact: false }).first(),
  ).toBeVisible({ timeout: 20_000 });
  await expect(authBanner).toBeHidden();

  // 4. Logout clears session auth state; signing in as Bob (different pubkey) must prompt again.
  await page.getByRole('link', { name: 'Settings', exact: true }).first().click();
  const logoutBtn = page.getByRole('button', { name: /Logout/i });
  await expect(logoutBtn).toBeVisible({ timeout: 15_000 });
  await logoutBtn.click();
  await expect(page.getByText('Not logged in')).toBeVisible({ timeout: 15_000 });

  await page.goto(e2ePath('/welcome'));
  await signInWithNsec(page, accounts.bob.nsec);
  await expect(authBanner).toBeVisible({ timeout: 20_000 });

  // 5. Click Never for Bob: denies cleanly and persists so reload does not re-prompt.
  await page.getByRole('button', { name: 'Never', exact: true }).click();
  await expect(authBanner).toBeHidden({ timeout: 10_000 });

  await page.reload();
  await unlockAccountAfterReload(page);
  await page.waitForTimeout(2_000);
  await expect(authBanner).toBeHidden();

  expect(fatalErrors).toEqual([]);
});
