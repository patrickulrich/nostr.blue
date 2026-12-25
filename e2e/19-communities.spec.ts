import { test, expect, e2ePath, gotoAndUnlock, signInWithNsec } from './fixtures';

test('/communities hub, 2-column Reddit-style CommunityViewer, pinned posts, thread detail & Mod Center', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });
  const { accounts } = await relay.fixtures();
  const commCoord = `34550:${accounts.alice.pubkey}:e2e-rust-builders`;

  // Seed kind 34550 Community owned by Alice with Bob as moderator
  await relay.seed({
    note: {
      author: 'alice',
      kind: 34550,
      content: '',
      tags: [
        ['d', 'e2e-rust-builders'],
        ['name', 'E2E Rust Builders'],
        ['description', 'Decentralized Rust engineering community seeded for E2E'],
        ['rules', '1. Be constructive\n2. Share reproducible examples'],
        ['t', 'rust'],
        ['t', 'nostr'],
        ['p', accounts.bob.pubkey, '', 'moderator'],
      ],
    },
  });

  // Seed approved top-level post by Alice (auto-approved as owner)
  const pinnedPostRes = await relay.seed({
    note: {
      author: 'alice',
      kind: 1111,
      content: 'Welcome to E2E Rust Builders! Read the guidelines in the right sidebar.',
      tags: [
        ['A', commCoord],
        ['K', '34550'],
        ['P', accounts.alice.pubkey],
        ['a', commCoord],
        ['k', '34550'],
        ['p', accounts.alice.pubkey],
        ['title', 'Welcome & Community Guidelines'],
      ],
    },
  });
  const pinnedPostId = pinnedPostRes.ids[0];

  // Pin Alice's welcome post (kind 34554)
  await relay.seed({
    note: {
      author: 'alice',
      kind: 34554,
      content: '',
      tags: [
        ['d', 'e2e-rust-builders'],
        ['a', commCoord],
        ['e', pinnedPostId],
      ],
    },
  });

  // Seed a reply to Alice's pinned post from Bob
  await relay.seed({
    note: {
      author: 'bob',
      kind: 1111,
      content: 'Excited to collaborate with everyone here!',
      tags: [
        ['A', commCoord],
        ['K', '34550'],
        ['P', accounts.alice.pubkey],
        ['e', pinnedPostId],
        ['k', '1111'],
        ['p', accounts.alice.pubkey],
      ],
    },
  });

  // Seed a pending post by Charlie (visitor — awaits moderation)
  await relay.seed({
    note: {
      author: 'charlie',
      kind: 1111,
      content: 'Pending community post awaiting moderator approval.',
      tags: [
        ['A', commCoord],
        ['K', '34550'],
        ['P', accounts.alice.pubkey],
        ['a', commCoord],
        ['k', '34550'],
        ['p', accounts.alice.pubkey],
      ],
    },
  });

  // Seed a join request (kind 4552) from Charlie
  await relay.seed({
    note: {
      author: 'charlie',
      kind: 4552,
      content: 'Would love to join and contribute Rust crates!',
      tags: [
        ['a', commCoord],
        ['p', accounts.alice.pubkey],
      ],
    },
  });

  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto(e2ePath('/welcome'));
  await signInWithNsec(page, accounts.alice.nsec);

  // Navigate to /communities directory hub
  await gotoAndUnlock(page, '/communities');
  await expect(page.getByRole('heading', { name: 'Communities' })).toBeVisible({
    timeout: 20_000,
  });

  // Seeded community card appears with category pill
  const commCardLink = page.getByRole('link', { name: 'E2E Rust Builders' }).first();
  await expect(commCardLink).toBeVisible({ timeout: 20_000 });

  // Open CommunityViewer (2-column Reddit-style layout via canonical NIP-19 route)
  await commCardLink.click();
  await expect(page).toHaveURL(/\/(community\/)?naddr1/, { timeout: 15_000 });

  // Right sticky sidebar displays About Community, Rules, and Owner & Moderators
  await expect(page.getByText('About Community', { exact: false }).first()).toBeVisible({
    timeout: 15_000,
  });
  await expect(page.getByText('Community Rules', { exact: false }).first()).toBeVisible({
    timeout: 10_000,
  });
  await expect(page.getByText('Be constructive', { exact: false }).first()).toBeVisible({
    timeout: 10_000,
  });

  // Pinned post strip displays Alice's welcome post
  await expect(page.getByText('Pinned Posts', { exact: false }).first()).toBeVisible({
    timeout: 15_000,
  });
  const welcomeTitle = page
    .getByText('Welcome & Community Guidelines', { exact: false })
    .first();
  await expect(welcomeTitle).toBeVisible({ timeout: 15_000 });

  // Open Mod Center and verify Pending Posts + Join Requests tabs
  const modCenterBtn = page.getByRole('button', { name: /Mod Center/i }).first();
  await expect(modCenterBtn).toBeVisible({ timeout: 15_000 });
  await modCenterBtn.click();
  await expect(page.getByRole('heading', { name: 'Moderation Center' })).toBeVisible({
    timeout: 10_000,
  });
  await expect(
    page.getByText('Pending community post awaiting moderator approval.', { exact: false }).first(),
  ).toBeVisible({ timeout: 15_000 });

  await page.getByRole('button', { name: /Join Requests/i }).click();
  await expect(
    page.getByText('Would love to join and contribute Rust crates!', { exact: false }).first(),
  ).toBeVisible({ timeout: 10_000 });

  // Return to feed and open dedicated Thread Detail route
  await page.getByRole('button', { name: /Back to Feed/i }).click();
  await expect(welcomeTitle).toBeVisible({ timeout: 10_000 });
  await welcomeTitle.click();
  await expect(page).toHaveURL(/\/community\/naddr1.*\/post\//, { timeout: 15_000 });
  await expect(
    page.getByText('Excited to collaborate with everyone here!', { exact: false }).first(),
  ).toBeVisible({ timeout: 15_000 });

  expect(fatalErrors).toEqual([]);
});
