import { test, expect, e2ePath, gotoAndUnlock, signInWithNsec } from './fixtures';

test('/settings/payments exposes multi-rail wallet controls and unified BIP-39 funding key portal', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });
  const { accounts } = await relay.fixtures();

  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto(e2ePath('/welcome'));
  await signInWithNsec(page, accounts.alice.nsec);

  await gotoAndUnlock(page, '/settings/payments');
  await expect(page.getByRole('heading', { name: 'Payments & Wallets', exact: true })).toBeVisible({
    timeout: 20_000,
  });
  await expect(page.getByText('Available Wallets & Payment Rails')).toBeVisible({ timeout: 10_000 });
  await expect(page.getByRole('heading', { name: 'Unified 24-Word BIP-39 Funding Key' })).toBeVisible();
  await expect(page.getByText('Secondary Display Currency')).toBeVisible();

  // Derived wallet key paths (Cashu, Mostro, Scruple) should be visible under the Funding Key portal
  await expect(page.getByText(/m\/44'\/1237'\/17375'\/0\/0/)).toBeVisible();
  await expect(page.getByText(/scruple-hd-v1/)).toBeVisible();

  // Mock default Cashu mint endpoints locally so CDK executes real WASM HTTP calls
  // (exercises both add_mint and reload -> load_wallets -> set_mint_config without
  // hitting cdk_common::task::spawn / tokio::task::spawn_local outside a LocalSet).
  let mintInfoHits = 0;
  await page.route('https://mint.minibits.cash/**', (route) => {
    const pathname = new URL(route.request().url()).pathname;
    if (pathname.endsWith('/v1/info')) {
      mintInfoHits += 1;
      return route.fulfill({
        status: 200,
        contentType: 'application/json',
        json: {
          name: 'E2E Mock Mint',
          pubkey: '02' + '11'.repeat(32),
          version: 'e2e-mock/0.1',
          nuts: {
            '4': { methods: [{ method: 'bolt11', unit: 'sat' }], disabled: false },
            '5': { methods: [{ method: 'bolt11', unit: 'sat' }], disabled: false },
          },
        },
      });
    }
    if (pathname.endsWith('/v1/keysets')) {
      return route.fulfill({
        status: 200,
        contentType: 'application/json',
        json: {
          keysets: [
            { id: '009a1f293253e41e', unit: 'sat', active: true, input_fee_ppk: 0 },
          ],
        },
      });
    }
    if (pathname.endsWith('/v1/keys') || pathname.includes('/v1/keys/')) {
      return route.fulfill({
        status: 200,
        contentType: 'application/json',
        json: {
          keysets: [
            {
              id: '009a1f293253e41e',
              unit: 'sat',
              keys: {
                '1': '0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798',
              },
            },
          ],
        },
      });
    }
    return route.fulfill({ status: 404, contentType: 'application/json', json: {} });
  });

  // Open Cashu Wallet in-app, create wallet with mocked mint, reload & refresh to
  // verify zero WASM executor panics on both fresh-add and DB-reloaded CDK wallets.
  await page.locator('a[href="/cashuwallet"]').click();
  await expect(page).toHaveURL(/\/cashuwallet/, { timeout: 15_000 });
  await expect(page.getByRole('heading', { name: /Cashu Wallet/i }).first()).toBeVisible({
    timeout: 20_000,
  });
  await page.getByRole('button', { name: 'Create Wallet with Default Mint', exact: true }).click();
  await expect(page.getByRole('heading', { name: 'Tokens by Mint', exact: true })).toBeVisible({
    timeout: 25_000,
  });

  // Full page reload triggers WalletRepositoryBuilder::build() -> load_wallets() -> WASM connector rebind
  await gotoAndUnlock(page, '/cashuwallet');
  await expect(page.getByRole('heading', { name: 'Tokens by Mint', exact: true })).toBeVisible({
    timeout: 25_000,
  });
  const refreshBtn = page.getByRole('button', { name: 'Refresh wallet', exact: true });
  await expect(refreshBtn).toBeVisible({ timeout: 10_000 });
  await refreshBtn.click();
  await expect(refreshBtn).toBeEnabled({ timeout: 15_000 });
  expect(mintInfoHits).toBeGreaterThanOrEqual(1);

  expect(fatalErrors).toEqual([]);
});

test('/marketplace renders seeded NIP-99 listings with native primary currency and read-only /marketplace/legacy NIP-15 archive', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });

  // Seed a NIP-99 Kind-30402 physical product in USD
  await relay.seed({
    note: {
      author: 'bob',
      kind: 30402,
      content: 'Hand-forged copper Bitcoin coin press for E2E verification.',
      tags: [
        ['d', 'e2e-copper-press'],
        ['title', 'E2E Copper Coin Press'],
        ['summary', 'Hand-forged press shipped worldwide'],
        ['price', '49.00', 'USD'],
        ['stock', '7'],
        ['t', 'bitcoin'],
        ['t', 'hardware'],
      ],
    },
  });

  // Seed a legacy NIP-15 Kind-30017 stall and Kind-30018 product
  await relay.seed({
    note: {
      author: 'charlie',
      kind: 30017,
      content: JSON.stringify({
        id: 'e2e-legacy-stall',
        name: 'Charlie Legacy Hardware Stall',
        description: 'Read-only NIP-15 archive stall for E2E check',
        currency: 'USD',
        shipping: [{ id: 'world', name: 'Worldwide', cost: 10, regions: ['World'] }],
      }),
      tags: [['d', 'e2e-legacy-stall']],
    },
  });
  await relay.seed({
    note: {
      author: 'charlie',
      kind: 30018,
      content: JSON.stringify({
        id: 'e2e-legacy-prod',
        stall_id: 'e2e-legacy-stall',
        name: 'Legacy Steel Seed Plate',
        description: 'Classic NIP-15 steel backup plate',
        currency: 'USD',
        price: 25,
        quantity: 4,
      }),
      tags: [
        ['d', 'e2e-legacy-prod'],
        ['t', 'hardware'],
      ],
    },
  });

  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto(e2ePath('/marketplace'));

  // Main redesigned Marketplace hub shows the seeded NIP-99 listing with native USD primary price
  await expect(page.getByText('E2E Copper Coin Press')).toBeVisible({ timeout: 20_000 });
  await expect(page.getByText('$49.00').first()).toBeVisible({ timeout: 10_000 });

  // Merchants directory and Event Markets routes load cleanly
  await page.goto(e2ePath('/marketplace/merchants'));
  await expect(page.getByRole('heading', { name: /merchants/i }).first()).toBeVisible({
    timeout: 15_000,
  });

  await page.goto(e2ePath('/marketplace/events'));
  await expect(page.getByText(/event markets/i).first()).toBeVisible({ timeout: 15_000 });

  // Dedicated quiet read-only Legacy NIP-15 archive displays seeded stall & product
  await page.goto(e2ePath('/marketplace/legacy'));
  await expect(page.getByText('Legacy NIP-15 Archive (Read-Only)')).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText('Charlie Legacy Hardware Stall')).toBeVisible({ timeout: 15_000 });

  await page.getByRole('button', { name: /Products/i }).click();
  await expect(page.getByText('Legacy Steel Seed Plate')).toBeVisible({ timeout: 15_000 });

  expect(fatalErrors).toEqual([]);
});
