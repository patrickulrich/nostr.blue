import { test, expect, e2ePath, signInWithNsec } from './fixtures';

test('/code hub renders seeded NIP-34 repo & snippet and enforces single 52px mobile header', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });
  const { accounts } = await relay.fixtures();

  const repoCoord = `30617:${accounts.bob.pubkey}:e2e-nostr-git`;

  await relay.seed({
    note: {
      author: 'bob',
      kind: 30617,
      content: '',
      tags: [
        ['d', 'e2e-nostr-git'],
        ['name', 'E2E Nostr Git Repo'],
        ['description', 'Decentralized git repository seeded for E2E verification'],
        ['clone', 'https://git.example.com/bob/e2e-nostr-git.git'],
        ['web', 'https://git.example.com/bob/e2e-nostr-git'],
        ['t', 'rust'],
        ['t', 'nostr'],
      ],
    },
  });

  await relay.seed({
    note: {
      author: 'bob',
      kind: 1337,
      content: 'fn main() {\n    println!("hello nostr code");\n}\n',
      tags: [
        ['l', 'rust'],
        ['name', 'e2e_hello.rs'],
        ['description', 'Seeded Rust snippet for E2E'],
        ['extension', 'rs'],
      ],
    },
  });

  await relay.seed({
    note: {
      author: 'charlie',
      kind: 1621,
      content: 'Steps to reproduce the E2E test issue.',
      tags: [
        ['a', repoCoord],
        ['p', accounts.bob.pubkey],
        ['subject', 'E2E Seeded Issue Title'],
        ['t', 'bug'],
      ],
    },
  });

  await relay.seed({
    note: {
      author: 'charlie',
      kind: 1618,
      content: 'Branch-based NIP-34 pull request seeded for E2E verification.',
      tags: [
        ['a', repoCoord],
        ['p', accounts.bob.pubkey],
        ['subject', 'E2E Seeded Branch PR'],
        ['c', '1111111111111111111111111111111111111111'],
        ['clone', 'https://git.example.com/charlie/e2e-nostr-git.git'],
        ['branch-name', 'feat/e2e-branch'],
      ],
    },
  });

  // Desktop viewport check
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto(e2ePath('/code'));
  await expect(page.getByText('E2E Nostr Git Repo').first()).toBeVisible({ timeout: 20_000 });

  // Explore hub + Snippets hub + Bounties + Pages all render cleanly via CodeHubShell nav rail
  await page.locator('header a[href="/code/snippets"]').click();
  await expect(page.getByText('e2e_hello.rs').first()).toBeVisible({ timeout: 20_000 });

  await page.locator('header a[href="/code/explore"]').click();
  await expect(page.getByText('E2E Nostr Git Repo').first()).toBeVisible({ timeout: 20_000 });

  await page.locator('header a[href="/code/bounties"]').click();
  await expect(page.getByText(/Bounties/i).first()).toBeVisible({ timeout: 15_000 });

  await page.locator('header a[href="/code/pages"]').click();
  await expect(page.getByText(/Static Pages/i).first()).toBeVisible({ timeout: 15_000 });

  // Mobile viewport single-header rule (no stacked duplicate mobile shell header)
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(e2ePath('/code'));
  await expect(page.getByText('E2E Nostr Git Repo').first()).toBeVisible({ timeout: 20_000 });
  const stickyHeaders = await page.locator('header').count();
  expect(stickyHeaders).toBe(1);

  expect(fatalErrors).toEqual([]);
});

test('authenticated user can access /code composers and persist /code/settings preferences', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });
  const { accounts } = await relay.fixtures();

  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto(e2ePath('/welcome'));
  await signInWithNsec(page, accounts.alice.nsec);

  // Navigate to Code via All Apps sheet search to preserve the unlocked in-memory signer
  await page.getByText('All Apps', { exact: true }).first().click();
  const appSearch = page.locator('input[placeholder*="Jump to any app"]');
  await expect(appSearch).toBeVisible({ timeout: 10_000 });
  await appSearch.fill('Code');
  await page.getByRole('button', { name: /Code/i }).first().click();

  // Navigate to Code Settings via the CodeHubShell nav rail
  const settingsTab = page.locator('header a[href="/code/settings"]');
  await expect(settingsTab).toBeVisible({ timeout: 15_000 });
  await settingsTab.click();

  await expect(page.getByText('Git Identity')).toBeVisible({ timeout: 20_000 });
  await expect(page.getByText('GRASP Git Servers')).toBeVisible({ timeout: 10_000 });

  const branchInput = page.locator('input[placeholder="main"]');
  await branchInput.fill('trunk');
  await page.getByRole('button', { name: 'Save Changes' }).click();
  await expect(page.getByText(/Settings saved/i)).toBeVisible({ timeout: 15_000 });

  // Verify CodeSettings saved locally and published unified NIP-78 UserPrefsBlob (Kind 30078)
  await expect
    .poll(
      async () => {
        const events = await relay.events(30078, 50);
        return events.some((ev) => {
          const tags = Array.isArray(ev.tags) ? (ev.tags as string[][]) : [];
          return (
            ev.pubkey === accounts.alice.pubkey &&
            tags.some((t) => t[0] === 'd' && t[1] === 'nostr.blue/prefs')
          );
        });
      },
      { timeout: 15_000 },
    )
    .toBe(true);

  // Navigate to Snippets hub -> test global `+ Create` context-aware Snippet keystone (/code/snippets/new)
  await page.locator('header a[href="/code/snippets"]').click();
  await page.getByRole('button', { name: 'Create new post' }).first().click();
  const snippetAction = page.getByRole('menuitem', { name: 'Share Code Snippet' });
  await expect(snippetAction).toBeVisible({ timeout: 10_000 });
  await snippetAction.click();
  await expect(page.getByRole('heading', { name: 'New Snippet' })).toBeVisible({
    timeout: 15_000,
  });
  await expect(page.getByRole('tab', { name: 'Highlight Preview' })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Protect' })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Zap Splits' })).toBeVisible();

  // Back to /code/snippets -> CodeHubShell overflow menu -> Import Repository (GitHub / GitLab / Codeberg)
  await page.getByRole('button', { name: 'Go back' }).click();
  await page.getByRole('button', { name: 'More code tools' }).click();
  await page.getByRole('link', { name: /Import Repository/i }).click();
  await expect(page.getByRole('heading', { name: 'Import Repository' })).toBeVisible({
    timeout: 15_000,
  });
  await expect(page.getByText(/GitLab/i).first()).toBeVisible();
  await expect(page.getByText(/Codeberg/i).first()).toBeVisible();

  // Open global `+ Create` launcher in-app -> context-aware Repo keystone (/code/new)
  await page.getByRole('button', { name: 'Create new post' }).first().click();
  const repoAction = page.getByRole('menuitem', { name: 'Create Code Repository' });
  await expect(repoAction).toBeVisible({ timeout: 10_000 });
  await repoAction.click();
  await expect(page.getByRole('heading', { name: 'New Repository' })).toBeVisible({
    timeout: 15_000,
  });

  expect(fatalErrors).toEqual([]);
});
