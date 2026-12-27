import { test as base, expect, type Page } from '@playwright/test';

const RELAY_PORT = Number(process.env.E2E_RELAY_PORT || 17777);
const CONTROL_PORT = Number(process.env.E2E_CONTROL_PORT || 17778);

export const RELAY_URL = `ws://127.0.0.1:${RELAY_PORT}`;
export const CONTROL_URL = `http://127.0.0.1:${CONTROL_PORT}`;

export interface TestAccount {
  name: string;
  pubkey: string;
  npub: string;
  nsec: string;
}

export interface FixtureAccounts {
  alice: TestAccount;
  bob: TestAccount;
  charlie: TestAccount;
}

export class RelayControl {
  async reset(opts?: { nip42?: boolean; auth_dm?: boolean }): Promise<void> {
    const init: RequestInit = opts
      ? {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify(opts),
        }
      : { method: 'POST' };
    const res = await fetch(`${CONTROL_URL}/reset`, init);
    if (!res.ok) throw new Error(`relay /reset failed: ${res.status}`);
  }

  async fixtures(): Promise<{ relay_url: string; accounts: FixtureAccounts }> {
    const res = await fetch(`${CONTROL_URL}/fixtures`);
    if (!res.ok) throw new Error(`relay /fixtures failed: ${res.status}`);
    return res.json();
  }

  async seed(payload: Record<string, unknown>): Promise<{ added: number; ids: string[] }> {
    const res = await fetch(`${CONTROL_URL}/seed`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
    });
    if (!res.ok) {
      throw new Error(`relay /seed failed (${res.status}): ${await res.text()}`);
    }
    return res.json();
  }

  async events(kind?: number, limit = 100): Promise<Array<Record<string, unknown>>> {
    const qs = new URLSearchParams({ limit: String(limit) });
    if (kind !== undefined) qs.set('kind', String(kind));
    const res = await fetch(`${CONTROL_URL}/events?${qs.toString()}`);
    if (!res.ok) throw new Error(`relay /events failed: ${res.status}`);
    return res.json();
  }
}

export function e2ePath(routePath = '/'): string {
  const sep = routePath.includes('?') ? '&' : '?';
  return `${routePath}${sep}e2e_relay=${encodeURIComponent(RELAY_URL)}`;
}

export async function signInWithNsec(page: Page, nsec: string): Promise<void> {
  const termsCheckbox = page.getByTestId('welcome-terms-checkbox');
  await expect(termsCheckbox).toBeVisible({ timeout: 20_000 });
  if (!(await termsCheckbox.isChecked())) {
    await termsCheckbox.check();
  }

  const keyTab = page.getByRole('button', { name: 'Key / Read-Only', exact: true });
  await expect(keyTab).toBeVisible({ timeout: 10_000 });
  await keyTab.click();

  const nsecInput = page.locator('input[placeholder="nsec1..."]');
  await expect(nsecInput).toBeVisible({ timeout: 10_000 });
  await nsecInput.fill(nsec);
  await page.locator('input[placeholder="Encryption password"]').fill('e2e-test-pass-1234');
  await page.locator('input[placeholder="Confirm encryption password"]').fill('e2e-test-pass-1234');
  await page.getByTestId('welcome-nsec-signin-btn').click();

  // When signing in from `/welcome` (e.g. redirected from signed-out `/`),
  // jump directly into Home once the session is active.
  if (new URL(page.url()).pathname === '/welcome') {
    const backToHome = page.getByRole('link', { name: /back to home/i });
    await expect(backToHome).toBeVisible({ timeout: 20_000 });
    await backToHome.click();
    await expect(page).toHaveURL(/\/(\?(list=|e2e_relay=).*)?$/, { timeout: 15_000 });
  }
}

export async function unlockAccountAfterReload(page: Page): Promise<void> {
  const pwInput = page.locator('input[placeholder="Enter password"]');
  await expect(pwInput).toBeVisible({ timeout: 20_000 });
  await pwInput.fill('e2e-test-pass-1234');
  await page.getByRole('button', { name: 'Unlock', exact: true }).click();
  await expect(pwInput).toBeHidden({ timeout: 15_000 });
}

export async function gotoAndUnlock(page: Page, routePath: string): Promise<void> {
  await page.goto(e2ePath(routePath));
  await unlockAccountAfterReload(page);
}

export async function switchFeedDropdownToGlobal(page: Page): Promise<void> {
  const trigger = page.getByRole('button', { name: /^(following|global)/i }).first();
  await expect(trigger).toBeVisible({ timeout: 20_000 });
  const directGlobalBtn = page.getByRole('button', { name: /^global$/i }).first();
  if (await directGlobalBtn.isVisible()) {
    const pressed = await directGlobalBtn.getAttribute('aria-pressed');
    const expanded = await directGlobalBtn.getAttribute('aria-expanded');
    if (pressed === 'true' || expanded !== null) {
      return;
    }
    await directGlobalBtn.click();
    return;
  }
  await trigger.click();
  const menuItem = page
    .getByRole('menuitem', { name: /global/i })
    .or(page.getByRole('option', { name: /global/i }))
    .or(page.locator('[role="menu"] button', { hasText: /global/i }))
    .first();
  if (await menuItem.isVisible({ timeout: 5_000 }).catch(() => false)) {
    await menuItem.click();
    return;
  }
  const fallbackBtn = page.getByRole('button', { name: /global/i }).last();
  await expect(fallbackBtn).toBeVisible({ timeout: 5_000 });
  await fallbackBtn.click();
}

export const test = base.extend<{ relay: RelayControl; fatalErrors: string[] }>({
  relay: async ({}, use) => {
    const ctl = new RelayControl();
    await ctl.reset();
    await use(ctl);
  },
  fatalErrors: async ({ page }, use) => {
    const errors: string[] = [];

    // Enforce 0 external network traffic during E2E runs.
    await page.route('**/*', (route) => {
      const url = route.request().url();
      if (
        url.startsWith('http://127.0.0.1') ||
        url.startsWith('http://localhost') ||
        url.startsWith('ws://127.0.0.1') ||
        url.startsWith('ws://localhost') ||
        url.startsWith('data:') ||
        url.startsWith('blob:')
      ) {
        return route.continue();
      }
      return route.abort('blockedbyclient');
    });

    page.on('pageerror', (err) => {
      errors.push(`pageerror: ${err.message}`);
    });
    page.on('console', (msg) => {
      if (process.env.E2E_DEBUG_CONSOLE) {
        console.log(`[browser:${msg.type()}] ${msg.text()}`);
      }
      if (msg.type() === 'error') {
        const text = msg.text();
        if (
          text.includes('panicked at') ||
          text.includes('RuntimeError:') ||
          text.includes('unreachable executed')
        ) {
          errors.push(`wasm-panic: ${text}`);
        }
      }
    });

    await use(errors);
    expect(errors, `Unexpected fatal browser/WASM errors:\n${errors.join('\n')}`).toEqual([]);
  },
});

export { expect };
