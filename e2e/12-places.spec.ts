import type { Page } from '@playwright/test';
import { test, expect, e2ePath, signInWithNsec } from './fixtures';

test('Bible chapter and place dialog open the same in-app chapter map', async ({
  page,
  fatalErrors,
}) => {
  await page.addInitScript(() =>
    Object.defineProperty(window, 'WebGL2RenderingContext', { value: undefined }),
  );
  await page.route('https://tile.openstreetmap.org/**', (route) => route.fulfill({ status: 204 }));
  const translation = {
    id: 'eng_web',
    name: 'World English Bible',
    englishName: 'World English Bible',
    shortName: 'WEB',
    language: 'eng',
    textDirection: 'ltr',
    availableFormats: [],
    listOfBooksApiLink: '',
    numberOfBooks: 66,
    totalNumberOfChapters: 1189,
    totalNumberOfVerses: 31102,
  };
  const book = {
    id: 'ACT',
    name: 'Acts',
    commonName: 'Acts',
    order: 44,
    numberOfChapters: 28,
    firstChapterNumber: 1,
    firstChapterApiLink: '',
    lastChapterNumber: 28,
    lastChapterApiLink: '',
    totalNumberOfVerses: 1007,
  };
  const place = {
    id: 'philippi',
    name: 'Philippi',
    latitude: 41.01,
    longitude: 24.28,
    verses: [12, 14],
    apiLink: '/api/d/theographic/places/philippi.json',
  };
  const places = [
    place,
    { id: 'lystra', name: 'Lystra', latitude: 37.6, longitude: 32.5, verses: [1] },
    { id: 'other', name: 'Unknown' },
  ];
  await page.route('https://bible.helloao.org/api/**', (route) => {
    const url = route.request().url();
    if (url.endsWith('philippi.json')) return route.fulfill({ json: { place } });
    if (url.includes('/d/')) return route.fulfill({ json: { chapter: { number: 16, places } } });
    if (url.endsWith('books.json')) return route.fulfill({ json: { translation, books: [book] } });
    if (url.endsWith('16.json'))
      return route.fulfill({
        json: {
          translation,
          book,
          thisChapterLink: '',
          numberOfVerses: 1,
          chapter: { number: 16, content: [{ type: 'verse', number: 12, content: ['Philippi'] }] },
        },
      });
    return route.fulfill({ json: { translations: [translation] } });
  });
  await page.goto(e2ePath('/faith/bible/eng_web/ACT/16'));
  await page.getByRole('button', { name: 'People & Places' }).click();
  const list = page.getByRole('link', { name: 'Open in Maps' }).first();
  const href = await list.getAttribute('href');
  expect(href).toContain('/maps?layer=scripture');
  expect(href).toContain('lat=41.01&lon=24.28');
  await expect(page.getByRole('link', { name: 'Map all (2)' })).toHaveAttribute(
    'href',
    /layer=scripture.*ch=16/,
  );
  await page.getByRole('button', { name: 'Philippi', exact: true }).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog.locator('.leaflet-container')).toBeVisible();
  const link = dialog.getByRole('link', { name: 'Open in Maps' });
  await expect(link).toHaveAttribute('href', href!);
  await link.click();
  await expect(page).toHaveURL(/\/maps\?layer=scripture/);
  await expect(page.getByRole('button', { name: 'Lystra' })).toBeVisible();
  await expect(page.getByRole('link', { name: 'v.12' })).toHaveAttribute(
    'href',
    '/faith/bible/eng_web/ACT/16?verse=12',
  );
  expect(fatalErrors).toEqual([]);
});

