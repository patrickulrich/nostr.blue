import { test, expect, e2ePath } from './fixtures';

test('Map alias, search and manual directions stay inside the app', async ({
  page,
  fatalErrors,
}) => {
  await page.addInitScript(() =>
    Object.defineProperty(window, 'WebGL2RenderingContext', { value: undefined }),
  );
  await page.route('https://tile.openstreetmap.org/**', (route) => route.fulfill({ status: 204 }));
  await page.route('https://photon.komoot.io/**', (route) =>
    route.fulfill({
      json: {
        features: [
          { geometry: { coordinates: [0.01, 0.01] }, properties: { name: 'Station Square' } },
        ],
      },
    }),
  );
  await page.route('https://valhalla1.openstreetmap.de/**', (route) =>
    route.fulfill({
      json: {
        trip: {
          summary: { length: 1.5, time: 240 },
          legs: [{ shape: '??_pR_pR', maneuvers: [{ instruction: 'Head north' }] }],
        },
      },
    }),
  );
  await page.goto(e2ePath('/map?lat=1&lon=2&label=Meeting+point'));
  await expect(page).toHaveURL(/\/maps\?/);
  await expect(page.getByRole('heading', { name: 'Meeting point' })).toBeVisible();
  await expect(page.locator('.leaflet-container')).toBeVisible();
  const search = page.getByLabel('Search maps');
  await search.fill('Station');
  await search.press('Enter');
  await expect(page.getByRole('heading', { name: 'Station Square' })).toBeVisible();
  await page.getByRole('button', { name: 'Directions', exact: true }).click();
  await page.getByLabel('From', { exact: true }).fill('0, 0');
  await page.getByRole('button', { name: 'Go', exact: true }).click();
  await expect(page.getByText('Head north')).toBeVisible();
  await expect(page.getByText('1.5 km · 4 min')).toBeVisible();
  await page.getByLabel('Close directions').click();
  await expect(page.getByText('Head north')).toHaveCount(0);
  expect(fatalErrors).toEqual([]);
});

test('A clean basemap persists and explicit layers stay temporary', async ({
  page,
  fatalErrors,
}) => {
  await page.setViewportSize({ width: 390, height: 780 });
  await page.route('https://tiles.openfreemap.org/**', (route) =>
    route.fulfill({ json: { version: 8, sources: {}, layers: [] } }),
  );
  await page.route('https://tile.openstreetmap.org/**', (route) => route.fulfill({ status: 204 }));
  const layers = page.locator('summary').filter({ hasText: 'Layers' });
  const places = page.getByRole('checkbox', { name: 'Places', exact: true });
  const bitcoin = page.getByRole('checkbox', { name: 'Bitcoin', exact: true });
  await page.goto(e2ePath('/maps'));
  await layers.click();
  await expect(places).toBeChecked();
  await expect(bitcoin).toBeChecked();
  await places.uncheck();
  await bitcoin.uncheck();
  await page.goto(e2ePath('/maps?layer=places&g=9v6kp'));
  await layers.click();
  await expect(places).toBeChecked();
  await expect(bitcoin).not.toBeChecked();
  await bitcoin.check();
  await page.goto(e2ePath('/maps'));
  await layers.click();
  await expect(places).not.toBeChecked();
  await expect(bitcoin).not.toBeChecked();
  expect(fatalErrors).toEqual([]);
});

test('MapLibre paints the full map panel after its stylesheet loads', async ({
  page,
  fatalErrors,
}) => {
  await page.route('https://tiles.openfreemap.org/styles/**', (route) =>
    route.fulfill({
      json: {
        version: 8,
        sources: {},
        layers: [{ id: 'land', type: 'background', paint: { 'background-color': '#44aa88' } }],
      },
    }),
  );
  await page.goto(e2ePath('/maps'));
  const map = page.locator('.maplibregl-map');
  const canvas = map.locator('canvas.maplibregl-canvas');
  await expect(canvas).toBeVisible();
  await expect
    .poll(() =>
      map.evaluate((el) => {
        const panel = el.parentElement!;
        const canvas = el.querySelector('canvas')!;
        return (
          panel.clientHeight > 0 &&
          el.clientHeight === panel.clientHeight &&
          canvas.clientHeight === panel.clientHeight &&
          canvas.clientWidth === panel.clientWidth
        );
      }),
    )
    .toBe(true);
  await canvas.click();
  await expect(page.getByRole('heading', { name: 'Dropped pin' })).toBeVisible();
  expect(fatalErrors).toEqual([]);
});

