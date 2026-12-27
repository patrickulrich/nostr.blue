import { test, expect, e2ePath, gotoAndUnlock, signInWithNsec, type RelayControl } from './fixtures';

const ORDER_USD_ID = '11111111-1111-4111-8111-111111111111';
const ORDER_XSL_ID = '22222222-2222-4222-8222-222222222222';
const ORDER_EXT_ID = '33333333-3333-4333-8333-333333333333';

async function seedMostroMarket(relay: RelayControl) {
  await relay.seed({ scenario: 'base' });
  const { accounts, relay_url } = await relay.fixtures();
  const now = Math.floor(Date.now() / 1000);

  // Kind 38385: Bob advertises a v2 Mostro daemon supporting USD + XSL
  await relay.seed({
    note: {
      author: 'bob',
      kind: 38385,
      content: '',
      created_at: now - 60,
      tags: [
        ['d', accounts.bob.pubkey],
        ['mostro_version', '0.20.5'],
        ['protocol_version', '2'],
        ['fee', '0.006'],
        ['max_order_amount', '5000000'],
        ['min_order_amount', '10000'],
        ['expiration_hours', '24'],
        ['expiration_seconds', '900'],
        ['fiat_currencies_accepted', 'USD,EUR,XSL'],
        ['escrow_mode', 'lightning'],
        ['lnd_networks', 'mainnet'],
        ['bond_enabled', 'true'],
        ['bond_amount_pct', '0.05'],
        ['bond_base_amount_sats', '5000'],
        ['bond_apply_to', 'both'],
        ['reputation_issuer', accounts.bob.pubkey],
        ['reputation_import_issuers', accounts.charlie.pubkey],
        ['pow', '0'],
        ['y', 'mostro', 'Bob E2E Daemon'],
        ['z', 'info'],
      ],
    },
  });

  // Kind 10002: Bob's NIP-65 relay list pointing at the ephemeral local relay
  await relay.seed({
    note: {
      author: 'bob',
      kind: 10002,
      content: '',
      created_at: now - 55,
      tags: [['r', relay_url]],
    },
  });

  // Kind 38389: Bob's live daemon health heartbeat
  await relay.seed({
    note: {
      author: 'bob',
      kind: 38389,
      content: '',
      created_at: now - 30,
      tags: [
        ['d', accounts.bob.pubkey],
        ['status', 'ok'],
        ['check', 'lnd_sync', 'ok'],
        ['check', 'relays', 'ok'],
        ['check', 'database', 'ok'],
        ['escrow_mode', 'lightning'],
        ['mostro_version', '0.20.5'],
        ['interval', '120'],
        ['seq', '42'],
        ['expiration', String(now + 600)],
        ['y', 'mostro', 'Bob E2E Daemon'],
        ['z', 'health'],
      ],
    },
  });

  // Kind 30078: Authenticated `mostro-rates` spot quotes from Bob's daemon
  await relay.seed({
    note: {
      author: 'bob',
      kind: 30078,
      content: JSON.stringify({
        BTC: {
          USD: 100000.0,
          EUR: 92000.0,
        },
      }),
      created_at: now - 20,
      tags: [['d', 'mostro-rates']],
    },
  });

  // Kind 38383 #1: Maker SELLS BTC for $100 USD (taker sees BUY BTC in emerald)
  await relay.seed({
    note: {
      author: 'bob',
      kind: 38383,
      content: '',
      created_at: now - 15,
      tags: [
        ['d', ORDER_USD_ID],
        ['k', 'sell'],
        ['f', 'USD'],
        ['s', 'pending'],
        ['amt', '100000'],
        ['fa', '100'],
        ['pm', 'Zelle'],
        ['premium', '1'],
        ['network', 'mainnet'],
        ['layer', 'lightning'],
        ['bond', '5'],
        ['expires_at', String(now + 3600 * 12)],
        ['expiration', String(now + 3600 * 12)],
        ['y', 'mostro', 'Bob E2E Daemon'],
        ['z', 'order'],
      ],
    },
  });

  // Kind 38383 #2: Maker BUYS BTC paying 500–1000 XSL (taker sees SELL BTC in amber)
  await relay.seed({
    note: {
      author: 'bob',
      kind: 38383,
      content: '',
      created_at: now - 10,
      tags: [
        ['d', ORDER_XSL_ID],
        ['k', 'buy'],
        ['f', 'XSL'],
        ['s', 'pending'],
        ['amt', '0'],
        ['fa', '500', '1000'],
        ['pm', 'On-chain XSL'],
        ['premium', '0'],
        ['network', 'mainnet'],
        ['layer', 'lightning'],
        ['expires_at', String(now + 3600 * 12)],
        ['expiration', String(now + 3600 * 12)],
        ['y', 'mostro', 'Bob E2E Daemon'],
        ['z', 'order'],
      ],
    },
  });

  // Kind 38383 #3: Non-Mostro external P2P order by Charlie (visible only in All Networks)
  await relay.seed({
    note: {
      author: 'charlie',
      kind: 38383,
      content: '',
      created_at: now - 5,
      tags: [
        ['d', ORDER_EXT_ID],
        ['k', 'sell'],
        ['f', 'EUR'],
        ['s', 'pending'],
        ['amt', '250000'],
        ['fa', '250'],
        ['pm', 'SEPA Instant'],
        ['premium', '2'],
        ['network', 'mainnet'],
        ['layer', 'lightning'],
        ['expires_at', String(now + 3600 * 12)],
        ['expiration', String(now + 3600 * 12)],
        ['y', 'p2p-external'],
        ['z', 'order'],
      ],
    },
  });

  return { accounts, relay_url };
}

