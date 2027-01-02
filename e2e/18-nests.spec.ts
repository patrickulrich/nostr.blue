import { test, expect, e2ePath, gotoAndUnlock, signInWithNsec } from './fixtures';

test('/nests lobby, tabs, topic pills, scheduled/ended rooms & EGG-11 recording playback', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });
  const { accounts } = await relay.fixtures();
  const nowSecs = Math.floor(Date.now() / 1000);

  // Seed Live Audio Nest (kind 30312)
  await relay.seed({
    note: {
      author: 'bob',
      kind: 30312,
      content: '',
      tags: [
        ['d', 'e2e-live-nest'],
        ['title', 'E2E Live Rust Audio Room'],
        ['summary', 'Live decentralized audio discussion over MoQ'],
        ['status', 'live'],
        ['service', 'https://moq-auth.example.test'],
        ['streaming', 'https://moq.example.test:4443'],
        ['t', 'rust'],
        ['t', 'nostr'],
        ['p', accounts.bob.pubkey, '', 'host'],
      ],
    },
  });

  // Seed active presence (kind 10312) for live nest
  await relay.seed({
    note: {
      author: 'alice',
      kind: 10312,
      content: '',
      tags: [
        ['a', `30312:${accounts.bob.pubkey}:e2e-live-nest`],
        ['alt', 'Room presence'],
      ],
    },
  });

  // Seed Scheduled Nest (kind 30312, status=planned)
  await relay.seed({
    note: {
      author: 'alice',
      kind: 30312,
      content: '',
      tags: [
        ['d', 'e2e-scheduled-nest'],
        ['title', 'E2E Upcoming Townhall'],
        ['summary', 'Scheduled community audio session'],
        ['status', 'planned'],
        ['starts', String(nowSecs + 3600)],
        ['service', 'https://moq-auth.example.test'],
        ['streaming', 'https://moq.example.test:4443'],
        ['t', 'community'],
        ['p', accounts.alice.pubkey, '', 'host'],
      ],
    },
  });

  // Seed Ended Nest with EGG-11 Recording
  await relay.seed({
    note: {
      author: 'charlie',
      kind: 30312,
      content: '',
      tags: [
        ['d', 'e2e-recorded-nest'],
        ['title', 'E2E Recorded Panel'],
        ['summary', 'Archived audio recording for replay'],
        ['status', 'ended'],
        ['service', 'https://moq-auth.example.test'],
        ['streaming', 'https://moq.example.test:4443'],
        ['recording', 'http://127.0.0.1:17778/sample-recording.mp3'],
        ['t', 'bitcoin'],
        ['p', accounts.charlie.pubkey, '', 'host'],
      ],
    },
  });

  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto(e2ePath('/nests'));

  // Editorial header renders and live room appears
  await expect(page.getByRole('heading', { name: 'Nests' })).toBeVisible({ timeout: 20_000 });
  await expect(page.getByText('E2E Live Rust Audio Room', { exact: false }).first()).toBeVisible({
    timeout: 20_000,
  });

  // Filter by topic pill (#rust)
  const rustTag = page.getByRole('button', { name: '#rust' }).first();
  await expect(rustTag).toBeVisible({ timeout: 10_000 });
  await rustTag.click();
  await expect(page.getByText('E2E Live Rust Audio Room', { exact: false }).first()).toBeVisible();
  await rustTag.click();

  // Switch to Scheduled tab and verify scheduled room
  await page.getByRole('button', { name: /^Scheduled/i }).click();
  await expect(page.getByText('E2E Upcoming Townhall', { exact: false }).first()).toBeVisible({
    timeout: 10_000,
  });

  // Switch to Ended tab and open the EGG-11 recorded room
  await page.getByRole('button', { name: /^Ended/i }).click();
  const recordedCard = page.getByText('E2E Recorded Panel', { exact: false }).first();
  await expect(recordedCard).toBeVisible({ timeout: 10_000 });
  await recordedCard.click();

  // Verify EGG-11 audio recording player renders in NestViewer
  await expect(page.locator('audio[controls]')).toBeVisible({ timeout: 15_000 });
  await expect(page.getByRole('button', { name: /Open in Player/i })).toBeVisible({
    timeout: 10_000,
  });

  expect(fatalErrors).toEqual([]);
});

test('/nests/servers manager & livestream viewer minimalist scrollbars', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });
  const { accounts } = await relay.fixtures();

  // Seed a live NIP-53 video stream (kind 30311) to verify minimalist scrollbars on LivestreamViewer
  await relay.seed({
    note: {
      author: 'bob',
      kind: 30311,
      content: '',
      tags: [
        ['d', 'e2e-live-stream'],
        ['title', 'E2E Scrollbar Verification Stream'],
        ['summary', 'Checking scrollbar-minimal styling'],
        ['status', 'live'],
        ['streaming', 'https://stream.example.test/live.m3u8'],
        ['p', accounts.bob.pubkey, '', 'Host'],
      ],
    },
  });

  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto(e2ePath('/welcome'));
  await signInWithNsec(page, accounts.alice.nsec);

  // Visit /nests/servers and confirm audio server manager renders
  await gotoAndUnlock(page, '/nests/servers');
  await expect(page.getByRole('heading', { name: /Audio Servers/i })).toBeVisible({
    timeout: 15_000,
  });

  // Visit /videos/live, open the seeded livestream, and confirm scrollbar-minimal is applied
  await gotoAndUnlock(page, '/videos/live');
  const streamLink = page.getByText('E2E Scrollbar Verification Stream', { exact: false }).first();
  await expect(streamLink).toBeVisible({ timeout: 20_000 });
  await streamLink.click();

  // Verify the main stream column uses scrollbar-minimal (never raw grey OS scrollbar)
  await expect(page.locator('.scrollbar-minimal').first()).toBeVisible({ timeout: 15_000 });

  expect(fatalErrors).toEqual([]);
});
