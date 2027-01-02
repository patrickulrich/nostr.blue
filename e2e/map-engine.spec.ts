import { test, expect } from '@playwright/test';
import path from 'node:path';

// No provider, relay, or signed account needed to exercise both renderer adapters.
for (const fallback of [true, false]) {
  test(
    'independent maps and durable layers – ' + (fallback ? 'Leaflet' : 'MapLibre'),
    async ({ page }) => {
      const errors: string[] = [];
      page.on('pageerror', (err) => errors.push(err.message));
      await page.route('**/*', (route) => {
        const url = new URL(route.request().url());
        if (url.pathname.startsWith('/vendor/map/')) {
          return route.fulfill({ path: path.join('public', url.pathname) });
        }
        if (url.hostname === 'tiles.openfreemap.org') {
          return route.fulfill({
            json: {
              version: 8,
              sources: {},
              layers: [
                { id: 'plain', type: 'background', paint: { 'background-color': '#bbddff' } },
              ],
            },
          });
        }
        if (url.hostname === 'tile.openstreetmap.org') return route.fulfill({ status: 204 });
        return route.fulfill({
          contentType: 'text/html',
          body: '<div id="a" style="width:400px;height:300px"></div><div id="b" style="width:400px;height:300px"></div>',
        });
      });
      await page.goto('https://map.test/');
      if (fallback)
        await page.evaluate(() =>
          Object.defineProperty(window, 'WebGL2RenderingContext', { value: undefined }),
        );
      await page.addScriptTag({ url: '/vendor/map/engine.js' });
      await page.evaluate(async () => {
        const w = window as any;
        w.events = [];
        await Promise.all(
          ['a', 'b'].map((id) =>
            w.nbMountMap(
              id,
              { center: { lat: 0, lon: 0 }, zoom: 10, interactive: true, style: 'liberty' },
              (e: any) => w.events.push({ id, ...e }),
            ),
          ),
        );
      });
      await page.waitForFunction(
        () => (window as any).events.filter((e: any) => e.type === 'Viewport').length >= 2,
      );
      const engine = await page.evaluate(
        () => (window as any).events.find((e: any) => e.type === 'Ready').engine,
      );
      expect(engine).toBe(fallback ? 'Leaflet' : 'MapLibre');
      await page.evaluate(() => {
        const { command } = (window as any).__nbMaps.get('a');
        command('view', [{ lat: 0, lon: 0 }, 15]);
        command('layer', [
          'deflock',
          {
            type: 'FeatureCollection',
            features: [
              {
                type: 'Feature',
                geometry: { type: 'Point', coordinates: [0, 0] },
                properties: { lat: 0, lon: 0, id: '87', name: 'Camera', direction: 45 },
              },
            ],
          },
          { color: '#dc2626', radius: 7, cluster_radius: 42, direction_property: 'direction' },
        ]);
      });
      if (fallback) await expect(page.locator('#a.nb-near .nb-camera')).toBeVisible();
      await expect(async () => {
        await page.locator('#a').click({ position: { x: 200, y: 150 } });
        expect(
          await page.evaluate(() =>
            (window as any).events.some(
              (e: any) => e.type === 'FeatureSelect' && e.layer === 'deflock' && e.id === '87',
            ),
          ),
        ).toBeTruthy();
      }).toPass({ timeout: 8000 });
      await page.evaluate(() => (window as any).__nbMaps.get('a').command('remove', 'deflock'));
      await page.evaluate(() => {
        const { command } = (window as any).__nbMaps.get('a');
        command('route', [
          [
            [0, 0],
            [0.01, 0.01],
          ],
          '#123456',
        ]);
        command('layer', [
          'places',
          { type: 'FeatureCollection', features: [] },
          { radius: 5, color: '#432123' },
        ]);
        command('remove', 'places');
        command('style', 'dark');
        (window as any).__nbMaps.get('b').command('destroy');
      });
      await page.locator('#a').click({ position: { x: 65, y: 80 } });
      await page.waitForFunction(() =>
        (window as any).events.some((e: any) => e.type === 'Click' && e.id === 'a'),
      );
      if (fallback) await expect(page.locator('#a path.leaflet-interactive')).toHaveCount(1);
      await expect(page.locator('#b canvas, #b .leaflet-pane')).toHaveCount(0);
      expect(errors).toEqual([]);
    },
  );
}
