import { test, expect, e2ePath } from './fixtures';

test('3-tier adaptive shell switches cleanly across desktop, tablet, and mobile viewports', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });

  const desktopNav = page.locator('aside[aria-label="Primary navigation"]');
  const tabletRail = page.locator('aside[aria-label="Compact navigation rail"]');
  const mobileBar = page.locator('nav[aria-label="Mobile bottom navigation"]');

  // 1. Desktop (1440x900): permanent sidebar visible, rail and bottom bar hidden
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto(e2ePath('/'));
  await expect(page.locator('#main')).toBeVisible();
  await expect(desktopNav).toBeVisible();
  await expect(tabletRail).toBeHidden();
  await expect(mobileBar).toBeHidden();

  // Verify document direction & language attributes are synced by i18n
  await expect(page.locator('html')).toHaveAttribute('dir', /^(ltr|rtl)$/);
  await expect(page.locator('html')).toHaveAttribute('lang', /^[a-z]{2}$/);

  // 2. Tablet (768x1024): compact icon rail visible, desktop drawer & mobile bar hidden
  await page.setViewportSize({ width: 768, height: 1024 });
  await expect(tabletRail).toBeVisible();
  await expect(desktopNav).toBeHidden();
  await expect(mobileBar).toBeHidden();

  // 3. Phone (390x844): mobile bottom bar visible, desktop drawer & tablet rail hidden
  await page.setViewportSize({ width: 390, height: 844 });
  await expect(mobileBar).toBeVisible();
  await expect(desktopNav).toBeHidden();
  await expect(tabletRail).toBeHidden();

  // Verify no horizontal overflow at mobile viewport width
  const overflowPx = await page.evaluate(
    () => document.documentElement.scrollWidth - window.innerWidth,
  );
  expect(overflowPx).toBeLessThanOrEqual(2);

  expect(fatalErrors).toEqual([]);
});