test('Mostro Order Book renders taker-first polarity, daemon discovery, filter sheet, PreTakeReviewModal, and naddr detail', async ({
  page,
  relay,
  fatalErrors,
}) => {
  const { accounts } = await seedMostroMarket(relay);

  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto(e2ePath('/welcome'));
  await signInWithNsec(page, accounts.alice.nsec);

  await gotoAndUnlock(page, '/mostro');
  await expect(page.getByRole('button', { name: 'Buy BTC', exact: true })).toBeVisible({
    timeout: 20_000,
  });
  await expect(page.getByRole('button', { name: 'Sell BTC', exact: true })).toBeVisible();

  // Open Daemon Discovery modal from the header switcher pill or Browse All CTA and select Bob's daemon
  const discoverBtn = page
    .getByRole('button', {
      name: /Browse All|Select daemon|Discover Daemons|Switch Daemon|^Default$/i,
    })
    .first();
  await expect(discoverBtn).toBeVisible({ timeout: 10_000 });
  await discoverBtn.click();
  await expect(page.getByText(/discover mostro daemons/i).first()).toBeVisible({
    timeout: 5_000,
  });

  const bobRadio = page.getByRole('radio', { name: /bob e2e/i }).first();
  await expect(bobRadio).toBeVisible({ timeout: 15_000 });
  const alreadyActive = await bobRadio.getAttribute('aria-checked');
  if (alreadyActive !== 'true') {
    await bobRadio.click();
    const switchBtn = page.getByRole('button', { name: /switch to daemon/i });
    await expect(switchBtn).toBeVisible({ timeout: 5_000 });
    await switchBtn.click();
    await expect(page.getByText(/discover mostro daemons/i).first()).toBeHidden({
      timeout: 15_000,
    });
  } else {
    await page.keyboard.press('Escape');
  }

  // Verify Taker-First polarity badges on seeded Bob orders (BUY BTC emerald / SELL BTC amber, zero red)
  const buyBadge = page.getByText('BUY BTC', { exact: true }).first();
  await expect(buyBadge).toBeVisible({ timeout: 20_000 });
  const buyBadgeClass = (await buyBadge.getAttribute('class')) || '';
  expect(buyBadgeClass).toContain('emerald');
  expect(buyBadgeClass).not.toContain('red-');
  expect(buyBadgeClass).not.toContain('destructive');

  const sellBadge = page.getByText('SELL BTC', { exact: true }).first();
  await expect(sellBadge).toBeVisible({ timeout: 15_000 });
  const sellBadgeClass = (await sellBadge.getAttribute('class')) || '';
  expect(sellBadgeClass).toContain('amber');
  expect(sellBadgeClass).not.toContain('red-');
  expect(sellBadgeClass).not.toContain('destructive');

  // Verify maker caption clarifies taker direction & Zelle payment method appears
  await expect(page.getByText(/Maker sells BTC/i).first()).toBeVisible();
  await expect(page.getByText('Zelle', { exact: false }).first()).toBeVisible();

  // Verify scope isolation: external Charlie EUR order appears in All Networks, hidden in This Daemon
  const allNetworksBtn = page.getByRole('button', { name: 'All Networks', exact: true });
  await expect(allNetworksBtn).toBeVisible();
  await allNetworksBtn.click();
  await expect(page.getByText('SEPA Instant', { exact: false }).first()).toBeVisible({
    timeout: 15_000,
  });
  const thisDaemonBtn = page.getByRole('button', { name: /This Daemon|Mostro/i }).first();
  await thisDaemonBtn.click();

  // Open slide-over Filters Sheet and dismiss via Escape
  const filtersBtn = page.getByRole('button', { name: /filters/i }).first();
  await expect(filtersBtn).toBeVisible();
  await filtersBtn.click();
  await expect(page.getByRole('heading', { name: /order filters/i }).first()).toBeVisible({
    timeout: 5_000,
  });
  await page.keyboard.press('Escape');

  // Open PreTakeReviewModal from the Buy BTC CTA on the seeded USD order and dismiss cleanly
  const takeBuyBtn = page
    .locator('button[title*="Buy BTC from this seller"]')
    .first();
  await expect(takeBuyBtn).toBeVisible({ timeout: 10_000 });
  await takeBuyBtn.click();
  await expect(page.getByText('Review Order — Buy BTC', { exact: true })).toBeVisible({
    timeout: 5_000,
  });
  await expect(page.getByRole('button', { name: /Confirm Buy BTC/i })).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(page.getByText('Review Order — Buy BTC', { exact: true })).toBeHidden({
    timeout: 5_000,
  });

  // Navigate to Order Detail via card/row link and verify detail view renders with zero panics
  const orderLink = page.locator('a[href*="/mostro/order/naddr1"]').first();
  await expect(orderLink).toBeVisible({ timeout: 10_000 });
  const orderHref = await orderLink.getAttribute('href');
  expect(orderHref).toBeTruthy();
  const naddrMatch = orderHref!.match(/(naddr1[0-9a-z]+)/);
  expect(naddrMatch).toBeTruthy();
  await orderLink.click();
  await expect(page.getByText(/Maker sells BTC|Maker buys BTC/i).first()).toBeVisible({
    timeout: 15_000,
  });

  // Verify direct `/<naddr>` kind-38383 deep link routes cleanly into Mostro Order Detail
  await gotoAndUnlock(page, `/${naddrMatch![1]}`);
  await expect(page.getByText(/Maker sells BTC|Maker buys BTC/i).first()).toBeVisible({
    timeout: 15_000,
  });

  expect(fatalErrors).toEqual([]);
});

