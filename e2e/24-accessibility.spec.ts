import AxeBuilder from '@axe-core/playwright';
import { test, expect, e2ePath, gotoAndUnlock, signInWithNsec } from './fixtures';

async function waitForCssTransitions(page: import('@playwright/test').Page) {
  await page.evaluate(async () => {
    await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    const transitions = document
      .getAnimations()
      .filter((a) => typeof CSSTransition !== 'undefined' && a instanceof CSSTransition);
    await Promise.all(transitions.map((a) => a.finished.catch(() => {})));
  });
}

async function expectNoSeriousA11yViolations(page: import('@playwright/test').Page, label: string) {
  await waitForCssTransitions(page);
  const results = await new AxeBuilder({ page })
    .withTags(['wcag2a', 'wcag2aa'])
    .analyze();
  const blocking = results.violations.filter(
    (v) => v.impact === 'critical' || v.impact === 'serious',
  );
  expect(
    blocking,
    `Critical/serious axe violations on ${label}:\n${blocking
      .map(
        (v) =>
          `- [${v.impact}] ${v.id}: ${v.help} (${v.nodes.length} nodes: ${v.nodes
            .slice(0, 3)
            .map((n) => n.target.join(' '))
            .join(', ')})`,
      )
      .join('\n')}`,
  ).toEqual([]);
}

test('skip-to-main link, polite route announcer, and axe-core (including color-contrast, light/dark, RTL, and mobile) pass on core routes', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });
  const { accounts } = await relay.fixtures();

  await page.setViewportSize({ width: 1280, height: 900 });
  await page.goto(e2ePath('/welcome'));
  await expect(page.getByTestId('welcome-terms-checkbox')).toBeVisible({ timeout: 20_000 });
  await expectNoSeriousA11yViolations(page, '/welcome (default)');

  await signInWithNsec(page, accounts.alice.nsec);
  await expect(page.locator('main#main-content')).toBeVisible({ timeout: 20_000 });

  // Skip-to-main link focuses `#main-content` without triggering a Dioxus router error.
  const skipLink = page.locator('a[href="#main-content"]');
  await expect(skipLink).toHaveText('Skip to main content');
  await skipLink.focus();
  await skipLink.click();
  await expect(page.locator('#main-content')).toBeFocused({ timeout: 5_000 });

  // Verify explicit Light theme across core routes.
  await gotoAndUnlock(page, '/settings/appearance');
  const lightBtn = page.getByRole('button', { name: 'Light', exact: true });
  await expect(lightBtn).toBeVisible({ timeout: 15_000 });
  await lightBtn.click();
  await expect(page.locator('html')).not.toHaveClass(/\bdark\b/, { timeout: 10_000 });
  await expectNoSeriousA11yViolations(page, '/settings/appearance (light)');

  await gotoAndUnlock(page, '/');
  await expect(page.locator('main#main-content')).toBeVisible({ timeout: 20_000 });
  await expectNoSeriousA11yViolations(page, '/ (light)');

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
  await expectNoSeriousA11yViolations(page, '/explore (light)');

  for (const routePath of ['/settings', '/nips', '/marketplace']) {
    await gotoAndUnlock(page, routePath);
    await expect(page.locator('main#main-content')).toBeVisible({ timeout: 20_000 });
    await expectNoSeriousA11yViolations(page, `${routePath} (light)`);
  }

  // Switch to Dark theme and audit core routes in dark mode as well.
  await gotoAndUnlock(page, '/settings/appearance');
  const darkBtn = page.getByRole('button', { name: 'Dark', exact: true });
  await expect(darkBtn).toBeVisible({ timeout: 15_000 });
  await darkBtn.click();
  await expect(page.locator('html')).toHaveClass(/\bdark\b/, { timeout: 10_000 });
  await expectNoSeriousA11yViolations(page, '/settings/appearance (dark)');

  for (const routePath of ['/', '/explore', '/settings']) {
    await gotoAndUnlock(page, routePath);
    await expect(page.locator('main#main-content')).toBeVisible({ timeout: 20_000 });
    await expectNoSeriousA11yViolations(page, `${routePath} (dark)`);
  }

  // Arabic (ar) RTL layout verification: switching to العربية applies `<html dir="rtl" lang="ar">`
  // and passes axe-core checks in RTL mode.
  await gotoAndUnlock(page, '/settings/appearance');
  const arabicBtn = page.getByRole('button', { name: 'العربية', exact: true });
  await expect(arabicBtn).toBeVisible({ timeout: 15_000 });
  await arabicBtn.click();
  await expect(page.locator('html')).toHaveAttribute('dir', 'rtl', { timeout: 10_000 });
  await expect(page.locator('html')).toHaveAttribute('lang', 'ar', { timeout: 10_000 });
  await expectNoSeriousA11yViolations(page, '/settings/appearance (ar RTL, dark)');

  // Restore English + Light for mobile viewport check.
  await page.getByRole('button', { name: 'English', exact: true }).click();
  await expect(page.locator('html')).toHaveAttribute('dir', 'ltr', { timeout: 10_000 });
  await page.getByRole('button', { name: 'Light', exact: true }).click();
  await expect(page.locator('html')).not.toHaveClass(/\bdark\b/, { timeout: 10_000 });

  // Mobile viewport axe-core audit.
  await page.setViewportSize({ width: 390, height: 844 });
  await gotoAndUnlock(page, '/');
  await expect(page.locator('main#main-content')).toBeVisible({ timeout: 20_000 });
  await expectNoSeriousA11yViolations(page, '/ (mobile 390x844, light)');

  expect(fatalErrors).toEqual([]);
});
