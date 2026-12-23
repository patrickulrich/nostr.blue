import { test, expect, e2ePath, signInWithNsec } from './fixtures';

test('global + create launcher, More sub-menu, customizer, and All Apps / Fast Pass work across desktop and phone', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });
  const { accounts } = await relay.fixtures();

  // Desktop viewport: sign in and verify sticky sidebar + Create launcher & All Apps
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto(e2ePath('/welcome'));
  await signInWithNsec(page, accounts.alice.nsec);

  // 1. Open global `+ Create` double-arc launcher from Desktop sidebar
  const createBtn = page.getByRole('button', { name: 'Create new post' }).first();
  await expect(createBtn).toBeVisible({ timeout: 15_000 });
  await createBtn.click();

  const createMenu = page.getByRole('menu', { name: 'Create new post' });
  await expect(createMenu).toHaveAttribute('aria-hidden', 'false', { timeout: 5_000 });
  await expect(page.getByRole('menuitem', { name: 'Create Note' })).toBeVisible();

  // 2. Transition into `More` sub-menu and open Menu Editor
  await page.getByRole('menuitem', { name: /more post kinds/i }).click();
  await expect(page.getByText('More to Create')).toBeVisible({ timeout: 5_000 });
  await page.getByRole('button', { name: 'Edit', exact: true }).click();
  await expect(page.getByText(/Customize \+ Create Menu/i)).toBeVisible({ timeout: 5_000 });
  await page.keyboard.press('Escape');

  // 3. Open `All Apps` popover and toggle inline `Fast Pass` edit mode
  await page.getByRole('button', { name: 'All Apps' }).first().click();
  await expect(page.getByText('Fast Pass')).toBeVisible({ timeout: 5_000 });
  const fastPassEdit = page.getByRole('button', { name: 'Edit', exact: true }).first();
  await expect(fastPassEdit).toBeVisible();
  await fastPassEdit.click();
  await expect(page.getByRole('button', { name: 'Done', exact: true })).toBeVisible({ timeout: 5_000 });
  await page.getByRole('button', { name: 'Done', exact: true }).click();
  await page.keyboard.press('Escape');

  // 4. Switch to Phone viewport (390x844): verify middle `+` button and zero horizontal overflow
  await page.setViewportSize({ width: 390, height: 844 });
  const mobileBar = page.locator('nav[aria-label="Mobile bottom navigation"]');
  await expect(mobileBar).toBeVisible({ timeout: 10_000 });
  const mobileCreate = mobileBar.getByRole('button', { name: 'Create new post' });
  await expect(mobileCreate).toBeVisible();
  await mobileCreate.click();
  await expect(createMenu).toHaveAttribute('aria-hidden', 'false', { timeout: 5_000 });
  await page.keyboard.press('Escape');

  const overflowPx = await page.evaluate(
    () => document.documentElement.scrollWidth - window.innerWidth,
  );
  expect(overflowPx).toBeLessThanOrEqual(2);
  expect(fatalErrors).toEqual([]);
});
