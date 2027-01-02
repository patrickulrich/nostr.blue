import { test, expect, e2ePath, gotoAndUnlock, signInWithNsec } from './fixtures';

test('Blossom vault, NIP-5A/5D Sites hub, and Gamestr Games hub render seeded Nostr data cleanly', async ({
  page,
  relay,
  fatalErrors,
}) => {
  const { accounts } = await relay.fixtures();
  await relay.seed({ scenario: 'base' });

  // Seed a NIP-5D interactive game napplet manifest (kind 35129)
  const indexHash = 'ab'.repeat(32);
  await relay.seed({
    note: {
      author: 'bob',
      kind: 35129,
      content: '',
      tags: [
        ['d', 'astro-dash'],
        ['title', 'Astro Dash'],
        ['description', 'Fast-paced Nostr space arcade napplet'],
        ['path', '/index.html', indexHash],
        ['server', 'https://blossom.primal.net'],
        ['t', 'game'],
        ['t', 'arcade'],
        ['cap', 'getPublicKey'],
      ],
    },
  });

  // Seed a Gamestr-compatible NIP-89 game listing (kind 31990) and score (kind 30762)
  await relay.seed({
    note: {
      author: 'bob',
      kind: 31990,
      content: JSON.stringify({
        name: 'Astro Dash',
        about: 'Retro arcade blaster with verifiable Nostr high scores',
        website: 'https://astrodash.example/play',
      }),
      tags: [
        ['d', 'astro-dash'],
        ['name', 'Astro Dash'],
        ['web', 'https://astrodash.example/play'],
        ['a', `35129:${accounts.bob.pubkey}:astro-dash`],
        ['t', 'game'],
        ['t', 'arcade'],
        ['k', '30762'],
      ],
    },
  });

  await relay.seed({
    note: {
      author: 'bob',
      kind: 30762,
      content: '',
      tags: [
        ['d', 'astro-dash:classic'],
        ['a', `31990:${accounts.bob.pubkey}:astro-dash`],
        ['score', '88400'],
        ['p', accounts.alice.pubkey],
      ],
    },
  });

  // Sign in as Alice
  await page.goto(e2ePath('/welcome'));
  await signInWithNsec(page, accounts.alice.nsec);

  // 1. /blossom renders Blossom Media Storage header cleanly
  await gotoAndUnlock(page, '/blossom');
  await expect(page.getByRole('heading', { name: /blossom/i }).first()).toBeVisible({
    timeout: 20_000,
  });

  // 2. /sites renders NIP-5A/5D Sites hub and shows Astro Dash as an inert card (no inline iframe)
  await gotoAndUnlock(page, '/sites');
  await expect(page.getByRole('heading', { name: /sites & napplets/i }).first()).toBeVisible({
    timeout: 20_000,
  });
  await expect(page.getByText('Astro Dash').first()).toBeVisible({ timeout: 20_000 });
  await expect(page.locator('iframe')).toHaveCount(0);

  // 3. /games renders Gamestr-aligned directory, Astro Dash card, Play in App CTA, and Leaderboard
  await gotoAndUnlock(page, '/games');
  await expect(page.getByRole('heading', { name: /^games$/i }).first()).toBeVisible({
    timeout: 20_000,
  });
  await expect(page.getByText('Astro Dash').first()).toBeVisible({ timeout: 20_000 });
  await expect(page.getByRole('link', { name: /play in app/i }).first()).toBeVisible({
    timeout: 10_000,
  });

  // Switch to Leaderboards tab and verify verified score appears
  await page.getByRole('button', { name: /leaderboards/i }).first().click();
  await expect(page.getByText('88,400').first()).toBeVisible({ timeout: 15_000 });

  // 4. /games/chess renders modernized Nostr Chess lobby
  await gotoAndUnlock(page, '/games/chess');
  await expect(page.getByRole('heading', { name: /nostr chess/i }).first()).toBeVisible({
    timeout: 20_000,
  });

  expect(fatalErrors).toEqual([]);
});
