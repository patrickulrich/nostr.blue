import { test, expect, e2ePath } from './fixtures';

test('guest deep-link access stays unblocked and /welcome Browse as Guest navigates to Home', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });
  await page.goto(e2ePath('/welcome'));
  await expect(page.getByText('Welcome to nostr.blue')).toBeVisible({ timeout: 20_000 });
  await page.getByRole('link', { name: /browse as guest/i }).click();
  await expect(page).toHaveURL(/\/(\?(list=|e2e_relay=).*)?$/);
  expect(fatalErrors).toEqual([]);
});

test('/welcome enforces unified terms, generates 12-word Funds Key, and completes 5-step onboarding', async ({
  page,
  relay,
  fatalErrors,
}) => {
  const { accounts } = await relay.fixtures();
  await relay.seed({ scenario: 'base' });
  await relay.seed({
    note: {
      author: 'bob',
      kind: 39089,
      content: '',
      tags: [
        ['d', 'nostr-starter-e2e'],
        ['title', 'Nostr Builders Pack'],
        ['description', 'Core Nostr & Bitcoin builders for E2E onboarding'],
        ['p', accounts.bob.pubkey],
        ['p', accounts.charlie.pubkey],
      ],
    },
  });

  await page.goto(e2ePath('/welcome'));
  await expect(page.getByText('Welcome to nostr.blue')).toBeVisible({ timeout: 20_000 });

  // Switch to Create Account tab
  await page.getByRole('button', { name: 'Create Account', exact: true }).click();
  await page.locator('input[placeholder="Create encryption password (8+ characters)"]').fill('e2e-welcome-pass-123');
  await page.locator('input[placeholder="Confirm encryption password"]').fill('e2e-welcome-pass-123');

  // Trying to create without accepting Terms shows validation error
  await page.getByTestId('welcome-create-account-btn').click();
  await expect(page.getByText(/please accept the terms/i)).toBeVisible();

  // Accept unified App-Wide Terms and generate account
  await page.getByTestId('welcome-terms-checkbox').check();
  await page.getByTestId('welcome-create-account-btn').click();
  await expect(page.getByText(/save your new nostr private key/i)).toBeVisible({ timeout: 15_000 });
  await page.getByRole('button', { name: /continue setup/i }).click();

  // Step 3: 12-word Funds Recovery Phrase
  await expect(
    page.getByRole('heading', { name: /12-word funds recovery phrase/i }),
  ).toBeVisible({ timeout: 15_000 });
  await page.getByTestId('welcome-funds-confirm-checkbox').check();
  await page.getByTestId('welcome-funds-continue-btn').click();

  // Step 4: Follow Packs (should display the seeded kind-39089 pack)
  await expect(
    page.getByRole('heading', { name: /find people with follow packs/i }),
  ).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText('Nostr Builders Pack')).toBeVisible({ timeout: 15_000 });
  await page.getByRole('button', { name: 'Select Pack', exact: true }).click();
  await page.getByTestId('welcome-follows-continue-btn').click();

  // Step 5: Feature Hubs -> Finish
  await expect(
    page.getByRole('heading', { name: /customize your feature hubs/i }),
  ).toBeVisible({ timeout: 15_000 });
  await page.getByTestId('welcome-finish-btn').click();

  await expect(page.locator('#main')).toBeVisible({ timeout: 20_000 });
  expect(fatalErrors).toEqual([]);
});
