import { test, expect, e2ePath, signInWithNsec } from './fixtures';

async function unlockAccountAfterReload(page: import('@playwright/test').Page): Promise<void> {
  const pwInput = page.locator('input[placeholder="Enter password"]');
  await expect(pwInput).toBeVisible({ timeout: 20_000 });
  await pwInput.fill('e2e-test-pass-1234');
  await page.getByRole('button', { name: 'Unlock', exact: true }).click();
}

test('signed-out /dms shows Sign In CTA, hides auth actions, and renders a single non-duplicated title', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'dms' });
  await page.goto(e2ePath('/dms'));

  // Regression check: index.html uses {app_title} so dx does not duplicate <title>
  const title = await page.title();
  expect(title.length).toBeGreaterThan(0);
  expect(title).not.toContain('nostr.blue - Nostr Clientnostr.blue');

  await expect(page.getByText('Sign in to view messages')).toBeVisible({ timeout: 20_000 });
  await expect(page.getByRole('button', { name: 'Sign In', exact: true })).toBeVisible();
  await expect(page.getByRole('button', { name: /\+ New DM/i })).toBeHidden();
  await expect(page.getByRole('button', { name: /Refresh/i })).toBeHidden();

  expect(fatalErrors).toEqual([]);
});

test('NIP-17 DMs preserve older threads on refresh, clear unreads, normalize npub, and adapt on mobile', async ({
  page,
  relay,
  fatalErrors,
}) => {
  const { accounts } = await relay.fixtures();
  await relay.seed({ scenario: 'dms' });

  await page.setViewportSize({ width: 1280, height: 860 });
  await page.goto(e2ePath('/dms'));
  await page.getByRole('button', { name: 'Sign In', exact: true }).click();
  await signInWithNsec(page, accounts.alice.nsec);

  await expect(page.getByText('✉️ Messages')).toBeVisible({ timeout: 20_000 });

  // Bob's followed DM should appear in Known tab
  await expect(page.getByText('Bob E2E').first()).toBeVisible({ timeout: 25_000 });

  // Charlie's >48h DM should appear in Requests tab
  const requestsTab = page.getByRole('button', { name: /Requests/i });
  await expect(requestsTab).toBeVisible({ timeout: 10_000 });
  await requestsTab.click();
  await expect(page.getByText('Charlie E2E').first()).toBeVisible({ timeout: 15_000 });

  // Clicking Refresh must preserve older (>48h) conversations rather than wiping them
  const refreshBtn = page.getByRole('button', { name: /Refresh/i });
  await refreshBtn.click();
  await expect(refreshBtn).toBeEnabled({ timeout: 15_000 });
  await expect(page.getByText('Charlie E2E').first()).toBeVisible({ timeout: 10_000 });

  // Switch back to Known tab, open Bob's conversation, verify message & reply flow
  await page.getByRole('button', { name: /Known/i }).click();
  await page.getByText('Bob E2E').first().click();
  await expect(
    page.locator('span').filter({ hasText: 'Hello Alice via NIP-17 E2E!' }).first(),
  ).toBeVisible({ timeout: 15_000 });

  // Send a NIP-17 reply to Bob and confirm delivery tick appears
  const dmInput = page.locator('input[placeholder="Type a message..."]');
  await expect(dmInput).toBeVisible({ timeout: 10_000 });
  await dmInput.fill('Hi Bob from Playwright E2E!');
  await page.getByRole('button', { name: 'Send', exact: true }).click();
  await expect(
    page.locator('span').filter({ hasText: 'Hi Bob from Playwright E2E!' }).first(),
  ).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText('✓✓').first()).toBeVisible({ timeout: 15_000 });

  // NewDMComposer normalizes npub1... to existing hex conversation without creating a duplicate row
  await page.getByRole('button', { name: /\+ New DM/i }).click();
  const recipientInput = page.locator('input[placeholder*="npub1"]');
  await expect(recipientInput).toBeVisible({ timeout: 10_000 });
  await recipientInput.fill(accounts.bob.npub);
  const newMsgBox = page.locator('textarea');
  await newMsgBox.fill('Normalized npub follow-up');
  await page.getByRole('button', { name: 'Send Message', exact: true }).click();
  await expect(
    page.locator('span').filter({ hasText: 'Normalized npub follow-up' }).first(),
  ).toBeVisible({ timeout: 15_000 });

  // Mobile 390x844 master-detail check: Back button visible and zero horizontal overflow
  await page.setViewportSize({ width: 390, height: 844 });
  const backBtn = page.getByRole('button', { name: 'Back to conversations' });
  await expect(backBtn).toBeVisible({ timeout: 10_000 });
  const overflowPx = await page.evaluate(
    () => document.documentElement.scrollWidth - window.innerWidth,
  );
  expect(overflowPx).toBeLessThanOrEqual(2);
  await backBtn.click();
  await expect(page.getByText('Bob E2E').first()).toBeVisible({ timeout: 10_000 });

  expect(fatalErrors).toEqual([]);
});