test('Places directory, OSM detail and directions share the same map engine', async ({
  page,
  fatalErrors,
}) => {
  await page.addInitScript(() => {
    Object.defineProperty(window, 'WebGL2RenderingContext', { value: undefined });
    localStorage.setItem(
      'nostr_blue_places_location:guest',
      JSON.stringify({
        lat: 41.01,
        lon: 24.28,
        display_name: 'Philippi',
        city: 'Philippi',
        state: null,
      }),
    );
  });
  await page.route('https://tile.openstreetmap.org/**', (route) => route.fulfill({ status: 204 }));
  await page.route('https://overpass-api.de/**', (route) =>
    route.fulfill({
      json: {
        elements: [
          {
            type: 'node',
            id: 1001,
            lat: 41.01,
            lon: 24.28,
            tags: {
              name: 'Sunrise Coffee',
              amenity: 'cafe',
              opening_hours: '24/7',
              wheelchair: 'yes',
            },
          },
          {
            type: 'way',
            id: 1002,
            center: { lat: 41.02, lon: 24.28 },
            tags: { name: 'Market Street', shop: 'bakery' },
          },
        ],
      },
    }),
  );
  await page.route('https://api.btcmap.org/v4/places/node:1001**', (route) =>
    route.fulfill({
      json: {
        id: 5,
        osm_id: 'node:1001',
        name: 'Sunrise Coffee',
        lat: 41.01,
        lon: 24.28,
        'osm:payment:lightning': 'yes',
      },
    }),
  );
  await page.route('https://api.btcmap.org/v4/places/5/comments', (route) =>
    route.fulfill({ json: [{ text: 'Paid in sats' }] }),
  );
  await page.goto(e2ePath('/places'));
  await expect(page.getByText('Market Street')).toBeVisible();
  await page.getByRole('button', { name: 'Map', exact: true }).click();
  await expect(page.locator('.leaflet-container')).toBeVisible();
  await page.getByRole('button', { name: 'List', exact: true }).click();
  await page.getByRole('button', { name: 'Open', exact: true }).click();
  await expect(page.getByText('Market Street')).toHaveCount(0);
  await expect(page.getByRole('link', { name: /Sunrise Coffee/ })).toHaveAttribute(
    'href',
    '/places/osm/node/1001',
  );
  await page.setViewportSize({ width: 390, height: 800 });
  await page.getByRole('button', { name: 'Map', exact: true }).click();
  await expect(page.locator('.leaflet-container')).toBeVisible();
  const pin = page.locator('path.leaflet-interactive');
  await expect(pin).toHaveCount(1);
  await pin.click();
  await page.getByRole('link', { name: /View Place/i }).click();
  await expect(page).toHaveURL(/\/places\/osm\/node\/1001/);
  await expect(page.getByText('Paid in sats')).toBeVisible();
  await expect(page.getByText('Lightning', { exact: true })).toBeVisible();
  await expect(page.locator('.leaflet-container')).toBeVisible();
  await page.getByRole('button', { name: 'Write review' }).click();
  await page.getByRole('button', { name: 'Overall 4 stars' }).click();
  await expect(page.getByRole('button', { name: 'Publish review' })).toBeEnabled();
  await page.getByRole('link', { name: 'Directions' }).click();
  await expect(page).toHaveURL(/\/maps\?.*lat=41.01&lon=24.28.*dir=1/);
  expect(fatalErrors).toEqual([]);
});

test('Signed OSM reviews and guides use the local relay and preserve their target', async ({
  page,
  relay,
  fatalErrors,
}) => {
  const { accounts } = await relay.fixtures();
  await relay.seed({ scenario: 'base' });
  await bakery(page, accounts.alice.nsec, accounts.alice.pubkey);
  await page.getByRole('button', { name: 'Write review' }).click();
  await page.getByRole('button', { name: 'Overall 4 stars' }).click();
  await page.getByRole('button', { name: 'service 5 stars' }).click();
  await page.getByPlaceholder('What was your experience?').fill('Friendly service');
  await page.getByRole('button', { name: 'Publish review' }).click();
  await expect.poll(async () => (await relay.events(31555)).length).toBe(1);
  const [review] = await relay.events(31555);
  expect(review.content).toBe('Friendly service');
  expect(review.tags).toEqual(
    expect.arrayContaining([
      ['d', 'osm:way:72'],
      ['i', 'osm:way:72', 'https://www.openstreetmap.org/way/72'],
      ['k', 'osm'],
      ['rating', '0.8', 'thumb'],
      ['rating', '1', 'service'],
    ]),
  );
  await page.getByRole('button', { name: 'Save to guide' }).click();
  await page.getByPlaceholder('Guide name').fill('Breakfast stops');
  await page.getByRole('button', { name: 'Save publicly' }).click();
  await expect.poll(async () => (await relay.events(30003)).length).toBe(1);
  const [guide] = await relay.events(30003);
  expect(guide.tags).toEqual(
    expect.arrayContaining([
      ['t', 'place-guide'],
      ['i', 'osm:way:72'],
    ]),
  );
  await page.getByRole('link', { name: 'Map all (1)' }).click();
  await expect(page).toHaveURL(/\/maps\?list=naddr1/);
  await expect(page.getByRole('link', { name: /Breakfast stops/ })).toBeVisible();
  const naddr = new URL(page.url()).searchParams.get('list');
  await page.goto(e2ePath('/' + naddr));
  await expect(page.getByRole('link', { name: 'Map all (1)' })).toBeVisible();
  await expect(page.getByRole('link', { name: 'Morning Bakery' })).toHaveAttribute(
    'href',
    '/places/osm/way/72',
  );
  expect(fatalErrors).toEqual([]);
});

