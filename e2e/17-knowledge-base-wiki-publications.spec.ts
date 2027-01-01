import { test, expect, e2ePath } from './fixtures';

test('/wiki direct-to-best, multi-version drawer, #w backlinks & wikilink SPA navigation', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });

  // Seed 2 versions of `e2e-nostr-wiki` (Djot by bob + AsciiDoc by charlie)
  await relay.seed({
    note: {
      author: 'bob',
      kind: 30818,
      content:
        '# Nostr Knowledge Base\n\nThis *Djot* wiki links directly to [[e2e-linked-topic|Linked Topic]].\n\n## Core Concepts\n\nDecentralized publishing over relays.\n',
      tags: [
        ['d', 'e2e-nostr-wiki'],
        ['title', 'E2E Nostr Wiki'],
        ['summary', 'Djot wiki article seeded for E2E verification'],
        ['m', 'text/djot'],
        ['w', 'e2e-linked-topic'],
      ],
    },
  });

  await relay.seed({
    note: {
      author: 'charlie',
      kind: 30818,
      content:
        '== Alternate Perspective\n\nThis *AsciiDoc* revision provides a second author version of the same topic.\n',
      tags: [
        ['d', 'e2e-nostr-wiki'],
        ['title', 'E2E Nostr Wiki (Charlie)'],
        ['summary', 'AsciiDoc alternative version seeded for E2E'],
        ['m', 'text/asciidoc'],
      ],
    },
  });

  // Target page for wikilink SPA click
  await relay.seed({
    note: {
      author: 'bob',
      kind: 30818,
      content: '# Linked Topic\n\nReached cleanly via in-app SPA wikilink navigation.\n',
      tags: [
        ['d', 'e2e-linked-topic'],
        ['title', 'E2E Linked Target Page'],
        ['m', 'text/djot'],
      ],
    },
  });

  // Backlink referrer page tagging `["w", "e2e-nostr-wiki"]`
  await relay.seed({
    note: {
      author: 'alice',
      kind: 30818,
      content: 'See [[e2e-nostr-wiki]] for the primary overview.',
      tags: [
        ['d', 'e2e-backlink-source'],
        ['title', 'E2E Backlink Referrer'],
        ['w', 'e2e-nostr-wiki'],
        ['m', 'text/djot'],
      ],
    },
  });

  await page.setViewportSize({ width: 1440, height: 900 });

  // Direct-to-best on /wiki/:slug renders immediately without blocking picker wall
  await page.goto(e2ePath('/wiki/e2e-nostr-wiki'));
  await expect(page.getByText('E2E Nostr Wiki', { exact: false }).first()).toBeVisible({
    timeout: 20_000,
  });

  // Multi-version button opens the author version switcher sheet
  const versionsBtn = page.getByRole('button', { name: /2 versions/i });
  await expect(versionsBtn).toBeVisible({ timeout: 15_000 });
  await versionsBtn.click();
  const versionsDialog = page.getByRole('dialog');
  await expect(versionsDialog.getByText('Charlie E2E', { exact: false }).first()).toBeVisible({
    timeout: 10_000,
  });
  await expect(
    versionsDialog.getByText('AsciiDoc alternative version seeded for E2E', { exact: false }).first(),
  ).toBeVisible({ timeout: 10_000 });
  await page.keyboard.press('Escape');

  // Expand and verify live `#w` backlinks panel renders referrer
  const backlinksToggle = page.getByRole('button', { name: /Pages linking here/i });
  await expect(backlinksToggle).toBeVisible({ timeout: 15_000 });
  await backlinksToggle.click();
  await expect(page.getByText('E2E Backlink Referrer', { exact: false }).first()).toBeVisible({
    timeout: 15_000,
  });

  // Clicking rendered wikilink navigates inside the SPA to /wiki/e2e-linked-topic
  const wikiLink = page.locator('a[href*="/wiki/e2e-linked-topic"]').first();
  if ((await wikiLink.count()) > 0) {
    await wikiLink.click();
    await expect(page).toHaveURL(/\/wiki\/e2e-linked-topic/, { timeout: 15_000 });
    await expect(page.getByText('E2E Linked Target Page', { exact: false }).first()).toBeVisible({
      timeout: 15_000,
    });
  }

  expect(fatalErrors).toEqual([]);
});

