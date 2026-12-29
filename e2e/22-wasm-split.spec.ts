import { test, expect, e2ePath } from './fixtures';
import fs from 'node:fs';
import path from 'node:path';

const WEB_ROOT =
  process.env.E2E_WEB_ROOT ||
  path.resolve(process.cwd(), 'target/dx/nostrblue/debug/web/public');
const REQUIRE_SPLIT = process.env.E2E_REQUIRE_SPLIT === '1';

function hasSplitChunksOnDisk(): boolean {
  const assetsDir = path.join(WEB_ROOT, 'assets');
  if (!fs.existsSync(assetsDir)) return false;
  return fs
    .readdirSync(assetsDir)
    .some((f) => f.startsWith('module_') && f.endsWith('.wasm'));
}

test('progressive vertical routes load cleanly (and defer wasm-split chunks when built with wasm_split)', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });
  const isSplitBundle = hasSplitChunksOnDisk();
  if (REQUIRE_SPLIT) {
    expect(isSplitBundle, `Expected module_*.wasm split chunks under ${WEB_ROOT}/assets`).toBe(
      true,
    );
  }

  const fetchedWasms: string[] = [];
  page.on('response', (res) => {
    const u = res.url();
    if (u.endsWith('.wasm') && res.status() === 200) {
      fetchedWasms.push(new URL(u).pathname);
    }
  });

  // 1. Landing on `/explore` must render cleanly without eagerly fetching vertical chunks.
  await page.goto(e2ePath('/explore'));
  await expect(page.locator('nav, aside, main').first()).toBeVisible({ timeout: 20_000 });
  if (isSplitBundle) {
    const eagerModules = fetchedWasms.filter((p) => p.includes('/module_'));
    expect(eagerModules, 'First-visit /explore must not eagerly fetch split vertical chunks').toEqual(
      [],
    );
  }

  // 1b. Navigating to `/welcome` fetches only the lightweight welcome chunk (~115 KiB gz),
  //     NOT the 2+ MiB `extras` chunk.
  const waitWelcome = isSplitBundle
    ? page.waitForResponse(
        (res) =>
          res.status() === 200 &&
          res.url().includes('module_') &&
          res.url().includes('welcome') &&
          res.url().endsWith('.wasm'),
        { timeout: 20_000 },
      )
    : null;
  await page.goto(e2ePath('/welcome'));
  if (waitWelcome) {
    await waitWelcome;
    const eagerExtras = fetchedWasms.filter(
      (p) =>
        p.includes('/module_') &&
        (p.includes('settings_ops') ||
          p.includes('games_chess') ||
          p.includes('nests_sites_dvm') ||
          p.includes('recipes_tools')),
    );
    expect(eagerExtras, '/welcome must not pull deferred secondary chunks').toEqual([]);
  }
  await expect(page.locator('main, body').first()).toBeVisible({ timeout: 20_000 });

  // 2. Navigating across representative deferred verticals loads each chunk on demand.
  const verticalRoutes: Array<[string, string]> = [
    ['/weather', 'weather'],
    ['/faith/bible/BSB/GEN/1', 'faith'],
    ['/marketplace', 'shop'],
    ['/code', 'code'],
    ['/nips', 'kb'],
    ['/mostro', 'mostro'],
    ['/wallet', 'wallets'],
    ['/games/chess', 'games_chess'],
    ['/marmot', 'marmot'],
    ['/settings', 'settings_ops'],
  ];

  for (const [route, chunkHint] of verticalRoutes) {
    const waitChunk = isSplitBundle
      ? page.waitForResponse(
          (res) =>
            res.status() === 200 &&
            res.url().includes('module_') &&
            res.url().includes(chunkHint) &&
            res.url().endsWith('.wasm'),
          { timeout: 20_000 },
        )
      : null;

    await page.goto(e2ePath(route));
    if (waitChunk) {
      await waitChunk;
    }
    await expect(page.locator('main, nav, aside').first()).toBeVisible({ timeout: 20_000 });
    const textLen = await page.evaluate(() => document.body.innerText.trim().length);
    expect(textLen, `Route ${route} rendered empty content`).toBeGreaterThan(20);
  }

  expect(fatalErrors).toEqual([]);
});

test('offline wasm-split chunk failure shows Retry boundary and recovers cleanly', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await relay.seed({ scenario: 'base' });
  const isSplitBundle = hasSplitChunksOnDisk();
  test.skip(!isSplitBundle && !REQUIRE_SPLIT, 'Offline chunk failure test requires wasm_split build');

  let blockWeather = true;
  await page.route('**/assets/module_*weather*.wasm', (route) =>
    blockWeather ? route.abort('failed') : route.continue(),
  );

  await page.goto(e2ePath('/weather'));
  await expect(page.getByText("Couldn't load Weather", { exact: false })).toBeVisible({
    timeout: 20_000,
  });
  const retryBtn = page.getByRole('button', { name: 'Retry', exact: true });
  await expect(retryBtn).toBeVisible();

  blockWeather = false;
  await retryBtn.click();
  await expect(page.getByText("Couldn't load Weather", { exact: false })).toBeHidden({
    timeout: 20_000,
  });

  expect(fatalErrors).toEqual([]);
});

test('service worker discoverActiveAssets retains wasm-split /./assets/module_*.wasm URLs', async () => {
  const swSource = fs.readFileSync(path.resolve(process.cwd(), 'public/sw.js'), 'utf8');
  // Verify the SW regex extracts wasm-split's `/./assets/module_*.wasm` entries
  // and normalizes `/./assets/...` -> `/assets/...` so active split chunks survive activation.
  const match = swSource.match(/const assetRegex = (\/.*\/g);/);
  expect(match, 'public/sw.js must define assetRegex in discoverActiveAssets').toBeTruthy();
  const re = new RegExp(match![1].slice(1, -2), 'g');
  const sample =
    'makeLoad("/./assets/module_12_render_weather_chunk-dxh1234.wasm",[],f);makeLoad("/./assets/chunk_0_split-dxh5678.wasm",[],f);';
  const found = (sample.match(re) || []).map((p) => (p.startsWith('/./') ? p.slice(2) : p));
  expect(found).toContain('/assets/module_12_render_weather_chunk-dxh1234.wasm');
  expect(found).toContain('/assets/chunk_0_split-dxh5678.wasm');
});
