import AxeBuilder from '@axe-core/playwright';
import { test, expect, e2ePath, gotoAndUnlock, signInWithNsec } from './fixtures';

async function expectNoSeriousA11yViolations(page: import('@playwright/test').Page, label: string) {
  const results = await new AxeBuilder({ page })
    .withTags(['wcag2a', 'wcag2aa'])
    .disableRules(['color-contrast'])
    .analyze();
  const blocking = results.violations.filter(
    (v) => v.impact === 'critical' || v.impact === 'serious',
  );
  expect(
    blocking,
    `Critical/serious axe violations on ${label}:\n${blocking
      .map((v) => `- [${v.impact}] ${v.id}: ${v.help} (${v.nodes.length} nodes)`)
      .join('\n')}`,
  ).toEqual([]);
}

test('skip-to-main link, polite route announcer, and axe-core checks pass on core routes', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });
  const { accounts } = await relay.fixtures();

  await page.setViewportSize({ width: 1280, height: 900 });
  await page.goto(e2ePath('/welcome'));
  await expect(page.getByTestId('welcome-terms-checkbox')).toBeVisible({ timeout: 20_000 });
  await expectNoSeriousA11yViolations(page, '/welcome');

  await signInWithNsec(page, accounts.alice.nsec);
  await expect(page.locator('main#main-content')).toBeVisible({ timeout: 20_000 });

  // Skip-to-main link focuses `#main-content` without triggering a Dioxus router error.
  const skipLink = page.locator('a[href="#main-content"]');
  await expect(skipLink).toHaveText('Skip to main content');
  await skipLink.focus();
  await skipLink.click();
  await expect(page.locator('#main-content')).toBeFocused({ timeout: 5_000 });

  await expectNoSeriousA11yViolations(page, '/');

  // Navigating between routes updates the persistent polite `aria-live` announcer.
  const liveRegion = page.locator('div[role="status"][aria-live="polite"][aria-atomic="true"]');
  await expect(liveRegion).toBeAttached();
  const exploreLink = page.locator('aside[aria-label="Primary navigation"] a[href="/explore"]').first();
  if (await exploreLink.isVisible().catch(() => false)) {
    await exploreLink.click();
    await expect(page).toHaveURL(/\/explore/, { timeout: 15_000 });
    await expect(liveRegion).toContainText(/Explore/i, { timeout: 10_000 });
  } else {
    await gotoAndUnlock(page, '/explore');
  }
  await expectNoSeriousA11yViolations(page, '/explore');

  for (const routePath of ['/settings', '/nips', '/marketplace']) {
    await gotoAndUnlock(page, routePath);
    await expect(page.locator('main#main-content')).toBeVisible({ timeout: 20_000 });
    await expectNoSeriousA11yViolations(page, routePath);
  }

  // Arabic (ar) RTL layout verification: switching to العربية applies `<html dir="rtl" lang="ar">`
  // and loads the lazy Arabic JSON catalog without fatal errors.
  await gotoAndUnlock(page, '/settings/appearance');
  const arabicBtn = page.getByRole('button', { name: 'العربية', exact: true });
  await expect(arabicBtn).toBeVisible({ timeout: 15_000 });
  await arabicBtn.click();
  await expect(page.locator('html')).toHaveAttribute('dir', 'rtl', { timeout: 10_000 });
  await expect(page.locator('html')).toHaveAttribute('lang', 'ar', { timeout: 10_000 });
  // Restore English so any subsequent checks remain in LTR.
  await page.getByRole('button', { name: 'English', exact: true }).click();
  await expect(page.locator('html')).toHaveAttribute('dir', 'ltr', { timeout: 10_000 });

  expect(fatalErrors).toEqual([]);
});
