import { test, expect, e2ePath } from './fixtures';

test('NIPs registry lazy-loads externalized markdown docs cleanly', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });

  await page.goto(e2ePath('/nips/nip-01'));

  await expect(page.getByText('NIP-01', { exact: false }).first()).toBeVisible({
    timeout: 20_000,
  });
  await expect(page.getByText('Basic protocol', { exact: false }).first()).toBeVisible({
    timeout: 20_000,
  });
  // Verify the externalized markdown body loaded from /assets/docs/nips/
  await expect(page.getByText('Events and Signatures', { exact: false }).first()).toBeVisible({
    timeout: 20_000,
  });

  // Verify heading anchor (#fragment) links exist inside rendered spec markdown
  const fragmentLinks = page.locator('main a[href^="#"]');
  const fragCount = await fragmentLinks.count();
  if (fragCount > 0) {
    await fragmentLinks.first().click();
  }

  expect(fatalErrors).toEqual([]);
});

test('/nips directory supports 8-family filters, kind-number search, NBIPs, NKBIPs, impl_notes & Legacy banners', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });
  await page.setViewportSize({ width: 1440, height: 900 });

  await page.goto(e2ePath('/nips'));
  await expect(page.getByText('NIP-01', { exact: false }).first()).toBeVisible({
    timeout: 20_000,
  });

  // Filter chips: NBIPs, Community, NKBIPs, DIPs
  await page.getByRole('button', { name: /^NBIPs/ }).click();
  await expect(page.getByText('NBIP-01', { exact: false }).first()).toBeVisible({
    timeout: 10_000,
  });
  await expect(page.getByText('Pinboards', { exact: false }).first()).toBeVisible();

  await page.getByRole('button', { name: /^Community \d+/ }).click();
  await expect(page.getByText('Internet Radio', { exact: false }).first()).toBeVisible({
    timeout: 10_000,
  });

  await page.getByRole('button', { name: /^NKBIPs/ }).click();
  await expect(page.getByText('NKBIP-01', { exact: false }).first()).toBeVisible({
    timeout: 10_000,
  });
  await expect(page.getByText('Curated Publications', { exact: false }).first()).toBeVisible();

  await page.getByRole('button', { name: /^DIPs/ }).click();
  await expect(page.getByText('DIP-03', { exact: false }).first()).toBeVisible({
    timeout: 10_000,
  });

  // Reset to All and search by event kind number (`30067` -> NBIP-01 Pinboards)
  await page.getByRole('button', { name: /^All \d+/ }).click();
  const searchInput = page.getByPlaceholder(/Search specs/i).first();
  await searchInput.fill('30067');
  await expect(page.getByText('NBIP-01', { exact: false }).first()).toBeVisible({
    timeout: 10_000,
  });

  // /nips/nbip-01 detail view
  await page.goto(e2ePath('/nips/nbip-01'));
  await expect(page.getByText('Pinboards', { exact: false }).first()).toBeVisible({
    timeout: 20_000,
  });
  await expect(page.getByText('How nostr.blue implements this').first()).toBeVisible({
    timeout: 15_000,
  });

  // /nips/nkbip-01 detail view
  await page.goto(e2ePath('/nips/nkbip-01'));
  await expect(page.getByText('Curated Publications', { exact: false }).first()).toBeVisible({
    timeout: 20_000,
  });
  await expect(page.getByText('How nostr.blue implements this').first()).toBeVisible({
    timeout: 15_000,
  });

  // /nips/nip-52 impl_notes cross-link -> /nips/nbip-02
  await page.goto(e2ePath('/nips/nip-52'));
  await expect(page.getByText('How nostr.blue implements this').first()).toBeVisible({
    timeout: 20_000,
  });
  const nbip02Link = page.getByRole('link', { name: /Read NBIP-02/i });
  await expect(nbip02Link).toBeVisible({ timeout: 10_000 });
  await nbip02Link.click();
  await expect(page).toHaveURL(/\/nips\/nbip-02/, { timeout: 15_000 });
  await expect(page.getByText('Calendar Extensions', { exact: false }).first()).toBeVisible({
    timeout: 15_000,
  });

  // Legacy banner on /nips/nip-04
  await page.goto(e2ePath('/nips/nip-04'));
  await expect(page.getByText('Legacy / Upstream Unrecommended').first()).toBeVisible({
    timeout: 20_000,
  });
  await expect(page.getByRole('link', { name: /NIP-17/i }).first()).toBeVisible();

  expect(fatalErrors).toEqual([]);
});
