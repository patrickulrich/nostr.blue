import { test, expect, e2ePath, signInWithNsec, switchFeedDropdownToGlobal } from './fixtures';

test('profile viewer and articles route render seeded local relay events cleanly', async ({
  page,
  relay,
  fatalErrors,
}) => {
  const { accounts } = await relay.fixtures();
  await relay.seed({ scenario: 'base' });
  await relay.seed({
    note: {
      author: 'bob',
      content: JSON.stringify({
        name: 'Bob E2E',
        about: 'Bob test account',
        nip05: '_@bob.example',
      }),
      kind: 0,
    },
  });
  await page.route('https://bob.example/.well-known/nostr.json**', (route) =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ names: { _: accounts.bob.pubkey } }),
    }),
  );

  // Deep-link directly into Bob's profile viewer
  await page.goto(e2ePath(`/profile/${accounts.bob.npub}`));
  await expect(page.getByText('Bob E2E', { exact: false }).first()).toBeVisible({
    timeout: 20_000,
  });

  // Visible NIP-05 address (`_@bob.example` formatted as `bob.example`) beside checkmark
  await expect(page.getByText('bob.example', { exact: false }).first()).toBeVisible({
    timeout: 15_000,
  });

  // Profile Relays tab renders cleanly
  const relaysTab = page.getByRole('button', { name: 'Relays', exact: true });
  await expect(relaysTab).toBeVisible({ timeout: 10_000 });
  await relaysTab.click();
  await expect(
    page.getByText(/Outbox & Inbox Relays|No published relays/i).first(),
  ).toBeVisible({ timeout: 15_000 });

  // Navigate to articles feed and verify seeded NIP-23 long-form article
  await page.goto(e2ePath('/articles'));
  await switchFeedDropdownToGlobal(page);
  const articleHeading = page.getByText('E2E Test Article', { exact: false }).first();
  await expect(articleHeading).toBeVisible({ timeout: 20_000 });

  // Verify broadsheet Newspaper Sections strip links cleanly
  await expect(page.getByRole('link', { name: /Food & Recipes/i }).first()).toBeVisible();

  // Open the article reader and verify editorial display controls render cleanly
  await articleHeading.click();
  await expect(page.getByRole('heading', { name: /E2E Test Article/i }).first()).toBeVisible({
    timeout: 20_000,
  });
  const displayButton = page.getByRole('button', { name: /Reading display settings/i });
  await expect(displayButton).toBeVisible({ timeout: 10_000 });
  await displayButton.click();
  await expect(page.getByText('Editorial Serif', { exact: true })).toBeVisible({ timeout: 5_000 });

  expect(fatalErrors).toEqual([]);
});

test('Web of Trust controls work across /photos Discover, /articles Global, and ArticleViewer', async ({
  page,
  relay,
  fatalErrors,
}) => {
  const { accounts } = await relay.fixtures();
  await relay.seed({ scenario: 'base' });
  await relay.seed({
    note: {
      author: 'bob',
      content: JSON.stringify({
        name: 'Bob E2E',
        about: 'Bob test account',
        nip05: '_@bob.example',
      }),
      kind: 0,
    },
  });
  await page.route('https://bob.example/.well-known/nostr.json**', (route) =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ names: { _: accounts.bob.pubkey } }),
    }),
  );

  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto(e2ePath('/welcome'));
  await signInWithNsec(page, accounts.alice.nsec);

  // 1. /photos: open Discover and verify 1-tap WoT toggle + removable WoT chip
  await page.getByRole('link', { name: 'Photos', exact: true }).first().click();
  const circleTrigger = page.locator('header button[aria-haspopup="menu"]').first();
  await expect(circleTrigger).toBeVisible({ timeout: 15_000 });
  await circleTrigger.click();
  await page.getByRole('menuitemradio', { name: /Discover/i }).click();

  const photosWotBtn = page.getByRole('button', { name: /^WoT/ }).first();
  await expect(photosWotBtn).toBeVisible({ timeout: 10_000 });
  await photosWotBtn.click();
  await expect(photosWotBtn).toHaveAttribute('aria-pressed', 'true');
  await expect(page.getByText('Web of Trust only')).toBeVisible({ timeout: 5_000 });
  await photosWotBtn.click();
  await expect(photosWotBtn).toHaveAttribute('aria-pressed', 'false');

  // 2. /articles: switch to Global, toggle WoT only, and confirm followed Bob's essay stays visible
  await page.getByRole('link', { name: 'Articles', exact: true }).first().click();
  const globalLens = page.getByRole('button', { name: 'Global', exact: true });
  await expect(globalLens).toBeVisible({ timeout: 15_000 });
  await globalLens.click();

  const articlesWotBtn = page.getByRole('button', { name: /^WoT/ }).first();
  await expect(articlesWotBtn).toBeVisible({ timeout: 10_000 });
  await articlesWotBtn.click();
  await expect(articlesWotBtn).toHaveAttribute('aria-pressed', 'true');
  const articleHeading = page.getByText('E2E Test Article', { exact: false }).first();
  await expect(articleHeading).toBeVisible({ timeout: 20_000 });

  // 3. ArticleViewer: verify visible NIP-05 + clickable ProfileTrustBadge opening ProfileTrustSheet
  await articleHeading.click();
  await expect(page.getByRole('heading', { name: /E2E Test Article/i }).first()).toBeVisible({
    timeout: 20_000,
  });
  await expect(page.getByText('bob.example', { exact: false }).first()).toBeVisible({
    timeout: 15_000,
  });
  const trustBadge = page.getByRole('button', { name: /Direct follow/i }).first();
  await expect(trustBadge).toBeVisible({ timeout: 15_000 });
  await trustBadge.click();
  await expect(page.getByText(/Web of Trust · Bob E2E/i)).toBeVisible({ timeout: 5_000 });
  await expect(page.getByText('Direct follow (1st hop)')).toBeVisible({ timeout: 5_000 });
  await page.keyboard.press('Escape');

  expect(fatalErrors).toEqual([]);
});
