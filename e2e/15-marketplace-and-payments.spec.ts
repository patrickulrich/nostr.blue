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
  await expect(
    page.getByRole('heading', { name: 'Currencies & Payment Providers', exact: true }),
  ).toBeVisible({ timeout: 10_000 });
  await expect(page.getByRole('heading', { name: 'Bitcoin', exact: true })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Scruple', exact: true })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Bitcoin Cash', exact: true })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Unified 24-Word BIP-39 Funding Key' })).toBeVisible();
  await expect(page.getByText('Secondary Display Currency')).toBeVisible();

  // Derived wallet key paths (Spark, Cashu, Mostro, Scruple, Bitcoin Cash) should be visible under the Funding Key portal
  await expect(page.getByText('Spark Bitcoin Lightning', { exact: true })).toBeVisible();
  await expect(page.getByText(/m\/8797555'\/1'\//)).toBeVisible();
  await expect(page.getByText(/m\/44'\/1237'\/17375'\/0\/0/)).toBeVisible();
  await expect(page.getByText(/scruple-hd-v1/)).toBeVisible();
  await expect(page.getByText(/m\/44'\/145'\/0'/)).toBeVisible();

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

  // Open Cashu in unified /wallet, create wallet with mocked mint, reload via legacy
  // /cashuwallet redirect & refresh to verify zero WASM executor panics on both
  // fresh-add and DB-reloaded CDK wallets.
  await page.getByRole('link', { name: 'Open Cashu', exact: true }).click();
  await expect(page).toHaveURL(/\/wallet\?asset=btc&wallet=cashu/, { timeout: 15_000 });
  await expect(page.getByRole('heading', { name: 'Wallet', exact: true })).toBeVisible({
    timeout: 20_000,
  });
  await page.getByRole('button', { name: 'Create Wallet with Default Mint', exact: true }).click();
  await expect(page.getByRole('heading', { name: 'Tokens by Mint', exact: true })).toBeVisible({
    timeout: 25_000,
  });

  // Full page reload via retired /cashuwallet redirect -> /wallet?asset=btc&wallet=cashu
  await gotoAndUnlock(page, '/cashuwallet');
  await expect(page).toHaveURL(/\/wallet\?asset=btc&wallet=cashu/, { timeout: 15_000 });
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

test('/scruplewallet redirects to /wallet?asset=xsl, boots dual-pocket wallet, toggles units, opens QR scanner, switches tabs, and honors legacy aliases', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });
  const { accounts } = await relay.fixtures();

  // Mock scruple-electrum JSON-RPC & health endpoints locally so L1 sync runs cleanly offline.
  await page.route('https://electrum.scruple.money/**', async (route) => {
    const url = new URL(route.request().url());
    if (url.pathname.endsWith('/health')) {
      return route.fulfill({
        status: 200,
        contentType: 'application/json',
        json: { height: 142_810, tip_hash: 'aa'.repeat(32), mempool_txs: 2 },
      });
    }
    const postData = route.request().postDataJSON() as { id?: number; method?: string } | null;
    const id = postData?.id ?? 1;
    const method = postData?.method ?? '';
    let result: unknown = null;
    switch (method) {
      case 'server.features':
        result = {
          network: 'mainnet',
          coinbase_maturity: 24,
          dust_floor: 546,
          min_relay_fee_per_byte: 1,
        };
        break;
      case 'blockchain.headers.get_tip':
        result = { height: 142_810, hex: 'aa'.repeat(32) };
        break;
      case 'blockchain.estimatefee':
        result = 1;
        break;
      case 'mempool.get_info':
        result = { tx_count: 2, total_bytes: 1200, min_fee_rate: 1 };
        break;
      case 'blockchain.address.listunspent_batch':
      case 'blockchain.dsproof.list':
        result = [];
        break;
      case 'blockchain.address.get_history_batch':
        result = { total: 0, items: [] };
        break;
      default:
        result = {};
        break;
    }
    return route.fulfill({
      status: 200,
      contentType: 'application/json',
      json: { jsonrpc: '2.0', id, result },
    });
  });

  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto(e2ePath('/welcome'));
  await signInWithNsec(page, accounts.alice.nsec);

  await gotoAndUnlock(page, '/scruplewallet');
  await expect(page).toHaveURL(/\/wallet\?asset=xsl/, { timeout: 15_000 });
  await expect(page.getByRole('heading', { name: 'Wallet', exact: true })).toBeVisible({
    timeout: 20_000,
  });

  // Accept Scruple experimental terms modal
  const acceptBtn = page.getByRole('button', {
    name: 'I Understand & Enable Scruple Wallet',
    exact: true,
  });
  await expect(acceptBtn).toBeVisible({ timeout: 20_000 });
  await acceptBtn.click();

  // Scruple must require an explicit 24-word phrase (never silently generate one).
  await expect(
    page.getByRole('heading', { name: '24-Word Post-Quantum Funding Key Required', exact: true }),
  ).toBeVisible({ timeout: 20_000 });
  await page.getByRole('button', { name: 'Set or Import 24 Words', exact: true }).click();
  await page.getByRole('button', { name: 'Generate Fresh 24 Words', exact: true }).click();
  await page.getByRole('button', { name: 'Save & Initialize', exact: true }).click();

  // Scruple 6-tab underline bar should render once wallet initializes
  const tablist = page.getByRole('tablist', { name: 'Scruple wallet tabs' });
  await expect(tablist).toBeVisible({ timeout: 30_000 });
  for (const label of ['Home', 'Spending', 'Saving', 'Move', 'Activity', 'Settings']) {
    await expect(tablist.getByRole('tab', { name: label, exact: true })).toBeVisible();
  }

  // 1-tap unit toggle (XSL <-> grains)
  const unitBtn = page.getByRole('button', { name: 'XSL', exact: true });
  await expect(unitBtn).toBeVisible();
  await unitBtn.click();
  await expect(page.getByRole('button', { name: 'grains', exact: true })).toBeVisible();
  await page.getByRole('button', { name: 'grains', exact: true }).click();
  await expect(page.getByRole('button', { name: 'XSL', exact: true })).toBeVisible();

  // Scruple QR scanner modal opens and closes cleanly
  await page.getByRole('button', { name: 'Scan QR', exact: true }).click();
  await expect(page.getByRole('dialog')).toBeVisible({ timeout: 10_000 });
  await page.keyboard.press('Escape');
  await expect(page.getByRole('dialog')).toBeHidden({ timeout: 10_000 });

  // Switch across redesigned tabs + Settings view
  await tablist.getByRole('tab', { name: 'Spending', exact: true }).click();
  await expect(page).toHaveURL(/tab=spending/);
  await tablist.getByRole('tab', { name: 'Saving', exact: true }).click();
  await expect(page).toHaveURL(/tab=saving/);
  await tablist.getByRole('tab', { name: 'Move', exact: true }).click();
  await expect(page).toHaveURL(/tab=move/);
  await tablist.getByRole('tab', { name: 'Activity', exact: true }).click();
  await expect(page).toHaveURL(/tab=activity/);

  // Mints shortcut pill opens Settings view (`Mints · Tips · Network · Restore`)
  await page.getByRole('button', { name: 'Scruple mints and settings', exact: true }).click();
  await expect(page).toHaveURL(/tab=settings/);

  // Backward-compatible legacy redirect + query aliases (`?tab=bridge` -> Move, `?tab=onchain` -> Saving)
  await gotoAndUnlock(page, '/scruplewallet?tab=bridge');
  await expect(page).toHaveURL(/\/wallet\?asset=xsl&tab=bridge/, { timeout: 15_000 });
  await expect(
    page.getByRole('tablist', { name: 'Scruple wallet tabs' }).getByRole('tab', { name: 'Move', exact: true }),
  ).toHaveAttribute('aria-selected', 'true', { timeout: 25_000 });

  await gotoAndUnlock(page, '/scruplewallet?tab=onchain');
  await expect(page).toHaveURL(/\/wallet\?asset=xsl&tab=onchain/, { timeout: 15_000 });
  await expect(
    page.getByRole('tablist', { name: 'Scruple wallet tabs' }).getByRole('tab', { name: 'Saving', exact: true }),
  ).toHaveAttribute('aria-selected', 'true', { timeout: 25_000 });

  expect(fatalErrors).toEqual([]);
});

test('/marketplace redesign: 6-tab hub, URL facets, product detail, cart sheet, checkout, Seller Studio, shipping policy & Event Market v2', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });
  const { accounts } = await relay.fixtures();

  // Seed a physical NIP-99 listing with weight and categories for URL facet & checkout verification
  await relay.seed({
    note: {
      author: 'bob',
      kind: 30402,
      content: 'Precision **titanium** seed backup kit with tamper-evident seals.',
      tags: [
        ['d', 'e2e-titanium-seed-kit'],
        ['title', 'E2E Titanium Seed Kit'],
        ['summary', 'Fireproof backup kit for hardware wallets'],
        ['price', '79.00', 'USD'],
        ['stock', '12'],
        ['type', 'simple', 'physical'],
        ['visibility', 'on-sale'],
        ['weight', '350', 'g'],
        ['t', 'hardware'],
        ['t', 'security'],
      ],
    },
  });

  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto(e2ePath('/welcome'));
  await signInWithNsec(page, accounts.alice.nsec);

  // 1. Verify 6-tab header & URL-synced browse facets
  await gotoAndUnlock(page, '/marketplace?cat=hardware&instock=1&sort=price_asc');
  await expect(page.getByText('E2E Titanium Seed Kit')).toBeVisible({ timeout: 20_000 });
  for (const tabLabel of ['Discover', 'Merchants', 'Events', 'Collections', 'Orders', 'Seller Studio']) {
    await expect(page.getByRole('link', { name: new RegExp(tabLabel) }).first()).toBeVisible({
      timeout: 10_000,
    });
  }

  // 2. Open Product Detail (canonical NIP-19 /naddr1... or /marketplace/product/:naddr), verify Ask AI, add to Cart & open modular Checkout
  await page.getByText('E2E Titanium Seed Kit').first().click();
  await expect(page).toHaveURL(/(\/marketplace\/product\/|\/naddr1)/, { timeout: 15_000 });
  await expect(page.getByRole('button', { name: /Ask AI/i })).toBeVisible({ timeout: 15_000 });
  await page.getByRole('button', { name: /Add to Cart/i }).first().click();

  await gotoAndUnlock(page, '/marketplace/checkout');
  await expect(page.getByText('E2E Titanium Seed Kit').first()).toBeVisible({ timeout: 15_000 });

  // 3. Unified Orders Workbench
  await gotoAndUnlock(page, '/marketplace/orders');
  await expect(page.getByRole('button', { name: /Refresh/i })).toBeVisible({ timeout: 15_000 });

  // 4. Seller Studio: 5-check Readiness, SVG Analytics, Sync Catalog, Shipping Policy Composer & Event Market v2 Composer
  await gotoAndUnlock(page, '/marketplace/merchant');
  await expect(page.getByRole('heading', { name: 'Seller Studio', exact: true })).toBeVisible({
    timeout: 15_000,
  });
  await expect(page.getByRole('heading', { name: 'Storefront Analytics', exact: true })).toBeVisible({
    timeout: 10_000,
  });
  await expect(page.getByRole('button', { name: /Sync Catalog/i })).toBeVisible({ timeout: 10_000 });

  await gotoAndUnlock(page, '/marketplace/shipping/policy');
  await expect(page.getByText('Weight-Banded Shipping Policy').first()).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText('Live Quote Tester').first()).toBeVisible({ timeout: 10_000 });

  await gotoAndUnlock(page, '/marketplace/events/new');
  await expect(page.getByText('Host an Event Market').first()).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText('Vendor Roster (v2)').first()).toBeVisible({ timeout: 10_000 });

  expect(fatalErrors).toEqual([]);
});