test('Bitcoin pins hydrate on demand and survive a reload without a second snapshot', async ({
  page,
  fatalErrors,
}) => {
  await page.addInitScript(() =>
    Object.defineProperty(window, 'WebGL2RenderingContext', { value: undefined }),
  );
  await page.route('https://tile.openstreetmap.org/**', (route) => route.fulfill({ status: 204 }));
  let snapshots = 0;
  const sync: URL[] = [];
  const merchant = {
    id: 72,
    lat: 25,
    lon: 0,
    name: 'Harbor Cafe',
    osm_id: 'node:123',
    verified_at: '2026-01-01',
    updated_at: '2026-01-02T12:30:00Z',
    'osm:payment:lightning': 'yes',
  };
  await page.route('https://cdn.static.btcmap.org/**', (route) => {
    snapshots++;
    return route.fulfill({
      json: [{ id: 72, lat: 25, lon: 0 }],
      headers: { 'last-modified': 'Thu, 01 Jan 2026 12:00:00 GMT' },
    });
  });
  await page.route('https://api.btcmap.org/v4/**', (route) => {
    const url = new URL(route.request().url());
    if (url.pathname === '/v4/places/72')
      return route.fulfill({
        json: {
          ...merchant,
          opening_hours: 'Mo-Fr 08:00-18:00',
          payment_provider: 'Cafe payments',
        },
      });
    if (url.pathname === '/v4/areas')
      return route.fulfill({
        json: [
          { name: 'Harbor community', website_url: 'https://example.org', upcoming_events: [] },
        ],
      });
    if (!url.searchParams.get('fields')?.includes('lat,'))
      return route.fulfill({ json: [merchant] });
    sync.push(url);
    if (sync.length > 1) return route.abort();
    return route.fulfill({ json: [merchant] });
  });
  await page.goto(e2ePath('/maps?layer=btcmap'));
  const marker = page.locator('path.leaflet-interactive[fill="#ea580c"]');
  await expect(marker).toHaveCount(1);
  const layers = page.locator('summary').filter({ hasText: 'Layers' });
  await layers.click();
  await expect(page.getByText('Loading merchants…')).toHaveCount(0);
  const nfc = page.getByRole('checkbox', { name: 'NFC', exact: true });
  await nfc.check();
  await expect(marker).toHaveCount(0);
  await nfc.uncheck();
  await layers.click();
  await marker.click();
  await expect(page.getByText('Cafe payments')).toBeVisible();
  await expect(page.getByText('Harbor community')).toBeVisible();
  await page.getByLabel('Close pin').click();
  await page.locator('.leaflet-control-zoom-in').click();
  await expect(marker).toHaveCount(1);
  expect(sync).toHaveLength(1);
  await page.reload();
  await expect(marker).toHaveCount(1);
  await expect.poll(() => sync.length).toBe(2);
  expect(snapshots).toBe(1);
  expect(Date.parse(sync[0].searchParams.get('updated_since')!)).toBe(
    Date.parse('2026-01-01T12:00:00Z'),
  );
  expect(sync[1].searchParams.get('include_deleted')).toBe('true');
  expect(Date.parse(sync[1].searchParams.get('updated_since')!)).toBe(
    Date.parse(merchant.updated_at),
  );
  expect(fatalErrors).toEqual([]);
});

test('Legacy map entries land on the shared hub and radar stays optional', async ({
  page,
  fatalErrors,
}) => {
  await page.addInitScript(() =>
    Object.defineProperty(window, 'WebGL2RenderingContext', { value: undefined }),
  );
  await page.route('https://tile.openstreetmap.org/**', (route) => route.fulfill({ status: 204 }));
  await page.route('https://api.rainviewer.com/**', (route) =>
    route.fulfill({
      json: {
        host: 'https://tilecache.rainviewer.com',
        radar: {
          past: [
            { time: 1800000000, path: '/test' },
            { time: 1800000300, path: '/recent' },
          ],
        },
      },
    }),
  );
  await page.route('https://tilecache.rainviewer.com/**', (route) =>
    route.fulfill({ status: 204 }),
  );
  const layers = page.locator('summary').filter({ hasText: 'Layers' });
  await page.goto(e2ePath('/deflock'));
  await expect(page).toHaveURL(/maps\?layer=deflock/);
  await layers.click();
  await expect(page.getByRole('checkbox', { name: 'DeFlock' })).toBeChecked();
  await expect(page.getByText('Zoom in for cameras')).toBeVisible();
  await page.goto(e2ePath('/places/map'));
  await expect(page).toHaveURL(/maps\?layer=places(,|%2C)btcmap/);
  await layers.click();
  await expect(page.getByRole('checkbox', { name: 'Bitcoin', exact: true })).toBeChecked();
  await page.getByRole('checkbox', { name: 'Radar' }).check();
  await layers.click();
  await page.getByLabel('Radar provider').selectOption('global');
  await expect(page.getByLabel('Radar time')).toHaveAttribute('max', '1');
  await page.getByRole('button', { name: 'Play', exact: true }).click();
  await page.getByRole('button', { name: 'Pause', exact: true }).click();
  await page.getByLabel('Radar provider').selectOption('us');
  await expect(page.getByLabel('Radar time')).toHaveAttribute('max', '10');
  await layers.click();
  await page.getByRole('checkbox', { name: 'Radar' }).uncheck();
  await expect(page.getByLabel('Radar time')).toHaveCount(0);
  expect(fatalErrors).toEqual([]);
});

