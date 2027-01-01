import { test, expect, e2ePath, gotoAndUnlock, signInWithNsec } from './fixtures';

test('verts player renders seeded shorts, unseen-first toggle, playback settings, two-way like/repost, and 3-tab panel', async ({
  page,
  relay,
  fatalErrors,
}) => {
  const { accounts } = await relay.fixtures();
  await relay.seed({ scenario: 'base' });
  const now = Math.floor(Date.now() / 1000);

  // Seed two vertical shorts from Bob (followed by Alice) and one from Charlie reposted by Bob.
  await relay.seed({
    note: {
      author: 'bob',
      kind: 34236,
      created_at: now - 15,
      content: 'First E2E vertical short description',
      tags: [
        ['d', 'e2e-short-1'],
        ['title', 'First E2E Vert Short'],
        [
          'imeta',
          'url https://media.e2e.test/e2e-short-1.mp4',
          'm video/mp4',
          'dim 720x1280',
          'duration 6',
        ],
        ['t', 'verts'],
        ['loops', '42'],
        ['verification', 'verified_mobile'],
      ],
    },
  });
  await relay.seed({
    note: {
      author: 'bob',
      kind: 34236,
      created_at: now - 35,
      content: 'Second E2E vertical short description',
      tags: [
        ['d', 'e2e-short-2'],
        ['title', 'Second E2E Vert Short'],
        [
          'imeta',
          'url https://media.e2e.test/e2e-short-2.mp4',
          'm video/mp4',
          'dim 720x1280',
          'duration 8',
        ],
        ['t', 'nostr'],
      ],
    },
  });
  const charlieShort = await relay.seed({
    note: {
      author: 'charlie',
      kind: 34236,
      created_at: now - 120,
      content: 'Charlie short reposted by Bob',
      tags: [
        ['d', 'charlie-e2e-short'],
        ['title', 'Charlie Reposted Short'],
        [
          'imeta',
          'url https://media.e2e.test/e2e-short-3.mp4',
          'm video/mp4',
          'dim 720x1280',
          'duration 5',
        ],
      ],
    },
  });
  await relay.seed({
    note: {
      author: 'bob',
      kind: 16,
      created_at: now - 25,
      content: '',
      tags: [
        ['k', '34236'],
        ['e', charlieShort.ids[0]],
        ['a', `34236:${accounts.charlie.pubkey}:charlie-e2e-short`],
        ['p', accounts.charlie.pubkey],
      ],
    },
  });

  // Return clean 200 responses for local test media URLs (zero external network traffic).
  await page.route('https://media.e2e.test/e2e-short-*.mp4', (route) =>
    route.fulfill({
      status: 200,
      contentType: 'video/mp4',
      headers: { 'Accept-Ranges': 'bytes', 'Access-Control-Allow-Origin': '*' },
      body: Buffer.alloc(64),
    }),
  );

  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto(e2ePath('/welcome'));
  await signInWithNsec(page, accounts.alice.nsec);
  await gotoAndUnlock(page, '/videos/verts');

  // Verify stage controller script loaded lazily and active short rendered.
  await expect(page.getByText('First E2E Vert Short', { exact: false }).first()).toBeVisible({
    timeout: 25_000,
  });
  await expect
    .poll(
      () =>
        page.evaluate(
          () => (window as unknown as { vertsStage?: { __version?: number } }).vertsStage?.__version ?? 0,
        ),
      { timeout: 15_000 },
    )
    .toBe(1);

  // Verify Unseen-First desktop quick pill defaults ON (`aria-pressed="true"`) and toggles cleanly.
  const unseenPill = page.getByRole('button', { name: /^(Unseen|Newest)$/ }).first();
  await expect(unseenPill).toBeVisible({ timeout: 10_000 });
  await expect(unseenPill).toHaveText('Unseen');
  await expect(unseenPill).toHaveAttribute('aria-pressed', 'true');
  await unseenPill.click();
  await expect(unseenPill).toHaveText('Newest');
  await expect(unseenPill).toHaveAttribute('aria-pressed', 'false');
  await unseenPill.click();
  await expect(unseenPill).toHaveText('Unseen');

  // Verify Playback Settings pill exposes Lookahead Prefetch, Playback Speed, and Watched History reset.
  const settingsBtn = page.getByRole('button', { name: 'Playback settings', exact: true });
  await settingsBtn.click();
  await expect(page.getByText('Lookahead prefetch', { exact: true })).toBeVisible({ timeout: 5_000 });
  await expect(page.getByText('Playback speed', { exact: true })).toBeVisible();
  await expect(page.getByText('Reset watched history', { exact: true })).toBeVisible();
  await page.keyboard.press('Escape');

  // Verify two-way Like / Unlike toggle button.
  const likeBtn = page.getByRole('button', { name: /^(Like|Unlike)$/ }).first();
  await expect(likeBtn).toBeVisible({ timeout: 10_000 });
  await expect(likeBtn).toHaveAttribute('aria-pressed', 'false');
  await likeBtn.click();
  await expect(likeBtn).toHaveAttribute('aria-pressed', 'true', { timeout: 5_000 });
  await likeBtn.click();
  await expect(likeBtn).toHaveAttribute('aria-pressed', 'false', { timeout: 5_000 });

  // Verify Desktop 3-tab side panel (Comments -> Details -> Creator) with Provenance card.
  const detailsBtn = page.getByRole('button', { name: 'Details & more actions', exact: true }).first();
  await detailsBtn.click();
  await expect(page.getByText('Trust & Provenance', { exact: true })).toBeVisible({ timeout: 10_000 });
  await expect(page.getByText('Declared: verified_mobile', { exact: false })).toBeVisible();

  const creatorTab = page.getByRole('button', { name: 'Creator', exact: true });
  await creatorTab.click();
  await expect(page.getByText('More Shorts', { exact: true })).toBeVisible({ timeout: 10_000 });

  // Verify Next short advances cleanly into Bob's kind 16 repost of Charlie with attribution pill.
  const nextBtn = page.getByRole('button', { name: 'Next short', exact: true });
  await expect(nextBtn).toBeVisible({ timeout: 5_000 });
  await nextBtn.click();
  await expect(page.getByText('Charlie Reposted Short', { exact: false }).first()).toBeVisible({
    timeout: 10_000,
  });
  await expect(page.getByText('Reposted by Bob E2E', { exact: false }).first()).toBeVisible({
    timeout: 10_000,
  });

  expect(fatalErrors).toEqual([]);
});