async function bakery(page: Page, nsec: string, pubkey: string) {
  await page.addInitScript(() =>
    Object.defineProperty(window, 'WebGL2RenderingContext', { value: undefined }),
  );
  await page.route('https://tile.openstreetmap.org/**', (route) => route.fulfill({ status: 204 }));
  await page.route('https://overpass-api.de/**', (route) =>
    route.fulfill({
      json: {
        elements: [
          {
            type: 'way',
            id: 72,
            center: { lat: 41.01, lon: 24.28 },
            tags: { name: 'Morning Bakery', shop: 'bakery', website: 'https://example.org/bakery' },
          },
        ],
      },
    }),
  );
  await page.goto(e2ePath('/'));
  await signInWithNsec(page, nsec);
  // Seed the account-scoped Places location AFTER sign-in (Guest -> Account
  // login resets guest-scoped location keys under W3-P1-11).
  await page.evaluate((pk) => {
    localStorage.setItem(
      `nostr_blue_places_location:${pk.toLowerCase()}`,
      JSON.stringify({
        lat: 41.01,
        lon: 24.28,
        display_name: 'Philippi',
        city: 'Philippi',
        state: null,
      }),
    );
  }, pubkey);
  const sidebar = page.getByRole('complementary', { name: 'Primary navigation' });
  const placesLink = sidebar.getByRole('link', { name: 'Places', exact: true });
  if (await placesLink.isVisible().catch(() => false)) {
    await placesLink.click();
  } else {
    await sidebar.getByRole('button', { name: 'All Apps' }).click();
    await page.getByRole('button', { name: 'Places', exact: true }).first().click({ timeout: 5000 });
  }
  await page.getByRole('link', { name: /Morning Bakery/ }).click();
}