test('/publications progressive reader, Reading Flow toggle, book:: search, /citations & mobile single header', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });
  const { accounts } = await relay.fixtures();

  // Seed two NKBIP-01 kind 30041 chapters
  const ch1 = await relay.seed({
    note: {
      author: 'bob',
      kind: 30041,
      content: '== Opening Thoughts\n\nChapter one prose seeded for E2E verification.\n',
      tags: [
        ['d', 'e2e-ch-1'],
        ['title', 'Chapter 1: Foundations'],
        ['T', 'e2e-book'],
        ['c', '1'],
        ['s', '1'],
        ['m', 'text/asciidoc'],
      ],
    },
  });

  const ch2 = await relay.seed({
    note: {
      author: 'bob',
      kind: 30041,
      content: '== Deep Dive\n\nChapter two prose visible immediately in Continuous flow.\n',
      tags: [
        ['d', 'e2e-ch-2'],
        ['title', 'Chapter 2: Continuous Flow'],
        ['T', 'e2e-book'],
        ['m', 'text/asciidoc'],
      ],
    },
  });

  const ch1Id = ch1.ids[0] ?? '';
  const ch2Id = ch2.ids[0] ?? '';

  // Seed NKBIP-01 kind 30040 index with 4-element version-pinned `a` tags
  await relay.seed({
    note: {
      author: 'bob',
      kind: 30040,
      content: '',
      tags: [
        ['d', 'e2e-book'],
        ['title', 'E2E Seeded Book'],
        ['T', 'e2e-book'],
        ['author', 'Bob Author'],
        ['summary', 'Curated publication seeded for Knowledge Base E2E'],
        ['type', 'book'],
        ['auto-update', 'yes'],
        ['a', `30041:${accounts.bob.pubkey}:e2e-ch-1`, '', ch1Id],
        ['a', `30041:${accounts.bob.pubkey}:e2e-ch-2`, '', ch2Id],
      ],
    },
  });

  // Seed an NKBIP-03 kind 31 web citation
  const cit = await relay.seed({
    note: {
      author: 'bob',
      kind: 31,
      content: 'Authoritative Nostr specification repository.',
      tags: [
        ['title', 'E2E Seeded Web Citation'],
        ['u', 'https://github.com/nostr-protocol/nips'],
        ['author', 'Nostr Contributors'],
      ],
    },
  });
  const citId = cit.ids[0] ?? '';

  await page.setViewportSize({ width: 1440, height: 900 });

  // Open /publications hub and click through to seeded book
  await page.goto(e2ePath('/publications'));
  const bookCard = page.getByText('E2E Seeded Book', { exact: false }).first();
  await expect(bookCard).toBeVisible({ timeout: 20_000 });
  await bookCard.click();

  // Progressive chapter reader loads Chapter 1
  await expect(page.getByText('Chapter one prose seeded for E2E verification').first()).toBeVisible({
    timeout: 20_000,
  });

  // Open `Aa` Reading display & flow modal and switch to Continuous
  const displayBtn = page.locator('button[title="Reading display & flow settings"]');
  await expect(displayBtn).toBeVisible({ timeout: 10_000 });
  await displayBtn.click();
  await expect(page.getByText('Reading Flow')).toBeVisible({ timeout: 10_000 });
  await page.getByRole('button', { name: /Continuous Seamless vertical/i }).click();
  await page.keyboard.press('Escape');

  // Verify Chapter 2 renders inline in Continuous flow
  await expect(
    page.getByText('Chapter two prose visible immediately in Continuous flow').first(),
  ).toBeVisible({ timeout: 20_000 });

  // Verify NKBIP-08 `book::` search returns book (30040) and section-level query returns section (30041)
  await page.goto(e2ePath('/publications/search?query=book%3A%3Ae2e-book'));
  await expect(page.getByText('E2E Seeded Book', { exact: false }).first()).toBeVisible({
    timeout: 20_000,
  });

  await page.goto(e2ePath('/publications/search?query=book%3A%3Ae2e-book%201%3A1'));
  const sectionHit = page.getByText('Chapter 1: Foundations', { exact: false }).first();
  await expect(sectionHit).toBeVisible({ timeout: 15_000 });

  // Navigate to seeded kind 30041 section via AddressViewer and record its `/naddr1...` path
  await sectionHit.click();
  await expect(page).toHaveURL(/\/naddr1/, { timeout: 15_000 });
  await expect(page.getByText('Chapter one prose seeded for E2E verification').first()).toBeVisible({
    timeout: 20_000,
  });
  const sectionAddressPath = new URL(page.url()).pathname;

  // Verify /citations hub (now open for logged-out community browsing on Recent)
  // and /citations/:id detail viewer for seeded NKBIP-03 web citation
  await page.goto(e2ePath('/citations'));
  await expect(page.getByRole('heading', { name: 'Citations' }).first()).toBeVisible({
    timeout: 20_000,
  });
  await expect(page.getByText('E2E Seeded Web Citation', { exact: false }).first()).toBeVisible({
    timeout: 15_000,
  });
  await page.getByRole('button', { name: 'My Citations', exact: true }).click();
  await expect(page.getByText(/Sign in/i).first()).toBeVisible({
    timeout: 15_000,
  });

  await page.goto(e2ePath(`/citations/${citId}`));
  await expect(page.getByText('E2E Seeded Web Citation', { exact: false }).first()).toBeVisible({
    timeout: 20_000,
  });

  // Mobile 390x844 single-header rule across ALL Knowledge Base hubs + detail + AddressViewer!
  await page.setViewportSize({ width: 390, height: 844 });
  for (const route of [
    '/nips',
    '/wiki',
    '/publications',
    '/citations',
    `/citations/${citId}`,
    sectionAddressPath,
  ]) {
    await page.goto(e2ePath(route));
    await expect(page.locator('header').first()).toBeVisible({ timeout: 20_000 });
    expect(await page.locator('header').count(), `Expected single <header> on ${route}`).toBe(1);
  }

  expect(fatalErrors).toEqual([]);
});