test('Camera filters update independently and a shared camera reopens its inspector', async ({
  page,
  fatalErrors,
}) => {
  await page.addInitScript(() =>
    Object.defineProperty(window, 'WebGL2RenderingContext', { value: undefined }),
  );
  await page.route('https://tile.openstreetmap.org/**', (route) => route.fulfill({ status: 204 }));
  let requests = 0;
  await page.route('**/api/interpreter?*', (route) => {
    requests++;
    return route.fulfill({
      json: {
        elements: [
          {
            id: 500,
            lat: 40.0005,
            lon: -74.998,
            tags: {
              operator: 'Demo operator',
              'surveillance:zone': 'traffic',
              'camera:direction': '90',
            },
          },
        ],
      },
    });
  });
  await page.goto(e2ePath('/maps?layer=deflock&lat=40&lon=-75&z=15'));
  await page.getByLabel('Close pin').click();
  const marker = page.locator('.nb-camera');
  await expect(marker).toHaveCount(1);
  const layers = page.locator('summary').filter({ hasText: 'Layers' });
  await layers.click();
  await page.getByText('1 cameras · Filters').click();
  await page.getByRole('button', { name: 'Parking', exact: true }).click();
  await expect(marker).toHaveCount(0);
  await page.getByRole('button', { name: 'Parking', exact: true }).click();
  await layers.click();
  await marker.click();
  await expect(page.getByRole('heading', { name: 'Demo operator' })).toBeVisible();
  await expect(page.getByRole('link', { name: 'Inspect on OSM' })).toHaveAttribute(
    'href',
    'https://www.openstreetmap.org/node/500',
  );
  const count = requests;
  await page.goto(e2ePath('/maps?layer=deflock&lat=40&lon=-75&z=15&osm=node:500'));
  await expect(page.getByText('Camera notes & status')).toBeVisible();
  await expect(marker).toHaveCount(1);
  expect(requests).toBe(count);
  expect(fatalErrors).toEqual([]);
});

test('Map event scope and meetup pins work without a GPS fix', async ({ page, fatalErrors }) => {
  await page.addInitScript(() =>
    Object.defineProperty(window, 'WebGL2RenderingContext', { value: undefined }),
  );
  await page.route('https://tile.openstreetmap.org/**', (route) => route.fulfill({ status: 204 }));
  await page.route('https://api.btcmap.org/v4/events?*', (route) =>
    route.fulfill({
      json: [
        {
          id: 7,
          lat: 25,
          lon: 0,
          name: 'Local meetup',
          website: 'https://example.org/meetup',
          starts_at: '2099-01-01T12:00:00Z',
          updated_at: '2026-01-01T12:00:00Z',
          status: 'live',
        },
        {
          id: 8,
          lat: 25,
          lon: 0,
          name: 'Removed meetup',
          website: 'https://example.org/removed',
          starts_at: '2099-01-01T12:00:00Z',
          updated_at: '2026-01-02T12:00:00Z',
          deleted_at: '2026-01-02T12:00:00Z',
          status: 'live',
        },
      ],
    }),
  );
  await page.goto(e2ePath('/maps?layer=events&scope=my'));
  const layers = page.locator('summary').filter({ hasText: 'Layers' });
  await layers.click();
  await expect(page.getByRole('checkbox', { name: 'My calendar' })).toBeChecked();
  await page.getByRole('checkbox', { name: 'Bitcoin meetups' }).check();
  const marker = page.locator('path.leaflet-interactive[fill="#ea580c"]');
  await expect(marker).toHaveCount(1);
  await page.getByLabel('Event dates').selectOption('week');
  await expect(marker).toHaveCount(0);
  await page.getByLabel('Event dates').selectOption('upcoming');
  await layers.click();
  await marker.click();
  await expect(page.getByRole('link', { name: 'Meetup details' })).toHaveAttribute(
    'href',
    'https://example.org/meetup',
  );
  await expect(page.getByRole('link', { name: 'Create event here' })).toHaveAttribute(
    'href',
    /calendar\/new\?.*g=[a-z0-9]{8}/,
  );
  expect(fatalErrors).toEqual([]);
});