test('BTCMap actions require opt-in and an invalid boost invoice never reaches a wallet', async ({
  page,
  relay,
  fatalErrors,
}) => {
  const { accounts } = await relay.fixtures();
  await relay.seed({ scenario: 'base' });
  let signed = false;
  let report: unknown;
  let storefront: unknown;
  let paidComment: unknown;
  let saved = false;
  let revoked = false;
  let lookups = 0;
  await page.route('https://api.btcmap.org/v4/**', async (route) => {
    const req = route.request();
    const path = new URL(req.url()).pathname.slice(4);
    const auth = req.headers()['authorization'];
    if (path === 'places/99') lookups++;
    if (path === 'places/way:72' || path === 'places/99')
      return route.fulfill({
        json: { id: 99, lat: 41.01, lon: 24.28, name: 'Morning Bakery', osm_id: 'way:72' },
      });
    if (path === 'auth/nostr') {
      signed = req.method() === 'POST' && auth?.startsWith('Nostr ') === true;
      return route.fulfill({
        json: { npub: accounts.alice.npub, username: 'test-baker', token: 'mock-session' },
      });
    }
    if (auth !== 'Bearer mock-session') return route.fulfill({ json: [] });
    if (path === 'places/saved') {
      if (req.method() === 'GET')
        return route.fulfill({
          json: saved ? [{ id: 99, name: 'Morning Bakery', lat: 41.01, lon: 24.28 }] : [],
        });
      if (req.method() === 'POST') saved = req.postDataJSON() === 99;
      return route.fulfill({ json: saved ? [99] : [] });
    }
    if (path === 'places/99/images' && req.method() === 'POST') {
      storefront = req.postDataJSON();
      return route.fulfill({ json: { id: 5 } });
    }
    if (path === 'place-comments/quote') return route.fulfill({ json: { quote_sat: 45 } });
    if (path === 'place-comments') {
      paidComment = req.postDataJSON();
      return route.fulfill({ json: { invoice: 'invalid-invoice' } });
    }
    if (path === 'place-reports') {
      report = req.postDataJSON();
      return route.fulfill({ json: { id: 1 } });
    }
    if (path === 'place-boosts/quote')
      return route.fulfill({
        json: { quote_30d_sat: 100, quote_90d_sat: 200, quote_365d_sat: 300 },
      });
    if (path === 'place-boosts') return route.fulfill({ json: { invoice: 'invalid-invoice' } });
    if (path === 'auth/signout') {
      revoked = true;
      return route.fulfill({ json: { id: 1 } });
    }
    return route.fulfill({ json: [] });
  });
  await bakery(page, accounts.alice.nsec, accounts.alice.pubkey);
  await page.getByRole('button', { name: 'Contribute to BTCMap' }).click();
  expect(signed).toBe(false);
  await page.getByRole('button', { name: 'Connect with Nostr' }).click();
  await expect(page.getByText('Connected as test-baker')).toBeVisible();
  expect(signed).toBe(true);
  await page.getByRole('button', { name: 'Save on BTCMap' }).click();
  await expect(page.getByRole('button', { name: 'Remove from BTCMap saves' })).toBeVisible();
  expect(saved).toBe(true);
  await page.getByPlaceholder('How did you verify Bitcoin payments?').fill('Test payment');
  await page.getByRole('button', { name: 'Send verification' }).click();
  await expect(page.getByText('Sent to BTCMap')).toBeVisible();
  expect(report).toMatchObject({
    place_id: 99,
    type: 'verification',
    extra_fields: { comment: 'Test payment' },
  });
  const png =
    'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=';
  const file = {
    name: 'storefront.png',
    mimeType: 'image/png',
    buffer: Buffer.from(png, 'base64'),
  };
  const picker = page.locator('input[type="file"][accept="image/jpeg,image/png,image/webp"]');
  await page.getByRole('button', { name: 'Report', exact: true }).click();
  await page.getByPlaceholder('What needs to be corrected?').fill('New storefront');
  await picker.setInputFiles(file);
  await expect(page.getByRole('button', { name: 'Remove photo 1' })).toBeVisible();
  await page.getByRole('button', { name: 'Submit report' }).click();
  await expect(page.getByText('Sent to BTCMap')).toBeVisible();
  expect(report).toMatchObject({
    place_id: 99,
    type: 'issue',
    extra_fields: { comment: 'New storefront' },
    photos: [{ data_base64: png }],
  });
  await page.getByRole('button', { name: 'Photo', exact: true }).click();
  await picker.setInputFiles(file);
  await page.getByRole('button', { name: 'Upload storefront photo' }).click();
  await expect(page.getByText('Sent to BTCMap')).toBeVisible();
  expect(storefront).toEqual({ data_base64: png });
  await page.getByRole('button', { name: 'Comment', exact: true }).click();
  await page.getByPlaceholder('Payment experience').fill('Paid in sats');
  await page.getByRole('button', { name: '45 sats', exact: true }).click();
  await expect(page.getByText(/Invalid bolt11 invoice/)).toBeVisible();
  expect(paidComment).toEqual({ place_id: '99', comment: 'Paid in sats', anonymous: true });
  await page.getByRole('button', { name: 'Boost', exact: true }).click();
  await expect(page.getByText(/Invalid bolt11 invoice/)).toHaveCount(0);
  await page.getByRole('button', { name: '30 days · 100 sats' }).click();
  await expect(page.getByText(/Invalid bolt11 invoice/)).toBeVisible();
  await expect(page.getByRole('button', { name: 'Open in wallet' })).toHaveCount(0);
  await page.getByRole('link', { name: 'Back to Places' }).click();
  await page.getByRole('button', { name: 'Guides', exact: true }).click();
  await page.getByRole('button', { name: 'BTCMap saves' }).click();
  const savedMerchant = page.getByRole('button', { name: 'Morning Bakery' });
  await expect(savedMerchant).toBeVisible();
  expect(lookups).toBe(0);
  await expect(page.getByRole('link', { name: 'Map', exact: true })).toHaveAttribute(
    'href',
    /lat=41.01&lon=24.28/,
  );
  await savedMerchant.click();
  await expect(page).toHaveURL(/places\/osm\/way\/72/);
  expect(lookups).toBe(1);
  await page.getByRole('button', { name: 'Contribute to BTCMap' }).click();
  await expect(page.getByRole('button', { name: 'Remove from BTCMap saves' })).toBeVisible();
  await page.getByRole('button', { name: 'Disconnect BTCMap' }).click();
  await expect.poll(() => revoked).toBe(true);
  expect(fatalErrors).toEqual([]);
});