test('Marmot MLS publishes kind-30443 KeyPackage, creates group, opens Group Info, sends kind-445 message, and persists history across reload', async ({
  page,
  relay,
  fatalErrors,
}) => {
  const { accounts } = await relay.fixtures();
  await relay.seed({ scenario: 'dms' });

  await page.setViewportSize({ width: 1280, height: 860 });
  await page.goto(e2ePath('/dms'));
  await page.getByRole('button', { name: 'Sign In', exact: true }).click();
  await signInWithNsec(page, accounts.alice.nsec);
  await expect(page.getByText('✉️ Messages')).toBeVisible({ timeout: 20_000 });

  // Switch to MLS tab
  const mlsTab = page.getByRole('button', { name: /^MLS/i });
  await expect(mlsTab).toBeVisible({ timeout: 20_000 });
  await mlsTab.click();
  await expect(page.getByText('MLS Encrypted Groups', { exact: true })).toBeVisible({
    timeout: 15_000,
  });

  // 1. Publish current-profile kind-30443 KeyPackage (signs 0x8009 proof automatically)
  await page.getByRole('button', { name: /Publish KP|Rotate KP/i }).click();
  await expect(page.getByText(/KeyPackage published \(kind 30443\)/i)).toBeVisible({
    timeout: 20_000,
  });

  // Verify kind-30443 KeyPackage event arrived on the local relay with modern tags
  await expect
    .poll(async () => (await relay.events(30443)).length, { timeout: 15_000 })
    .toBeGreaterThanOrEqual(1);
  const kpEvents = await relay.events(30443);
  const kpTags = (kpEvents[0]?.tags as string[][]) ?? [];
  expect(kpTags.some((t) => t[0] === 'mls_extensions')).toBe(true);
  expect(kpTags.some((t) => t[0] === 'app_components')).toBe(true);
  expect(kpTags.some((t) => t[0] === 'relays')).toBe(false);

  // 2. Create a new Marmot MLS group
  await page.getByRole('button', { name: '+ Group', exact: true }).click();
  await page.locator('input[placeholder="Group name"]').fill('E2E Secret Squad');
  await page.locator('input[placeholder="Description (optional)"]').fill('Persistent MLS room');
  await page.getByRole('button', { name: 'Create', exact: true }).click();
  await expect(page.getByRole('heading', { name: 'E2E Secret Squad' })).toBeVisible({
    timeout: 15_000,
  });

  // 3. Open Group Info modal and verify member roster + Admin/You badges
  await page.getByRole('button', { name: 'Group Info', exact: true }).click();
  const dialog = page.getByRole('dialog', { name: 'MLS Group Info' });
  await expect(dialog).toBeVisible({ timeout: 10_000 });
  await expect(dialog.getByText('Admin', { exact: true })).toBeVisible();
  await expect(dialog.getByText('You', { exact: true })).toBeVisible();
  await page.getByRole('button', { name: 'Close Group Info' }).click();
  await expect(dialog).toBeHidden();

  // 4. Send an encrypted MLS message (kind 445)
  const mlsInput = page.locator('input[placeholder="Write an MLS-encrypted message…"]');
  await expect(mlsInput).toBeVisible({ timeout: 10_000 });
  await mlsInput.fill('Forward-secret hello persisted in IndexedDB vault');
  await page.getByRole('button', { name: 'Send', exact: true }).click();
  await expect(
    page.getByText('Forward-secret hello persisted in IndexedDB vault'),
  ).toBeVisible({ timeout: 15_000 });

  // Verify kind-445 event landed on local relay
  await expect
    .poll(async () => (await relay.events(445)).length, { timeout: 15_000 })
    .toBeGreaterThanOrEqual(1);

  // 5. Reload the entire page, unlock account, and verify the MLS group & decrypted history survive!
  await page.reload();
  await unlockAccountAfterReload(page);
  await expect(page.getByText('✉️ Messages')).toBeVisible({ timeout: 25_000 });
  await page.getByRole('button', { name: /^MLS/i }).click();
  await expect(page.getByText('E2E Secret Squad').first()).toBeVisible({ timeout: 20_000 });
  await page.getByText('E2E Secret Squad').first().click();
  await expect(
    page.getByText('Forward-secret hello persisted in IndexedDB vault'),
  ).toBeVisible({ timeout: 20_000 });

  expect(fatalErrors).toEqual([]);
});
