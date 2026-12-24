import { test, expect, e2ePath } from './fixtures';

test('signed-out / redirects to /welcome with Google & QR nostrconnect sign-in, and Browse as Guest navigates to /explore', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });
  await page.goto(e2ePath('/'));
  await expect(page).toHaveURL(/\/welcome(\?.*)?$/, { timeout: 20_000 });
  await expect(page.getByText('Welcome to nostr.blue')).toBeVisible({ timeout: 20_000 });
  await expect(page.getByText('Connect your account to see your feed')).toBeHidden();

  // Integrated Google Sign-In and NIP-46 QR pairing must be present directly on /welcome
  await expect(page.getByTestId('welcome-google-signin-btn')).toBeVisible();
  const qrBtn = page.getByTestId('welcome-qr-connect-btn');
  await expect(qrBtn).toBeVisible();

  // Terms are enforced before starting QR pairing
  await qrBtn.click();
  await expect(page.getByText(/please accept the terms/i)).toBeVisible();

  // Accepting Terms and clicking QR pairing renders a nostrconnect:// QR code & URI
  await page.getByTestId('welcome-terms-checkbox').check();
  await qrBtn.click();
  await expect(
    page.getByRole('img', { name: 'Nostr Connect pairing QR code' }),
  ).toBeVisible({ timeout: 10_000 });
  await expect(page.locator('input[readonly]')).toHaveValue(/^nostrconnect:\/\//, {
    timeout: 10_000,
  });
  await page.getByRole('button', { name: /cancel qr pairing/i }).click();
  await expect(qrBtn).toBeVisible();

  // Browse as Guest navigates to /explore cleanly without redirecting back to /welcome
  await page.getByRole('link', { name: /browse as guest/i }).click();
  await expect(page).toHaveURL(/\/explore(\?.*)?$/, { timeout: 15_000 });
  expect(fatalErrors).toEqual([]);
});

test('/welcome enforces unified terms, generates 24-word Funds Key, and completes 6-step onboarding', async ({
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
  const continueSetupBtn = page.getByRole('button', { name: /continue setup/i });
  await expect(continueSetupBtn).toBeDisabled();
  await page.getByTestId('welcome-nsec-backup-confirm').check();
  await expect(continueSetupBtn).toBeEnabled();
  await continueSetupBtn.click();

  // Step 3: 24-word Funds Recovery Phrase
  await expect(
    page.getByRole('heading', { name: /24-word funds recovery phrase/i }),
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

  // Step 5: Feature Hubs + Inline Blossom Media Storage -> Controls Fold-Out Tour
  await expect(
    page.getByRole('heading', { name: /customize your feature hubs/i }),
  ).toBeVisible({ timeout: 15_000 });
  await expect(page.getByTestId('welcome-blossom-setup')).toBeVisible({ timeout: 10_000 });
  await page.getByTestId('welcome-hubs-continue-btn').click();

  // Step 6: Interactive + Fold-Out Tour -> Finish
  await expect(
    page.getByRole('heading', { name: /one \+ button to create anything/i }),
  ).toBeVisible({ timeout: 15_000 });
  await page.getByTestId('welcome-finish-btn').click();

  await expect(page.locator('#main')).toBeVisible({ timeout: 20_000 });

  // Verify the background onboarding publisher actually emitted a kind 10063 Blossom server list
  await expect
    .poll(async () => (await relay.events(10063)).length, { timeout: 15_000 })
    .toBeGreaterThan(0);

  expect(fatalErrors).toEqual([]);
});