test('Publishing an OSM place preserves coordinates, hours, owner identity and earlier tips', async ({
  page,
  relay,
  fatalErrors,
}) => {
  const { accounts } = await relay.fixtures();
  await relay.seed({ scenario: 'base' });
  await bakery(page, accounts.alice.nsec, accounts.alice.pubkey);
  await page.getByPlaceholder('Ask a question or share a tip').fill('Try the rye bread');
  await page.getByRole('button', { name: 'Post tip', exact: true }).click();
  await expect.poll(async () => (await relay.events(1111)).length).toBe(1);
  const [tip] = await relay.events(1111);
  expect(tip.tags).toEqual(
    expect.arrayContaining([
      ['I', 'osm:way:72'],
      ['i', 'osm:way:72'],
      ['K', 'osm'],
      ['k', 'osm'],
    ]),
  );
  await page.getByRole('button', { name: 'Claim / Publish' }).click();
  const editor = page.getByRole('dialog');
  await expect(editor.getByLabel('OSM ID')).toHaveValue('osm:way:72');
  await expect(editor.getByRole('checkbox', { name: /Also submit/ })).not.toBeChecked();
  await editor.getByText('Build opening hours').click();
  await editor.getByRole('button', { name: 'Add hours' }).click();
  await editor.getByLabel(/Time zone/).fill('Europe/Athens');
  // Keep the website exclusively in the OSM way, separate from the signed fields.
  await editor.getByLabel('Website').fill('');
  await editor.getByRole('button', { name: 'Publish to Nostr' }).click();
  await expect.poll(async () => (await relay.events(37515)).length).toBe(1);
  const [place] = await relay.events(37515);
  expect(place.tags).toEqual(
    expect.arrayContaining([
      ['i', 'osm:way:72', 'https://www.openstreetmap.org/way/72'],
      ['opening_hours', 'Mo-Fr 09:00-17:00'],
      ['timezone', 'Europe/Athens'],
    ]),
  );
  expect(JSON.parse(place.content as string).features[0].geometry.coordinates).toEqual([
    24.28, 41.01,
  ]);
  await expect(page.getByRole('button', { name: 'Edit place' })).toBeVisible();
  expect(place.tags.some(([key]) => key === 'website')).toBe(false);
  await expect(page.getByRole('link', { name: /Website/ })).toHaveAttribute(
    'href',
    'https://example.org/bakery',
  );
  await expect(page.getByText('Try the rye bread', { exact: true })).toBeVisible();
  expect(fatalErrors).toEqual([]);
});