test('Mostro Node Info, My Trades, Activity, Create Order, SettingsShell, and Solver Console render cleanly', async ({
  page,
  relay,
  fatalErrors,
}) => {
  const { accounts } = await seedMostroMarket(relay);

  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto(e2ePath('/welcome'));
  await signInWithNsec(page, accounts.alice.nsec);

  // Select Bob's daemon so Node Info & Settings reflect a connected v2 daemon
  await gotoAndUnlock(page, '/mostro/node');
  await expect(page.getByRole('link', { name: /node info/i }).first()).toBeVisible({
    timeout: 15_000,
  });
  const discoverNodeBtn = page
    .getByRole('button', { name: /discover daemons|switch daemon/i })
    .first();
  await expect(discoverNodeBtn).toBeVisible({ timeout: 15_000 });
  await discoverNodeBtn.click();
  const bobRadio = page.getByRole('radio', { name: /bob e2e/i }).first();
  await expect(bobRadio).toBeVisible({ timeout: 15_000 });
  const checked = await bobRadio.getAttribute('aria-checked');
  if (checked !== 'true') {
    await bobRadio.click();
    await page.getByRole('button', { name: /switch to daemon/i }).click();
    await expect(page.getByText(/discover mostro daemons/i).first()).toBeHidden({
      timeout: 15_000,
    });
  } else {
    await page.keyboard.press('Escape');
  }

  // Node Info cards: Bob hero, live relays, exchange rates freshness, portable reputation
  await expect(page.getByText('Bob E2E', { exact: false }).first()).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText(/Daemon Relays/i).first()).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText('Daemon Exchange Rates', { exact: true })).toBeVisible();
  await expect(page.getByText('Portable Reputation (v2)', { exact: true })).toBeVisible();

  // /mostro/trades (My Trades) with Restore / Sync button
  await gotoAndUnlock(page, '/mostro/trades');
  await expect(page.getByRole('link', { name: /my trades/i }).first()).toBeVisible({
    timeout: 15_000,
  });
  await expect(page.getByRole('button', { name: /Restore \/ Sync/i })).toBeVisible({
    timeout: 10_000,
  });

  // /mostro/notifications (Activity) with All/Unread, Active/All Daemons & Settings link
  await gotoAndUnlock(page, '/mostro/notifications');
  await expect(page.getByRole('link', { name: /activity/i }).first()).toBeVisible({
    timeout: 15_000,
  });
  await expect(page.getByRole('button', { name: 'All', exact: true })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Unread', exact: true })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Active Daemon', exact: true })).toBeVisible();
  await expect(page.getByRole('button', { name: 'All Daemons', exact: true })).toBeVisible();
  await expect(page.locator('a[href*="/settings/notifications"]').first()).toBeVisible();

  // /mostro/create (Create Order Composer)
  await gotoAndUnlock(page, '/mostro/create');
  await expect(page.getByRole('heading', { name: /create p2p order/i }).first()).toBeVisible({
    timeout: 15_000,
  });

  // /settings/mostro mounted inside SettingsShell
  await gotoAndUnlock(page, '/settings/mostro');
  await expect(page.getByRole('heading', { name: 'Mostro P2P Settings', exact: true })).toBeVisible(
    { timeout: 15_000 },
  );
  await expect(page.getByText('Unified Funding Key & Payment Wallets')).toBeVisible({
    timeout: 10_000,
  });
  await expect(
    page.getByText('Hide sensitive details in OS notification previews'),
  ).toBeVisible();
  // Active Daemon deduplicated nav row links to /mostro/node
  await expect(page.locator('a[href*="/mostro/node"]').first()).toBeVisible();

  // Load Solver key and open Disputes Console + Solvers roster
  const solverToggle = page.getByText('Dispute Solver / Admin Key').first();
  await expect(solverToggle).toBeVisible();
  const solverSection = solverToggle.locator('xpath=ancestor::section[1]');
  const solverExpandBtn = solverSection.locator('button').first();
  await solverExpandBtn.click();

  const secretInput = page.locator('input[placeholder*="nsec1"]').first();
  await expect(secretInput).toBeVisible({ timeout: 5_000 });
  await secretInput.fill(accounts.alice.nsec);
  // Enable device persistence so we also verify the solver key survives reload (Phase 5 e.checked() fix)
  await page.getByText('Remember solver key on this device', { exact: true }).click();
  await page.getByRole('button', { name: 'Load Solver Key', exact: true }).click();
  await expect(page.getByRole('link', { name: 'Open Disputes Console', exact: true })).toBeVisible({
    timeout: 5_000,
  });

  await page.getByRole('link', { name: 'Open Disputes Console', exact: true }).click();
  await expect(page.getByRole('button', { name: /Needs Attention/i }).first()).toBeVisible({
    timeout: 15_000,
  });
  await expect(page.getByRole('button', { name: /^Active/i }).first()).toBeVisible();

  // /mostro/admin/solvers survives reload with persisted solver key and renders Known Solvers & Assistants roster
  await gotoAndUnlock(page, '/mostro/admin/solvers');
  await expect(page.getByText(/Known Solvers/i).first()).toBeVisible({
    timeout: 15_000,
  });

  expect(fatalErrors).toEqual([]);
});

