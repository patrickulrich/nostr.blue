import { test, expect, e2ePath, signInWithNsec, gotoAndUnlock } from './fixtures';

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
  await expect(page.getByRole('button', { name: /New conversation/i })).toBeHidden();
  await expect(page.getByRole('button', { name: /Refresh/i })).toBeHidden();

  expect(fatalErrors).toEqual([]);
});

test('NIP-17 DMs in unified /dms preserve older threads on refresh, open protocol chooser, normalize npub, and adapt on mobile', async ({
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

  await expect(page.getByRole('heading', { name: 'Messages', exact: true })).toBeVisible({
    timeout: 20_000,
  });

  // Unified inbox protocol filter chips (`All`, `Direct`, `Marmot`) are visible by default
  await expect(page.getByRole('button', { name: 'All', exact: true })).toBeVisible({
    timeout: 15_000,
  });
  await expect(page.getByRole('button', { name: 'Direct', exact: true })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Marmot', exact: true })).toBeVisible();
  // Opt-in NIP-29 Groups & NIP-28 Channels chips are hidden by default
  await expect(page.getByRole('button', { name: 'Groups', exact: true })).toBeHidden();
  await expect(page.getByRole('button', { name: 'Channels', exact: true })).toBeHidden();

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

  // Send a NIP-17 reply to Bob and confirm delivery confirmation appears
  const dmInput = page.locator('textarea[placeholder^="Write a message"]');
  await expect(dmInput).toBeVisible({ timeout: 10_000 });
  await dmInput.fill('Hi Bob from Playwright E2E!');
  await page.getByRole('button', { name: 'Send message', exact: true }).click();
  await expect(
    page.locator('span').filter({ hasText: 'Hi Bob from Playwright E2E!' }).first(),
  ).toBeVisible({ timeout: 15_000 });
  await expect(page.locator('button[title^="Delivered to"]').first()).toBeVisible({
    timeout: 15_000,
  });

  // NewConversationSheet -> NIP-17 DM normalizes npub1... to existing hex conversation
  await page.getByRole('button', { name: 'New conversation', exact: true }).click();
  await expect(page.getByText('Direct Message (NIP-17)')).toBeVisible({ timeout: 10_000 });
  await page.getByText('Direct Message (NIP-17)').click();
  const recipientInput = page.locator('input[placeholder*="npub1"]');
  await expect(recipientInput).toBeVisible({ timeout: 10_000 });
  await recipientInput.fill(accounts.bob.npub);
  const newMsgBox = page.locator('textarea');
  await newMsgBox.fill('Normalized npub follow-up');
  await page.getByRole('button', { name: 'Send Encrypted', exact: true }).click();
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

test('Standalone /marmot publishes kind-30443 KeyPackages, creates group via /marmot/new, opens Group Info + MLS Diagnostics, sends kind-445, appears in /dms, and persists across reload', async ({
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
  await expect(page.getByRole('heading', { name: 'Messages', exact: true })).toBeVisible({
    timeout: 20_000,
  });

  // 1. Deep-link to `/marmot/devices` (lazy-loads chunk:marmot) and publish kind-30443 KeyPackages
  await gotoAndUnlock(page, '/marmot/devices');
  const publishBtn = page.getByRole('button', { name: /Publish KeyPackages|Rotate Now/i }).first();
  await expect(publishBtn).toBeVisible({ timeout: 25_000 });
  await publishBtn.click();

  await expect
    .poll(async () => (await relay.events(30443)).length, { timeout: 20_000 })
    .toBeGreaterThanOrEqual(1);
  const kpEvents = await relay.events(30443);
  const kpTags = (kpEvents[0]?.tags as string[][]) ?? [];
  expect(kpTags.some((t) => t[0] === 'mls_extensions')).toBe(true);
  expect(kpTags.some((t) => t[0] === 'app_components')).toBe(true);
  expect(kpTags.some((t) => t[0] === 'relays')).toBe(false);

  // 2. Create a new Marmot MLS group via `/marmot/new`
  await gotoAndUnlock(page, '/marmot/new');
  await expect(page.getByRole('tab', { name: 'Encrypted Group' })).toBeVisible({ timeout: 20_000 });
  await page.getByRole('tab', { name: 'Encrypted Group' }).click();
  await page.locator('input[placeholder="e.g. Core Builders"]').fill('E2E Secret Squad');
  await page
    .locator('textarea[placeholder="Optional group description…"]')
    .fill('Persistent MLS room');
  await page.getByRole('button', { name: 'Create Group', exact: true }).click();

  // Wait for navigation to `/marmot/:group_id` and group heading
  await expect(page.getByText('E2E Secret Squad').first()).toBeVisible({ timeout: 20_000 });

  // 3. Send an encrypted MLS message (kind 445)
  const mlsInput = page.locator('textarea[placeholder^="Write an encrypted message"]');
  await expect(mlsInput).toBeVisible({ timeout: 15_000 });
  await mlsInput.fill('Forward-secret hello persisted in IndexedDB vault');
  await page.getByRole('button', { name: 'Send message', exact: true }).click();
  await expect(
    page.locator('section').getByText('Forward-secret hello persisted in IndexedDB vault').first(),
  ).toBeVisible({ timeout: 15_000 });

  await expect
    .poll(async () => (await relay.events(445)).length, { timeout: 15_000 })
    .toBeGreaterThanOrEqual(1);

  // 4. Open Group Info & Developer MLS Diagnostics drawer
  await page.locator('a[title="Group Info & MLS Diagnostics"]').first().click();
  await expect(page.getByRole('heading', { name: 'Group Info', exact: true })).toBeVisible({
    timeout: 15_000,
  });
  await expect(page.getByText('Admin', { exact: true }).first()).toBeVisible();
  await page.getByRole('button', { name: 'MLS Diagnostics' }).click();
  await expect(page.getByText('Active Nostr Route (#h)')).toBeVisible({ timeout: 10_000 });
  await page.keyboard.press('Escape');

  // 5. Verify the Marmot group also appears interleaved inside the unified `/dms` hub via SPA nav
  await page.getByRole('link', { name: /Messages/i }).first().click();
  await expect(page.getByRole('heading', { name: 'Messages', exact: true })).toBeVisible({
    timeout: 20_000,
  });
  await expect(page.getByText('E2E Secret Squad').first()).toBeVisible({ timeout: 20_000 });

  // 6. Full page reload + vault unlock on `/marmot` verifies MLS group & decrypted history survive IndexedDB!
  await gotoAndUnlock(page, '/marmot');
  await expect(page.getByRole('heading', { name: 'Marmot', exact: true })).toBeVisible({
    timeout: 25_000,
  });
  await expect(page.getByText('E2E Secret Squad').first()).toBeVisible({ timeout: 20_000 });
  await page.getByText('E2E Secret Squad').first().click();
  await expect(
    page.locator('section').getByText('Forward-secret hello persisted in IndexedDB vault').first(),
  ).toBeVisible({ timeout: 20_000 });

  expect(fatalErrors).toEqual([]);
});

test('/settings/messages toggles opt-in NIP-29/NIP-28 feeds and links to /marmot/devices', async ({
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
  await expect(page.getByRole('heading', { name: 'Messages', exact: true })).toBeVisible({
    timeout: 20_000,
  });

  // Navigate to `/settings/messages` via the `/dms` header settings link (SPA navigation)
  await page.getByRole('link', { name: 'Messaging settings' }).click();
  await expect(page.getByRole('heading', { name: 'Messages & Protocols' })).toBeVisible({
    timeout: 20_000,
  });

  // Enable opt-in NIP-29 Relay Groups and verify layout mode options appear
  await expect(page.getByText('NIP-29 Relay Groups Layout')).toBeHidden();
  await page.getByText('NIP-29 Relay Groups', { exact: true }).click();
  await expect(page.getByText('NIP-29 Relay Groups Layout')).toBeVisible({ timeout: 10_000 });
  await expect(page.getByRole('button', { name: 'Grouped by relay' })).toBeVisible();

  // Navigate to `/marmot/devices` via settings nav row (lazy-loads chunk:marmot)
  await page.getByText('Linked Devices & KeyPackages').click();
  await expect(page.getByText('Link Another Device (SAS Pairing)')).toBeVisible({
    timeout: 20_000,
  });

  expect(fatalErrors).toEqual([]);
});