test('Search merges BTCMap and OpenStreetMap results only after submit', async ({
  page,
  fatalErrors,
}) => {
  await page.addInitScript(() => {
    Object.defineProperty(window, 'WebGL2RenderingContext', { value: undefined });
    localStorage.setItem(
      'nostr_blue_places_location:guest',
      JSON.stringify({
        lat: 41.01,
        lon: 24.28,
        display_name: 'Philippi',
        city: 'Philippi',
        state: null,
      }),
    );
  });
  let searches = 0;
  await page.route('https://tile.openstreetmap.org/**', (route) => route.fulfill({ status: 204 }));
  await page.route('https://overpass-api.de/**', (route) =>
    route.fulfill({ json: { elements: [] } }),
  );
  await page.route('https://nominatim.openstreetmap.org/search**', (route) => {
    searches++;
    return route.fulfill({
      json: [
        {
          osm_type: 'node',
          osm_id: 97,
          lat: '41.01',
          lon: '24.28',
          type: 'cafe',
          name: 'Riverside Coffee',
          address: { road: 'River Road' },
          extratags: { wheelchair: 'yes' },
        },
      ],
    });
  });
  await page.route(/^https:\/\/api\.btcmap\.org\/v4\/search\?/, (route) =>
    route.fulfill({
      json: {
        results: [
          {
            id: 55,
            osm_id: 'node:97',
            name: 'Riverside Coffee',
            lat: 41.01,
            lon: 24.28,
            verified_at: '2026-11-04T00:00:00Z',
            image: 'https://example.org/coffee.jpg',
            opening_hours: '24/7',
          },
        ],
      },
    }),
  );
  await page.goto(e2ePath('/places'));
  const search = page.getByRole('searchbox', { name: 'Search places' });
  await search.fill('coffee');
  expect(searches).toBe(0);
  await search.press('Enter');
  const result = page.getByRole('link', { name: /Riverside Coffee/ });
  await expect(result).toHaveCount(1);
  await expect(result).toContainText('Bitcoin');
  await expect(result).toContainText('River Road');
  await expect(result).toContainText('Open');
  await expect(result.locator('img')).toHaveAttribute('src', 'https://example.org/coffee.jpg');
  await page.getByRole('button', { name: 'Wheelchair', exact: true }).click();
  await page.getByRole('button', { name: 'Verified', exact: true }).click();
  await expect(result).toBeVisible();
  expect(searches).toBe(1);
  expect(fatalErrors).toEqual([]);
});

test('A failed optional merchant submission preserves the signed Nostr place', async ({
  page,
  relay,
  fatalErrors,
}) => {
  const { accounts } = await relay.fixtures();
  await relay.seed({ scenario: 'base' });
  const submissions: unknown[] = [];
  await page.route('https://api.btcmap.org/v4/**', (route) => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
    if (path === '/v4/auth/nostr')
      return route.fulfill({
        json: { npub: accounts.alice.npub, username: 'test-baker', token: 'mock-session' },
      });
    if (
      path === '/v4/place-submissions' &&
      request.headers()['authorization'] === 'Bearer mock-session'
    ) {
      submissions.push(request.postDataJSON());
      return route.fulfill({ status: 400, json: { error: 'Already submitted' } });
    }
    return route.fulfill({ status: 404 });
  });
  await bakery(page, accounts.alice.nsec, accounts.alice.pubkey);
  await page.getByRole('button', { name: 'Claim / Publish' }).click();
  const editor = page.getByRole('dialog');
  await editor.getByRole('checkbox', { name: /Also submit/ }).check();
  await editor.getByRole('button', { name: 'Connect with Nostr' }).click();
  await expect(editor.getByText('Connected as test-baker')).toBeVisible();
  expect(submissions).toHaveLength(0);
  await editor.getByRole('button', { name: 'Publish and submit' }).click();
  await expect(
    editor.getByText(/Nostr publication queued. BTCMap submission was not confirmed/),
  ).toBeVisible();
  expect(submissions).toHaveLength(1);
  expect(submissions[0]).toMatchObject({
    name: 'Morning Bakery',
    category: 'bakery',
    lat: 41.01,
    lon: 24.28,
  });
  await editor.getByRole('button', { name: 'Done', exact: true }).click();
  await expect(page.getByRole('button', { name: 'Edit place' })).toBeVisible();
  await expect.poll(async () => (await relay.events(37515)).length).toBe(1);
  expect(fatalErrors).toEqual([]);
});