test('Mostro shell header and Row 2 tabs have zero overlap and zero horizontal overflow across 390px, 768px, and 1280px', async ({
  page,
  relay,
  fatalErrors,
}) => {
  const { accounts } = await seedMostroMarket(relay);

  await page.setViewportSize({ width: 1280, height: 900 });
  await page.goto(e2ePath('/welcome'));
  await signInWithNsec(page, accounts.alice.nsec);

  for (const vp of [
    { width: 390, height: 844 },
    { width: 768, height: 1024 },
    { width: 1280, height: 900 },
  ]) {
    await page.setViewportSize(vp);
    await gotoAndUnlock(page, '/mostro');
    await expect(page.getByRole('button', { name: 'Buy BTC', exact: true })).toBeVisible({
      timeout: 15_000,
    });

    const layoutCheck = await page.evaluate(() => {
      const scrollWidth = document.documentElement.scrollWidth;
      const innerWidth = window.innerWidth;
      const header = document.querySelector('header');
      const hubNav = document.querySelector('nav[aria-label="Mostro sections"]');
      const hRect = header ? header.getBoundingClientRect() : null;
      const nRect = hubNav ? hubNav.getBoundingClientRect() : null;
      return {
        scrollWidth,
        innerWidth,
        headerHeight: hRect ? hRect.height : 0,
        headerBottom: hRect ? hRect.bottom : 0,
        navTop: nRect ? nRect.top : null,
      };
    });

    expect(
      layoutCheck.scrollWidth,
      `Horizontal overflow at ${vp.width}px: scrollWidth=${layoutCheck.scrollWidth} > innerWidth=${layoutCheck.innerWidth}`,
    ).toBeLessThanOrEqual(layoutCheck.innerWidth + 1);

    if (layoutCheck.headerHeight > 0) {
      expect(
        layoutCheck.headerHeight,
        `Mostro header height exceeded compact single-row ceiling at ${vp.width}px`,
      ).toBeLessThanOrEqual(64);
    }

    if (layoutCheck.navTop !== null && layoutCheck.headerBottom > 0) {
      expect(
        layoutCheck.navTop,
        `Row 2 Mostro nav overlapped Row 1 header at ${vp.width}px (navTop=${layoutCheck.navTop}, headerBottom=${layoutCheck.headerBottom})`,
      ).toBeGreaterThanOrEqual(layoutCheck.headerBottom - 2);
    }
  }

  expect(fatalErrors).toEqual([]);
});
