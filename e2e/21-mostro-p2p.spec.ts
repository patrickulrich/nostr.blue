import { test, expect, e2ePath, gotoAndUnlock, signInWithNsec } from './fixtures';

test('Mostro P2P hub, Node Info, My Trades, Activity, Create Order, and Settings render with zero WASM panics', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });
  const { accounts } = await relay.fixtures();

  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto(e2ePath('/welcome'));
  await signInWithNsec(page, accounts.alice.nsec);

  // 1. /mostro Order Book renders without AlreadyBorrowed panic and exposes taker-oriented tabs
  await gotoAndUnlock(page, '/mostro');
  await expect(page.getByRole('button', { name: 'Buy BTC', exact: true })).toBeVisible({
    timeout: 20_000,
  });
  await expect(page.getByRole('button', { name: 'Sell BTC', exact: true })).toBeVisible();

  // Open slide-over Filters Sheet and dismiss
  const filtersBtn = page.getByRole('button', { name: /filters/i }).first();
  await expect(filtersBtn).toBeVisible();
  await filtersBtn.click();
  await expect(page.getByRole('heading', { name: /order filters/i }).first()).toBeVisible({
    timeout: 5_000,
  });
  await page.keyboard.press('Escape');

  // Open Daemon Discovery modal from header switcher or empty-state CTA and dismiss
  const discoverBtn = page
    .getByRole('button', { name: /select daemon|discover daemons|switch daemon/i })
    .first();
  if (await discoverBtn.isVisible().catch(() => false)) {
    await discoverBtn.click();
    await expect(page.getByText(/discover mostro daemons/i).first()).toBeVisible({
      timeout: 5_000,
    });
    await page.keyboard.press('Escape');
  }

  // 2. /mostro/node (Node Info & Capabilities)
  await gotoAndUnlock(page, '/mostro/node');
  await expect(page.getByRole('link', { name: /node info/i }).first()).toBeVisible({
    timeout: 15_000,
  });

  // 3. /mostro/trades (My Trades)
  await gotoAndUnlock(page, '/mostro/trades');
  await expect(page.getByRole('link', { name: /my trades/i }).first()).toBeVisible({
    timeout: 15_000,
  });

  // 4. /mostro/notifications (Activity)
  await gotoAndUnlock(page, '/mostro/notifications');
  await expect(page.getByRole('link', { name: /activity/i }).first()).toBeVisible({
    timeout: 15_000,
  });

  // 5. /mostro/create (Create Order Composer)
  await gotoAndUnlock(page, '/mostro/create');
  await expect(page.getByRole('heading', { name: /create p2p order/i }).first()).toBeVisible({
    timeout: 15_000,
  });

  // 6. /settings/mostro (Redesigned Mostro Settings + OS notification privacy toggle)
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

  // 7. Mobile viewport sanity check on /mostro (single 52px header, no crash)
  await page.setViewportSize({ width: 390, height: 844 });
  await gotoAndUnlock(page, '/mostro');
  await expect(page.getByRole('button', { name: 'Buy BTC', exact: true })).toBeVisible({
    timeout: 15_000,
  });

  expect(fatalErrors).toEqual([]);
});