// Exercise a real regional or global export without sending browser requests to a provider.
if (process.env.E2E_BTCMAP_SNAPSHOT) {
  for (const fallback of [true, false]) {
    test(
      'Cached global BTCMap export stays interactive in ' + (fallback ? 'Leaflet' : 'MapLibre'),
      async ({ page, fatalErrors }) => {
        if (fallback)
          await page.addInitScript(() =>
            Object.defineProperty(window, 'WebGL2RenderingContext', { value: undefined }),
          );
        await page.route('https://tile.openstreetmap.org/**', (r) => r.fulfill({ status: 204 }));
        await page.route('https://tiles.openfreemap.org/**', (r) =>
          r.fulfill({ json: { version: 8, sources: {}, layers: [] } }),
        );
        await page.route('https://cdn.static.btcmap.org/**', (r) =>
          r.fulfill({ path: process.env.E2E_BTCMAP_SNAPSHOT! }),
        );
        await page.goto(e2ePath('/maps?layer=btcmap'));
        const layers = page.locator('summary').filter({ hasText: 'Layers' });
        await layers.click();
        await expect(page.getByText('Showing cached merchants')).toBeVisible();
        if (fallback) await expect(page.locator('.marker-cluster').first()).toBeVisible();
        await page.getByRole('checkbox', { name: 'Bitcoin', exact: true }).uncheck();
        await layers.click();
        await page.getByRole('region', { name: 'Interactive map' }).click();
        await expect(page.getByRole('heading', { name: 'Dropped pin' })).toBeVisible();
        expect(fatalErrors).toEqual([]);
      },
    );
  }
}

test('A single viewport query finds places on either side of a geohash boundary', async ({
  page,
  relay,
  fatalErrors,
}) => {
  await page.addInitScript(() =>
    Object.defineProperty(window, 'WebGL2RenderingContext', { value: undefined }),
  );
  await page.route('https://tile.openstreetmap.org/**', (route) => route.fulfill({ status: 204 }));
  const queries: string[][] = [];
  page.on('websocket', (ws) =>
    ws.on('framesent', ({ payload }) => {
      if (typeof payload !== 'string' || !payload.startsWith('["REQ"')) return;
      const req = JSON.parse(payload);
      for (const f of req.slice(2)) if (f.kinds?.includes(37515) && f['#g']) queries.push(f['#g']);
    }),
  );
  for (const [hash, lon, name] of [
    ['ebpbpb', -0.002, 'West cafe'],
    ['s00000', 0.002, 'East cafe'],
  ] as const) {
    await relay.seed({
      note: {
        kind: 37515,
        author: 'bob',
        content: JSON.stringify({
          type: 'FeatureCollection',
          features: [{ type: 'Feature', geometry: { type: 'Point', coordinates: [lon, 0.001] } }],
        }),
        tags: [
          ['d', hash],
          ['name', name],
          ['amenity', 'cafe'],
          ...Array.from(hash, (_, i) => ['g', hash.slice(0, i + 1)]),
        ],
      },
    });
  }
  await page.goto(e2ePath('/maps?layer=places&lat=0&lon=0&z=15'));
  await page.getByLabel('Close pin').click();
  const pins = page.locator('path.leaflet-interactive[fill="#9333ea"]');
  await expect(pins).toHaveCount(2);
  expect(
    queries.some(
      (cells) =>
        cells.length <= 9 &&
        cells.some((h) => 'ebpbpb'.startsWith(h)) &&
        cells.some((h) => 's00000'.startsWith(h)),
    ),
  ).toBeTruthy();
  await pins.first().click();
  await expect(page.getByRole('link', { name: 'View details' })).toHaveAttribute('href', /naddr1/);
  expect(fatalErrors).toEqual([]);
});
